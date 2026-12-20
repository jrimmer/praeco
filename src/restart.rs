//! Restart the app after an update: ask it to quit, wait for it to go, start
//! the new version fully detached.

use crate::error::{Error, ErrorCode, Result};
use crate::progress::Event;
use crate::sys;
use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Variables set by an AppImage runtime that describe the *old* mount; the new
/// AppImage sets its own.
const STALE_APPIMAGE_VARS: [&str; 5] = ["APPIMAGE", "APPDIR", "ARGV0", "OWD", "PRAECO_SELF_COPY_DIR"];

/// Search-path variables an AppImage runtime prepends its mount to.
const PATH_LIKE_VARS: [&str; 5] = ["LD_LIBRARY_PATH", "QT_PLUGIN_PATH", "QML2_IMPORT_PATH", "PATH", "XDG_DATA_DIRS"];

/// Drop the entries of a colon-separated list that point into the old AppImage
/// mount (under `appdir`, or any `/tmp/.mount_*`) and empty entries. `None`
/// when nothing is left, so the variable can be removed instead of set empty.
pub fn clean_path_list(value: &str, appdir: Option<&str>) -> Option<String> {
    let kept: Vec<&str> = value
        .split(':')
        .filter(|e| !e.is_empty())
        .filter(|e| !e.starts_with("/tmp/.mount_") && !appdir.is_some_and(|d| !d.is_empty() && e.starts_with(d)))
        .collect();
    if kept.is_empty() { None } else { Some(kept.join(":")) }
}

#[derive(Debug, Clone)]
pub struct RestartSpec {
    /// The running app. `None` skips the quit-and-wait step.
    pub pid: Option<u32>,
    /// Command line that starts the new version; `argv[0]` is the program.
    pub argv: Vec<OsString>,
    /// How long to wait for the app to exit after being asked to.
    pub timeout: Duration,
    /// End the app when it has not quit in that time. It can lose unsaved work.
    pub force: bool,
}

impl RestartSpec {
    pub fn new(pid: Option<u32>, argv: Vec<OsString>) -> RestartSpec {
        RestartSpec { pid, argv, timeout: Duration::from_secs(30), force: false }
    }
}

fn fail(msg: impl Into<String>) -> Error {
    Error::new(ErrorCode::RestartFailed, msg)
}

pub use crate::sys::is_running;

/// Remove old-mount entries from the search-path variables in `cmd`'s environment.
pub fn clean_search_paths(cmd: &mut Command) {
    let appdir = std::env::var("APPDIR").ok();
    for v in PATH_LIKE_VARS {
        if let Ok(val) = std::env::var(v) {
            match clean_path_list(&val, appdir.as_deref()) {
                Some(clean) if clean == val => {}
                Some(clean) => {
                    cmd.env(v, clean);
                }
                None => {
                    cmd.env_remove(v);
                }
            }
        }
    }
}

/// Start `argv` in its own session with no terminal and no stdio, so it
/// survives this process and the terminal that started it.
pub fn launch_detached(argv: &[OsString]) -> Result<()> {
    let Some(prog) = argv.first() else { return Err(fail("There is no command to start the new version with")) };
    let mut cmd = Command::new(prog);
    cmd.args(&argv[1..]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    clean_search_paths(&mut cmd);
    for v in STALE_APPIMAGE_VARS {
        cmd.env_remove(v);
    }
    sys::detach(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| fail(format!("Could not start {}: {e}", prog.to_string_lossy())))?;
    std::thread::sleep(Duration::from_millis(400));
    if let Ok(Some(status)) = child.try_wait() {
        if !status.success() {
            return Err(fail(format!("The new version exited right after starting ({status})")));
        }
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Ask the running app to quit and wait until it has. `state` says how things stand,
/// for the message when it does not.
pub fn quit(spec: &RestartSpec, state: &str, emit: &mut dyn FnMut(&Event)) -> Result<()> {
    if spec.argv.is_empty() {
        return Err(fail("There is no command to start the new version with"));
    }
    let Some(pid) = spec.pid else { return Ok(()) };
    if pid <= 1 || pid == std::process::id() || i32::try_from(pid).is_err() {
        return Err(fail(format!("{pid} is not a process praeco can restart")));
    }
    emit(&Event::Restarting { message: "Closing the app so the new version can start...".into() });
    sys::ask_to_quit(pid).map_err(|e| fail(format!("Could not ask the app to quit: {e}. {state}")))?;
    let gone_by = |deadline: Instant| {
        while is_running(pid) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    };
    let started = Instant::now();
    let mut why = format!("The app did not close within {} seconds", spec.timeout.as_secs());
    // Windows: an app that went to the tray instead is told that this is for an update.
    if cfg!(windows) {
        if gone_by(started + (spec.timeout / 3).min(Duration::from_secs(5))) {
            return Ok(());
        }
        match sys::ask_for_update(pid) {
            Ok(()) => {}
            // No use waiting for an app that said no, or that cannot be asked.
            Err(_) if !is_running(pid) => return Ok(()),
            Err(e) if !spec.force => return Err(fail(format!("The app did not close: {e}. {state}"))),
            Err(e) => why = format!("The app did not close: {e}"),
        }
    }
    if gone_by(started + spec.timeout) {
        return Ok(());
    }
    if spec.force {
        sys::force_quit(pid).map_err(|e| fail(format!("{why}, and it could not be ended: {e}. {state}")))?;
        if gone_by(Instant::now() + Duration::from_secs(5)) {
            return Ok(());
        }
    }
    Err(fail(format!("{why}. {state}")))
}

/// Start the app again.
pub fn start(spec: &RestartSpec, emit: &mut dyn FnMut(&Event)) -> Result<()> {
    emit(&Event::Restarting { message: "Starting the new version...".into() });
    launch_detached(&spec.argv)
}

pub fn restart(spec: &RestartSpec, emit: &mut dyn FnMut(&Event)) -> Result<()> {
    quit(spec, "The update is installed; close the app and open it again to use it.", emit)?;
    start(spec, emit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_mount_entries_are_dropped() {
        let appdir = Some("/tmp/.mount_MyAppXyz");
        assert_eq!(
            clean_path_list("/tmp/.mount_MyAppXyz/usr/lib:/usr/lib:/tmp/.mount_other/lib", appdir).as_deref(),
            Some("/usr/lib")
        );
        assert_eq!(clean_path_list("/opt/appdir/lib:/usr/bin", Some("/opt/appdir")).as_deref(), Some("/usr/bin"));
        assert_eq!(clean_path_list("/tmp/.mount_a/usr/bin:/tmp/.mount_a/bin", None), None, "nothing left: remove the variable");
        assert_eq!(clean_path_list("", appdir), None);
        assert_eq!(clean_path_list("/usr/bin::/bin", None).as_deref(), Some("/usr/bin:/bin"), "empty entries go");
        assert_eq!(clean_path_list("/usr/bin:/bin", Some("")).as_deref(), Some("/usr/bin:/bin"));
    }
}
