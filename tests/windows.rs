//! Updates on Windows, for real: an app with a window, put in place by an NSIS installer,
//! updated by praeco while it runs. Needs `makensis` (MAKENSIS, the PATH, or where its
//! own installer puts it).
#![cfg(windows)]

mod common;
use common::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const PRAECO: &str = env!("CARGO_BIN_EXE_praeco");

struct Rig {
    tmp: tempfile::TempDir,
    server: FakeServer,
    /// Where the app is installed. The space is on purpose.
    dir: PathBuf,
    /// Have praeco take the install for one that needs administrator rights.
    all_users: bool,
}

fn makensis() -> PathBuf {
    let usual = PathBuf::from(r"C:\Program Files (x86)\NSIS\makensis.exe");
    std::env::var_os("MAKENSIS").map(PathBuf::from).unwrap_or(if usual.is_file() { usual } else { "makensis".into() })
}

/// Cargo builds examples along with the tests.
fn windowed() -> PathBuf {
    Path::new(PRAECO).parent().unwrap().join("examples").join("windowed.exe")
}

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Rig {
    fn new() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("My App");
        let r = Rig { tmp, server: FakeServer::start(), dir, all_users: false };
        let first = r.installer("1.0.0", 0);
        // The folder goes last and without quotes: the NSIS way.
        use std::os::windows::process::CommandExt as _;
        assert!(Command::new(first).arg("/S").raw_arg(format!("/D={}", r.dir.display())).status().unwrap().success());
        assert!(r.exe().is_file());
        r
    }

    fn exe(&self) -> PathBuf {
        self.dir.join("app.exe")
    }

    /// An installer of the app, with praeco inside as an app would ship it. A `code` other
    /// than 0 makes it fail before it touches anything. Its default folder is a wrong one.
    fn installer(&self, version: &str, code: i32) -> PathBuf {
        let src = self.tmp.path().join(format!("src-{version}"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("version.txt"), version).unwrap();
        std::fs::copy(windowed(), src.join("app.exe")).unwrap();
        std::fs::copy(PRAECO, src.join("praeco.exe")).unwrap();
        let out = src.join(format!("App_{version}_x64-setup.exe"));
        let fail = if code == 0 { String::new() } else { format!("SetErrorLevel {code}\nQuit\n") };
        std::fs::write(
            src.join("app.nsi"),
            format!(
                "Unicode true\nName \"App\"\nOutFile \"{}\"\nRequestExecutionLevel user\nInstallDir \"{}\"\nPage instfiles\nSection\n{fail}SetOverwrite on\nSetOutPath $INSTDIR\nFile app.exe\nFile praeco.exe\nFile version.txt\nWriteUninstaller $INSTDIR\\uninstall.exe\nIfErrors 0 +3\nSetErrorLevel 2\nQuit\nSectionEnd\nSection Uninstall\nSectionEnd\n",
                out.display(),
                self.tmp.path().join("wrong").display()
            ),
        )
        .unwrap();
        let made = Command::new(makensis()).arg("/V2").arg("app.nsi").current_dir(&src).output().expect("makensis");
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stdout));
        out
    }

    fn publish(&self, version: &str, code: i32) {
        let file = self.installer(version, code);
        let name = file.file_name().unwrap().to_str().unwrap().to_string();
        let rel = self.server.publish_one(&format!("v{version}"), &name, &std::fs::read(&file).unwrap());
        self.server.publish_releases(vec![rel]);
    }

    /// Every start of the app so far: version, process id, arguments.
    fn starts(&self) -> Vec<(String, u32, String)> {
        let text = std::fs::read_to_string(self.dir.join("starts.log")).unwrap_or_default();
        text.lines()
            .filter_map(|l| {
                let mut w = l.splitn(3, ' ');
                Some((w.next()?.into(), w.next()?.parse().ok()?, w.next()?.trim().into()))
            })
            .collect()
    }

    // The app is meant to outlive this handle, and Windows keeps no zombies.
    #[allow(clippy::zombie_processes)]
    fn start_app(&self, args: &[&str]) -> u32 {
        Command::new(self.exe()).args(args).spawn().unwrap();
        wait("the app to start", || self.starts().last().map(|s| s.1))
    }

    /// Run the praeco in `from`; returns its events once its output closes.
    fn praeco(&self, from: &Path, version: &str, extra: &[&str]) -> Vec<serde_json::Value> {
        let mut c = Command::new(from);
        c.args(["install", "--forgejo", &self.server.base, "o/r", "--version", version, "--exe"]).arg(self.exe()).args(extra);
        if self.all_users {
            c.env("PRAECO_ALL_USERS", "1");
        }
        let out = c.output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("not an event: {l}"))).collect()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        for (_, pid, _) in self.starts() {
            if praeco::restart::is_running(pid) {
                let _ = praeco::sys::ask_to_quit(pid);
                let _ = praeco::sys::ask_for_update(pid);
            }
        }
    }
}

