//! Windows installers made with NSIS (the kind Tauri, electron-builder and many
//! others make): recognising an app one of them installed, and running the next one.
//!
//! Windows does not let a running program's file be replaced, so here the app quits
//! first, then the installer runs, then the app starts again.

use crate::error::{Error, ErrorCode, Result};
use crate::{sys, verify};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The header every NSIS installer and uninstaller carries after its program code.
const NSIS: &[u8] = b"\xef\xbe\xad\xdeNullsoftInst";

/// How far into the file to look for it.
const HEADER_WITHIN: u64 = 2 * 1024 * 1024;

fn is_nsis(path: &Path) -> bool {
    let mut head = Vec::new();
    File::open(path).and_then(|f| f.take(HEADER_WITHIN).read_to_end(&mut head)).is_ok() && head.windows(NSIS.len()).any(|w| w == NSIS)
}

/// The NSIS uninstaller in the app's own folder, if there is one.
pub fn uninstaller(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    ["uninstall.exe", "Uninstall.exe", "uninst.exe"].iter().map(|n| dir.join(n)).find(|p| p.is_file() && is_nsis(p))
}

/// Can this user put files in the app's folder? If not, it was installed for all users.
pub fn folder_is_ours(exe: &Path) -> bool {
    // Test seam, compiled into debug builds only: the test machines run as administrator,
    // who can write anywhere.
    #[cfg(debug_assertions)]
    if std::env::var_os("PRAECO_ALL_USERS").is_some() {
        return false;
    }
    exe.parent().is_some_and(|d| tempfile::Builder::new().prefix(".praeco-").tempfile_in(d).is_ok())
}

/// Open the checked file so that nothing can change or replace it while it is open.
#[cfg(windows)]
fn hold(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path)
}

#[cfg(not(windows))]
fn hold(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

/// `/D=` and the folder the app is in, so the update goes there. NSIS wants this last, and
/// without quotes even when the path has spaces.
fn destination(folder: &Path) -> OsString {
    let mut to = OsString::from("/D=");
    to.push(folder);
    to
}

fn command(file: &Path, args: &[OsString], folder: &Path) -> Command {
    let mut c = Command::new(file);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).env_remove("PRAECO_SELF_COPY_DIR");
    #[cfg(windows)]
    std::os::windows::process::CommandExt::raw_arg(&mut c, destination(folder));
    #[cfg(not(windows))]
    c.arg(destination(folder));
    c
}

/// The same as one string, for the call that shows the permission prompt. It takes no list,
/// so the arguments are quoted the way Windows programs take them apart again.
fn command_line(args: &[OsString], folder: &Path) -> Result<OsString> {
    let mut line = OsString::new();
    for a in args {
        let a = a.to_str().ok_or_else(|| Error::new(ErrorCode::Usage, "An installer argument is not valid text"))?;
        line.push(quoted(a));
        line.push(" ");
    }
    line.push(destination(folder));
    Ok(line)
}

/// Backslashes count only before a quote: there, and before the closing one, they double.
fn quoted(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in a.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(slashes + 1));
                slashes = 0;
            }
            _ => slashes = 0,
        }
        out.push(c);
    }
    out.push_str(&"\\".repeat(slashes));
    out.push('"');
    out
}

/// An installer at work.
pub enum Running {
    Plain(Child),
    Elevated(sys::Elevated),
}

impl Running {
    /// Wait for it to end; returns its exit code.
    fn wait(self) -> std::io::Result<Option<i32>> {
        match self {
            Running::Plain(mut c) => c.wait().map(|s| s.code()),
            Running::Elevated(e) => e.wait(),
        }
    }
}

fn start_error(e: std::io::Error) -> Error {
    const CANCELLED: i32 = 1223;
    if e.raw_os_error() == Some(CANCELLED) {
        return Error::new(ErrorCode::AuthCancelled, "The permission prompt was dismissed, or this account is not allowed to install software. Nothing was installed.");
    }
    Error::new(ErrorCode::InstallFailed, format!("Could not start the installer: {e}"))
}

/// Start the installer `file`, after checking once more that it still is the file that was
/// verified. On Windows it cannot be swapped between that check and the start, also not
/// while the permission prompt waits for an answer.
///
/// With `elevate`, or when Windows says the installer needs it, the installer (and nothing
/// else) gets administrator rights through that prompt.
pub fn start(file: &Path, digest: &str, args: &[OsString], exe: &Path, elevate: bool) -> Result<Running> {
    const ELEVATION_REQUIRED: i32 = 740;
    let held = hold(file)?;
    if verify::sha256_file(file)? != digest {
        return Err(Error::new(ErrorCode::ChecksumMismatch, "The downloaded file changed after it was checked. It was not installed."));
    }
    let folder = exe.parent().ok_or_else(|| Error::new(ErrorCode::InstallFailed, "The install location has no folder"))?;
    let elevated = || -> Result<Running> {
        let line: &OsStr = &command_line(args, folder)?;
        sys::start_elevated(file, line).map(Running::Elevated).map_err(start_error)
    };
    let running = if elevate {
        elevated()
    } else {
        match command(file, args, folder).spawn() {
            Ok(c) => Ok(Running::Plain(c)),
            Err(e) if cfg!(windows) && e.raw_os_error() == Some(ELEVATION_REQUIRED) => elevated(),
            Err(e) => Err(start_error(e)),
        }
    };
    drop(held);
    running
}

/// Run the installer and wait for it.
pub fn run(file: &Path, digest: &str, args: &[OsString], exe: &Path, elevate: bool) -> Result<()> {
    match start(file, digest, args, exe, elevate)?.wait()? {
        Some(0) if exe.is_file() => Ok(()),
        Some(0) => Err(Error::new(ErrorCode::InstallFailed, format!("The installer finished, but {} is not there", exe.display()))),
        Some(1) => Err(Error::new(ErrorCode::InstallFailed, "The installer was cancelled")),
        code => Err(Error::new(
            ErrorCode::InstallFailed,
            format!("The installer reported an error ({})", code.map_or_else(|| "it was stopped".into(), |c| format!("exit code {c}"))),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_nsis_uninstaller_counts() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("app.exe");
        assert_eq!(uninstaller(&exe), None);
        std::fs::write(d.path().join("uninstall.exe"), b"MZ something else").unwrap();
        assert_eq!(uninstaller(&exe), None);
        std::fs::write(d.path().join("uninstall.exe"), [b"MZ stub".as_slice(), NSIS, b" data"].concat()).unwrap();
        assert!(uninstaller(&exe).is_some());
        assert!(folder_is_ours(&exe));
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1, "the write test leaves nothing behind");
    }

    #[test]
    fn a_changed_file_is_not_started() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("setup.exe");
        std::fs::write(&f, b"swapped").unwrap();
        let e = start(&f, &"0".repeat(64), &[], &d.path().join("app.exe"), false).err().unwrap();
        assert_eq!(e.code, ErrorCode::ChecksumMismatch);
    }

    #[test]
    fn arguments_survive_as_one_line() {
        for (arg, want) in [
            ("/S", "/S"),
            ("", r#""""#),
            ("two words", r#""two words""#),
            (r"C:\plain\", r"C:\plain\"),
            (r"C:\My Files\", r#""C:\My Files\\""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"a\"b"#, r#""a\\\"b""#),
        ] {
            assert_eq!(quoted(arg), want, "{arg}");
        }
        let line = command_line(&["/S".into(), "a b".into()], Path::new(r"C:\Program Files\My App")).unwrap();
        assert_eq!(line, r#"/S "a b" /D=C:\Program Files\My App"#);
    }
}
