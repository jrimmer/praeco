//! The small things that differ between Linux, macOS and Windows: file modes, owners,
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
        not_a_zombie(raw)
    }

    #[cfg(not(target_os = "macos"))]
    fn not_a_zombie(pid: i32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => {
                let state = stat.rfind(')').and_then(|i| stat[i + 1..].trim_start().chars().next());
                state != Some('Z') && state != Some('X')
            }
            Err(_) => false,
        }
    }

    /// Only ESRCH confirms the process is gone. An unexpected error must
    /// never be taken as permission to replace a running application.
    #[cfg(target_os = "macos")]
    fn not_a_zombie(pid: i32) -> bool {
        use nix::{errno::Errno, libc};
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        Errno::clear(); // Do not attribute a stale ESRCH to this query.
        // SAFETY: the buffer is as large as the size given, and is not read.
        let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size) };
        got > 0 || Errno::last() != Errno::ESRCH
    }

    fn send(pid: u32, signal: nix::sys::signal::Signal) -> io::Result<()> {
        use nix::{errno::Errno, sys::signal::kill, unistd::Pid};
        let raw = i32::try_from(pid).map_err(io::Error::other)?;
        match kill(Pid::from_raw(raw), signal) {
            Ok(()) | Err(Errno::ESRCH) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Ask `pid` to quit. A process that is already gone is fine.
    pub fn ask_to_quit(pid: u32) -> io::Result<()> {
        send(pid, nix::sys::signal::Signal::SIGTERM)
    }

    /// There is no second way to ask: SIGTERM already means quit.
    pub fn ask_for_update(_: u32) -> io::Result<()> {
        Ok(())
    }

    /// End `pid` without asking.
    pub fn force_quit(pid: u32) -> io::Result<()> {
        send(pid, nix::sys::signal::Signal::SIGKILL)
    }

    /// A program started with administrator rights. Windows only: on Linux the package
    /// manager is run through pkexec or sudo.
    pub struct Elevated(std::convert::Infallible);

    impl Elevated {
        pub fn wait(self) -> io::Result<Option<i32>> {
            match self.0 {}
        }
    }

    pub fn start_elevated(_: &Path, _: &std::ffi::OsStr) -> io::Result<Elevated> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(windows)]
mod imp {
    use std::fs::{File, Metadata, OpenOptions};
    use std::io;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, SetHandleInformation, ERROR_ACCESS_DENIED, HANDLE_FLAG_INHERIT, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, TerminateProcess, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS, INFINITE,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SendMessageTimeoutW, ENDSESSION_CLOSEAPP, SMTO_ABORTIFHUNG,
        SW_SHOWNORMAL, WM_CLOSE, WM_ENDSESSION, WM_QUERYENDSESSION,
    };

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

    /// The process's top-level windows, hidden ones too, and whether each is visible.
    fn windows_of(pid: u32) -> Vec<(HWND, bool)> {
        struct Found {
            pid: u32,
            windows: Vec<(HWND, bool)>,
        }
        unsafe extern "system" fn each(window: HWND, param: LPARAM) -> i32 {
            // SAFETY: param is the Found below, alive for the whole of EnumWindows, on this same thread.
            unsafe {
                let found = &mut *(param as *mut Found);
                let mut owner = 0u32;
                GetWindowThreadProcessId(window, &mut owner);
                if owner == found.pid {
                    found.windows.push((window, IsWindowVisible(window) != 0));
                }
            }
            1
        }
        let mut found = Found { pid, windows: Vec::new() };
        // SAFETY: the callback only runs during this call.
        unsafe { EnumWindows(Some(each), &mut found as *mut Found as LPARAM) };
        found.windows
    }

    /// Ask `pid` to quit, as its close button would: WM_CLOSE to its visible windows.
    /// An app that hides in the tray takes that as "hide", and one that is hidden already
    /// has nothing to close: `ask_for_update` is for those.
    pub fn ask_to_quit(pid: u32) -> io::Result<()> {
        for (window, _) in windows_of(pid).into_iter().filter(|w| w.1) {
            // SAFETY: a message without pointers; a window that is gone only makes the call fail.
            unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
        }
        Ok(())
    }

    /// Ask `pid` to quit because its files are about to be replaced. These are the messages
    /// Windows' own Restart Manager sends for installers: first whether it may
    /// (WM_QUERYENDSESSION), then that it should (WM_ENDSESSION), both with
    /// ENDSESSION_CLOSEAPP. An app that says no is left alone, and the error says so.
    pub fn ask_for_update(pid: u32) -> io::Result<()> {
        const CLOSEAPP: LPARAM = ENDSESSION_CLOSEAPP as LPARAM;
        const PATIENCE_MS: u32 = 5000;
        // `None`: the window did not answer.
        let send = |window: HWND, message: u32, yes: usize| {
            let mut answer = 0usize;
            // SAFETY: messages without pointers, and `answer` outlives the call.
            let sent = unsafe { SendMessageTimeoutW(window, message, yes, CLOSEAPP, SMTO_ABORTIFHUNG, PATIENCE_MS, &mut answer) };
            (sent != 0).then_some(answer)
        };
        let windows = windows_of(pid);
        let mut asked = Vec::new();
        let mut refused = false;
        for (window, _) in windows {
            asked.push(window);
            if send(window, WM_QUERYENDSESSION, 0) == Some(0) {
                refused = true;
                break;
            }
        }
        // Everyone who was asked hears how it ended.
        for window in &asked {
            send(*window, WM_ENDSESSION, usize::from(!refused));
        }
        if refused {
            return Err(io::Error::other("it answered that it cannot close now"));
        }
        if asked.is_empty() && is_running(pid) {
            return Err(io::Error::other("it has no window to ask"));
        }
        Ok(())
    }

    /// End `pid` without asking.
    pub fn force_quit(pid: u32) -> io::Result<()> {
        // SAFETY: the handle is checked, used for this one call, and closed.
        unsafe {
            let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
            if h.is_null() {
                return if is_running(pid) { Err(io::Error::last_os_error()) } else { Ok(()) };
            }
            let ended = TerminateProcess(h, 1) != 0;
            let e = io::Error::last_os_error();
            CloseHandle(h);
            if ended || !is_running(pid) { Ok(()) } else { Err(e) }
        }
    }

    /// A program started with administrator rights.
    pub struct Elevated(OwnedHandle);

    impl Elevated {
        /// Wait for it to end; returns its exit code.
        pub fn wait(self) -> io::Result<Option<i32>> {
            let h = self.0.as_raw_handle();
            let mut code = 0u32;
            // SAFETY: the handle is open for as long as self is, and `code` outlives the call.
            unsafe {
                if WaitForSingleObject(h, INFINITE) != WAIT_OBJECT_0 || GetExitCodeProcess(h, &mut code) == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(Some(code as i32))
        }
    }

    /// Start `file` with administrator rights, through Windows' permission prompt. Returns
    /// once the user has answered it. `parameters` is the command line after the program.
    pub fn start_elevated(file: &Path, parameters: &OsStr) -> io::Result<Elevated> {
        let wide = |s: &OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let (verb, file, parameters) = (wide("runas".as_ref()), wide(file.as_os_str()), wide(parameters));
        // SAFETY: the strings and the struct outlive the call. COM is set up for this thread as
        // ShellExecuteEx asks, and taken down only if that call set it up. The returned process
        // handle is ours to own.
        unsafe {
            let com = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) >= 0;
            let mut info: SHELLEXECUTEINFOW = std::mem::zeroed();
            info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
            info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
            info.lpVerb = verb.as_ptr();
            info.lpFile = file.as_ptr();
            info.lpParameters = parameters.as_ptr();
            info.nShow = SW_SHOWNORMAL;
            let started = ShellExecuteExW(&mut info) != 0;
            let e = io::Error::last_os_error();
            if com {
                CoUninitialize();
            }
            if !started {
                return Err(e);
            }
            if info.hProcess.is_null() {
                return Err(io::Error::other("Windows did not say which program it started"));
            }
            Ok(Elevated(OwnedHandle::from_raw_handle(info.hProcess)))
        }
    }
}
