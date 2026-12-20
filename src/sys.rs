//! The small things that differ between Linux and Windows: file modes, owners,
//! private folders, and starting a process that outlives this one.

use std::io;
use std::path::Path;
use tempfile::{Builder, TempDir};

pub use imp::*;

/// A fresh folder only this user can use, in `base` or the usual temporary folder.
pub fn private_dir(prefix: &str, base: Option<&Path>) -> io::Result<TempDir> {
    let mut b = Builder::new();
    b.prefix(prefix);
    restrict(&mut b);
    match base {
        Some(dir) => b.tempdir_in(dir),
        None => b.tempdir(),
    }
}

#[cfg(unix)]
mod imp {
    use std::fs::{File, Metadata, OpenOptions, Permissions};
    use std::io;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::Command;

    pub(super) fn restrict(b: &mut tempfile::Builder) {
        b.permissions(Permissions::from_mode(0o700));
    }

    /// The user praeco runs as; 0 is root.
    pub fn euid() -> u32 {
        nix::unistd::geteuid().as_raw()
    }

    pub fn is_executable(m: &Metadata) -> bool {
        m.permissions().mode() & 0o111 != 0
    }

    pub fn others_can_write(m: &Metadata) -> bool {
        m.permissions().mode() & 0o022 != 0
    }

    pub fn owned_by(m: &Metadata, uid: u32) -> bool {
        m.uid() == uid
    }

    /// The permission bits, or `None` where there are none.
    pub fn mode(m: &Metadata) -> Option<u32> {
        Some(m.permissions().mode() & 0o777)
    }

    pub fn set_mode(f: &File, mode: u32) -> io::Result<()> {
        f.set_permissions(Permissions::from_mode(mode))
    }

    pub fn symlink(target: &Path, link: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    /// Create a file only this user can read. It must not exist yet.
    pub fn create_private(path: &Path) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
    }

    /// Make `cmd` start in a new session (`setsid`): no controlling terminal, not
    /// part of the caller's process group, so it survives the caller and its
    /// terminal. Also restores the default `SIGHUP` action, since an ignored signal
    /// is inherited across exec.
    pub fn detach(cmd: &mut Command) {
        use nix::sys::signal::{signal, SigHandler, Signal};
        // SAFETY: the closure runs between fork and exec and only calls
        // async-signal-safe functions (setsid, sigaction), allocating nothing.
        unsafe {
            cmd.pre_exec(|| {
                nix::unistd::setsid().map_err(io::Error::from)?;
                signal(Signal::SIGHUP, SigHandler::SigDfl).map_err(io::Error::from)?;
                Ok(())
            });
        }
    }

    /// Only Windows hands handles on by itself.
    pub fn keep_output_private() {}

    /// Keep running when the terminal closes.
    pub fn ignore_hangup() {
        use nix::sys::signal::{signal, SigHandler, Signal};
        // SAFETY: installing SIG_IGN is async-signal-safe and touches no Rust state.
        unsafe {
            let _ = signal(Signal::SIGHUP, SigHandler::SigIgn);
        }
    }

    /// Is `pid` a live process? A zombie (exited, not yet reaped) counts as gone.
    pub fn is_running(pid: u32) -> bool {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        let Ok(raw) = i32::try_from(pid) else { return false };
        if kill(Pid::from_raw(raw), None) == Err(Errno::ESRCH) {
            return false;
        }
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => {
                let state = stat.rfind(')').and_then(|i| stat[i + 1..].trim_start().chars().next());
                state != Some('Z') && state != Some('X')
            }
            Err(_) => false,
        }
    }

    /// Ask `pid` to quit. A process that is already gone is fine.
    pub fn ask_to_quit(pid: u32) -> io::Result<()> {
        use nix::{errno::Errno, sys::signal::{kill, Signal}, unistd::Pid};
        let raw = i32::try_from(pid).map_err(io::Error::other)?;
        match kill(Pid::from_raw(raw), Signal::SIGTERM) {
            Ok(()) | Err(Errno::ESRCH) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, Metadata, OpenOptions};
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, SetHandleInformation, ERROR_ACCESS_DENIED, HANDLE_FLAG_INHERIT, HWND, LPARAM, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, PROCESS_SYNCHRONIZE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE};

    // The temporary folder is in the user's profile, which other users cannot read.
    pub(super) fn restrict(_: &mut tempfile::Builder) {}

    /// Windows has no user numbers. Never 0, which means root.
    pub fn euid() -> u32 {
        1
    }

    pub fn is_executable(_: &Metadata) -> bool {
        true
    }

    pub fn others_can_write(_: &Metadata) -> bool {
        false
    }

    pub fn owned_by(_: &Metadata, _: u32) -> bool {
        true
    }

    /// The permission bits, or `None` where there are none.
    pub fn mode(_: &Metadata) -> Option<u32> {
        None
    }

    pub fn set_mode(_: &File, _: u32) -> io::Result<()> {
        Ok(())
    }

    pub fn symlink(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Create a file that must not exist yet.
    pub fn create_private(path: &Path) -> io::Result<File> {
        OpenOptions::new().write(true).create_new(true).open(path)
    }

    /// Stop programs started from here inheriting this process's own standard handles.
    /// Windows passes on every inheritable handle, also ones a child is not told about,
    /// and the child passes them on again. The restarted app would end up holding the
    /// pipe praeco reports through, and whoever reads it would wait until the app quits.
    /// A child that is to share the output still does: it gets a copy of its own.
    pub fn keep_output_private() {
        for h in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle(), io::stdin().as_raw_handle()] {
            // SAFETY: changes a flag on this process's own standard handles; a missing one only makes the call fail.
            unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
        }
    }

    /// Make `cmd` start without a console and outside the caller's process group.
    pub fn detach(cmd: &mut Command) {
        keep_output_private();
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    pub fn ignore_hangup() {}

    /// Is `pid` a live process?
    pub fn is_running(pid: u32) -> bool {
        // SAFETY: the handle is checked, used only to ask whether the process has ended, and closed.
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            CloseHandle(h);
            alive
        }
    }

    /// Ask `pid` to quit, as its close button would: WM_CLOSE to its visible windows.
    /// A process that is already gone is fine; one without a window cannot be asked.
    pub fn ask_to_quit(pid: u32) -> io::Result<()> {
        struct Ask {
            pid: u32,
            asked: bool,
        }
        unsafe extern "system" fn each(window: HWND, param: LPARAM) -> i32 {
            // SAFETY: param is the Ask below, alive for the whole of EnumWindows, on this same thread.
            unsafe {
                let ask = &mut *(param as *mut Ask);
                let mut owner = 0u32;
                GetWindowThreadProcessId(window, &mut owner);
                if owner == ask.pid && IsWindowVisible(window) != 0 && PostMessageW(window, WM_CLOSE, 0, 0) != 0 {
                    ask.asked = true;
                }
            }
            1
        }
        let mut ask = Ask { pid, asked: false };
        // SAFETY: the callback only runs during this call.
        unsafe { EnumWindows(Some(each), &mut ask as *mut Ask as LPARAM) };
        if ask.asked || !is_running(pid) { Ok(()) } else { Err(io::Error::other("it has no open window")) }
    }
}