fn names(ev: &[serde_json::Value]) -> Vec<&str> {
    let mut v: Vec<&str> = ev.iter().map(|e| e["event"].as_str().unwrap()).collect();
    v.dedup();
    v
}

#[test]
fn the_running_app_closes_updates_and_opens_again() {
    let r = Rig::new();
    r.publish("1.1.0", 0);
    let pid = r.start_app(&[]);
    let exe = r.exe();
    // The praeco in the app's own folder: the installer has to replace that file too.
    let ev = r.praeco(&r.dir.join("praeco.exe"), "1.1.0", &["--restart-pid", &pid.to_string(), "--restart", "--", exe.to_str().unwrap(), "--updated"]);
    assert_eq!(names(&ev), ["resolving", "downloading", "verifying", "restarting", "installing", "installed", "restarting", "done"], "{ev:?}");
    let last = wait("the new version", || r.starts().get(1).cloned());
    assert_eq!((last.0.as_str(), last.2.as_str()), ("1.1.0", "--updated"));
    assert!(!praeco::restart::is_running(pid) && praeco::restart::is_running(last.1));
    assert!(!r.tmp.path().join("wrong").exists(), "installed where the app was, not in the default folder");
}

#[test]
fn a_failed_install_gives_the_old_version_back() {
    let r = Rig::new();
    r.publish("1.1.0", 7);
    let pid = r.start_app(&[]);
    let exe = r.exe();
    let ev = r.praeco(Path::new(PRAECO), "1.1.0", &["--restart-pid", &pid.to_string(), "--restart", "--", exe.to_str().unwrap()]);
    let last = ev.last().unwrap();
    assert_eq!(last["code"], "install_failed", "{ev:?}");
    assert!(last["message"].as_str().unwrap().contains("exit code 7"), "{last}");
    let again = wait("the old version", || r.starts().get(1).cloned());
    assert_eq!(again.0, "1.0.0");
}

#[test]
fn a_bad_download_leaves_the_app_running() {
    let r = Rig::new();
    r.publish("1.1.0", 0);
    r.server.serve_asset("v1.1.0", "App_1.1.0_x64-setup.exe", b"MZ something else");
    let pid = r.start_app(&[]);
    let exe = r.exe();
    let ev = r.praeco(Path::new(PRAECO), "1.1.0", &["--restart-pid", &pid.to_string(), "--restart", "--", exe.to_str().unwrap()]);
    assert_eq!(ev.last().unwrap()["code"], "checksum_mismatch", "{ev:?}");
    assert!(praeco::restart::is_running(pid));
    for (flag, value) in [("--require-signed", None), ("--publisher-key", Some("RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3"))] {
        r.publish("1.1.0", 0);
        let extra: Vec<&str> = std::iter::once(flag).chain(value).collect();
        let ev = r.praeco(Path::new(PRAECO), "1.1.0", &extra);
        assert_eq!(ev.last().unwrap()["code"], "signature_missing", "{flag}: {ev:?}");
    }
    assert_eq!(std::fs::read_to_string(r.dir.join("version.txt")).unwrap(), "1.0.0");
}

#[test]
fn handing_over_returns_before_the_install_is_done() {
    let r = Rig::new();
    r.publish("1.1.0", 0);
    let mut o = praeco::InstallOptions::new(r.server.source(), "1.1.0", r.exe());
    let mut seen = Vec::new();
    // Not running here, so the installer can work at once, as it can when the caller quits.
    assert_eq!(praeco::hand_over(&o, &mut |e| seen.push(e.clone())).unwrap(), "1.1.0");
    assert!(matches!(seen.last(), Some(praeco::Event::Installing { .. })));
    wait("the new version", || (std::fs::read_to_string(r.dir.join("version.txt")).ok()? == "1.1.0").then_some(()));
    o.exe = std::env::current_exe().unwrap();
    assert_eq!(praeco::hand_over(&o, &mut |_| {}).unwrap_err().code, praeco::ErrorCode::Unsupported, "not an installed app");
}

#[test]
fn a_detached_update_reports_to_its_file() {
    let r = Rig::new();
    r.publish("1.1.0", 0);
    let pid = r.start_app(&[]);
    let exe = r.exe();
    let ev = r.praeco(&r.dir.join("praeco.exe"), "1.1.0", &["--detach", "--restart-pid", &pid.to_string(), "--restart", "--", exe.to_str().unwrap()]);
    assert_eq!(names(&ev), ["detached"]);
    let file = PathBuf::from(ev[0]["progress_file"].as_str().unwrap());
    wait("the detached update", || std::fs::read_to_string(&file).ok()?.contains("\"event\":\"done\"").then_some(()));
    assert_eq!(wait("the new version", || r.starts().get(1).cloned()).0, "1.1.0");
}

#[test]
fn an_app_in_the_tray_quits_for_the_update() {
    let r = Rig::new();
    r.publish("1.1.0", 0);
    let pid = r.start_app(&["--tray"]);
    let exe = r.exe();
    let ev = r.praeco(Path::new(PRAECO), "1.1.0", &["--restart-timeout", "15", "--restart-pid", &pid.to_string(), "--restart", "--", exe.to_str().unwrap()]);
    assert_eq!(ev.last().unwrap()["event"], "done", "{ev:?}");
    assert_eq!(wait("the new version", || r.starts().get(1).cloned()).0, "1.1.0");
}

#[test]
fn an_app_that_says_no_is_left_alone_unless_forced() {
    let r = Rig::new();
    r.publish("1.1.0", 0);
    let pid = r.start_app(&["--busy"]);
    let exe = r.exe();
    let restart = ["--restart-timeout", "6", "--restart-pid", &pid.to_string(), "--restart", "--", exe.to_str().unwrap()];
    let ev = r.praeco(Path::new(PRAECO), "1.1.0", &restart);
    let last = ev.last().unwrap();
    assert_eq!(last["code"], "restart_failed", "{ev:?}");
    assert!(last["message"].as_str().unwrap().contains("cannot close now"), "{last}");
    assert!(praeco::restart::is_running(pid));
    assert_eq!(std::fs::read_to_string(r.dir.join("version.txt")).unwrap(), "1.0.0");

    let forced: Vec<&str> = std::iter::once("--force-quit").chain(restart).collect();
    let ev = r.praeco(Path::new(PRAECO), "1.1.0", &forced);
    assert_eq!(ev.last().unwrap()["event"], "done", "{ev:?}");
    assert!(!praeco::restart::is_running(pid));
    assert_eq!(wait("the new version", || r.starts().get(1).cloned()).0, "1.1.0");
}

/// The test machines run as administrator, where Windows grants the request without showing
/// the prompt. What a person sees and can refuse is not covered here.
#[test]
fn an_install_for_all_users_goes_through_the_permission_request() {
    let mut r = Rig::new();
    r.all_users = true;
    r.publish("1.1.0", 0);
    let pid = r.start_app(&[]);
    let exe = r.exe();
    let restart = ["--restart-pid", &pid.to_string(), "--restart", "--", exe.to_str().unwrap()];
    let ev = r.praeco(&r.dir.join("praeco.exe"), "1.1.0", &restart);
    assert_eq!(ev.last().unwrap()["event"], "done", "{ev:?}");
    assert!(ev.iter().any(|e| e["event"] == "installing" && e["message"].as_str().unwrap().contains("Administrator")), "{ev:?}");
    let new = wait("the new version", || r.starts().get(1).cloned());
    assert_eq!(new.0, "1.1.0");
    assert!(!r.tmp.path().join("wrong").exists(), "the folder reached the installer, space and all");

    r.publish("1.2.0", 7);
    let ev = r.praeco(Path::new(PRAECO), "1.2.0", &[]);
    assert!(ev.last().unwrap()["message"].as_str().unwrap().contains("exit code 7"), "the exit code comes back too: {ev:?}");
}

#[test]
fn a_folder_we_cannot_write_to_means_all_users() {
    let r = Rig::new();
    let env = praeco::Env::from_process();
    let found = praeco::detect(&env, &r.exe());
    assert!(found.kind == Some(praeco::InstallKind::Nsis) && !found.all_users, "{found:?}");
    let icacls = |args: &[&str]| assert!(Command::new("icacls").arg(&r.dir).args(args).output().unwrap().status.success());
    icacls(&["/deny", "*S-1-1-0:(WD)"]);
    let found = praeco::detect(&env, &r.exe());
    icacls(&["/remove:d", "*S-1-1-0"]);
    assert!(found.kind == Some(praeco::InstallKind::Nsis) && found.all_users, "{found:?}");
}
