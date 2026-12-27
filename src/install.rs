//! The install pipeline: resolve the release, download, verify, install.
//! Used identically by dialog mode, by the in-terminal worker, and by library
//! callers; only the way administrator rights are obtained differs.

use crate::assets::{self, AssetPatterns};
use crate::check::fetch_releases;
use crate::detect::{self, Detection, Env, InstallKind, TRUSTED_PATH};
use crate::error::{Error, ErrorCode, Result};
use crate::files;
use crate::http::Http;
use crate::installer;
use crate::key::Key;
use crate::progress::Event;
use crate::release::Release;
use crate::signed::{self, Plan};
use crate::source::Source;
use crate::sys;
use crate::verify;
use crate::version;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use serde::Serialize;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Ask for administrator rights through polkit (`pkexec`), in a dialog.
    Dialog,
    /// Use `sudo`, inside a terminal.
    Terminal,
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub source: Source,
    /// Version to install, with or without a leading `v`.
    pub version: String,
    /// The running app's executable.
    pub exe: PathBuf,
    pub mode: Mode,
    /// True inside the terminal worker: the package manager inherits the
    /// terminal so `sudo` can prompt, and `Mode::Terminal` is taken as given.
    pub in_terminal: bool,
    pub patterns: AssetPatterns,
    pub include_prereleases: bool,
    pub token: Option<String>,
    pub env: Env,
    /// Replaces `pkexec`/`sudo`: this argv is put in front of the package
    /// manager command. For tests and unusual setups (`doas`, a wrapper).
    pub escalation: Option<Vec<OsString>>,
    /// The publisher's minisign key. When set, the release must also carry a signature
    /// of the file by this key, for this version (see `key`).
    pub publisher_key: Option<Key>,
    /// Refuse a release without a packslip signature, also the first time.
    pub require_signed: bool,
    /// What a Windows installer is run with. Default: `/S`, silent.
    pub installer_args: Vec<OsString>,
}

impl InstallOptions {
    pub fn new(source: Source, version: impl Into<String>, exe: impl Into<PathBuf>) -> InstallOptions {
        InstallOptions {
            source,
            version: version.into(),
            exe: exe.into(),
            mode: Mode::Dialog,
            in_terminal: false,
            patterns: AssetPatterns::default(),
            include_prereleases: false,
            token: None,
            env: Env::from_process(),
            escalation: None,
            publisher_key: None,
            require_signed: false,
            installer_args: vec!["/S".into()],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    pub kind: InstallKind,
}

/// Find the release for `want` in a release list.
pub fn find_release<'a>(releases: &'a [Release], want: &str) -> Result<&'a Release> {
    let v = version::parse(want).ok_or_else(|| Error::new(ErrorCode::InvalidVersion, format!("'{want}' is not a version number like 1.2.3")))?;
    releases
        .iter()
        .find(|r| version::same(&r.version, &v))
        .ok_or_else(|| Error::new(ErrorCode::NoRelease, format!("There is no release {want} to install")))
}

/// The exact argv (package manager and its arguments, before any escalation
/// prefix) used to install the verified file `file`.
///
/// - pacman: `pacman -U --noconfirm <file>`
/// - deb:    `apt-get install -y <file>` (resolves dependencies); `dpkg -i <file>`
///   when apt-get is not installed
/// - rpm:    `dnf install -y <file>` (resolves dependencies); `rpm -U <file>`
///   when dnf is not installed
///
/// The program is resolved to an absolute path in `env.trusted_dirs`
/// (`/usr/bin`, `/usr/sbin`, `/bin`, `/sbin`), never from the user's `PATH`.
pub fn package_command(kind: InstallKind, file: &Path, env: &Env) -> Result<Vec<OsString>> {
    let (candidates, args): (&[(&str, &[&str])], &str) = match kind {
        InstallKind::Pacman => (&[("pacman", &["-U", "--noconfirm"])], "pacman"),
        InstallKind::Deb => (&[("apt-get", &["install", "-y"]), ("dpkg", &["-i"])], "apt-get or dpkg"),
        InstallKind::Rpm => (&[("dnf", &["install", "-y"]), ("rpm", &["-U"])], "dnf or rpm"),
        _ => return Err(Error::new(ErrorCode::InstallFailed, format!("{kind} is not a package"))),
    };
    if !file.is_absolute() {
        return Err(Error::new(ErrorCode::InstallFailed, "Internal error: the package path is not absolute"));
    }
    for (prog, a) in candidates {
        if let Some(path) = env.which_trusted(prog) {
            let mut v: Vec<OsString> = vec![path.into_os_string()];
            v.extend(a.iter().map(OsString::from));
            v.push(file.as_os_str().to_os_string());
            return Ok(v);
        }
    }
    Err(Error::new(ErrorCode::InstallFailed, format!("Could not find {args} to install the package with")))
}

/// How administrator rights are obtained. An empty argv means "already
/// allowed, run directly" (running as root).
///
/// Dialog mode needs, all of: `pkexec` on PATH, a graphical session
/// (`WAYLAND_DISPLAY` or `DISPLAY`), and a running polkit authentication
/// agent (a process named like `*polkit*`/`*policykit*`, or a shell that
/// embeds one). Otherwise the result is `needs_terminal`.
pub fn resolve_escalation(opts: &InstallOptions) -> Result<Vec<OsString>> {
    if let Some(e) = &opts.escalation {
        return Ok(e.clone());
    }
    if opts.env.euid == 0 {
        return Ok(Vec::new());
    }
    let nt = |m: &str| Err(Error::new(ErrorCode::NeedsTerminal, m));
    match opts.mode {
        Mode::Dialog => {
            let Some(pkexec) = opts.env.which_trusted("pkexec") else {
                return nt("This computer has no graphical permission prompt (pkexec is not installed). Continue in a terminal.");
            };
            if !opts.env.graphical {
                return nt("There is no graphical session to show a permission prompt in. Continue in a terminal.");
            }
            if !detect::polkit_agent_running(&opts.env) {
                return nt("No polkit authentication agent is running, so a permission prompt cannot appear. Continue in a terminal.");
            }
            Ok(vec![pkexec.into_os_string()])
        }
        Mode::Terminal => match opts.env.which_trusted("sudo") {
            Some(s) => Ok(vec![s.into_os_string()]),
            None => Err(Error::new(ErrorCode::InstallFailed, "sudo is not installed, so praeco cannot get administrator rights")),
        },
    }
}

fn tail_lines(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(4)..].join(" / ")
}

fn run_elevated(escalation: &[OsString], cmd: &[OsString], interactive: bool) -> Result<()> {
    let mut argv: Vec<&OsString> = escalation.iter().collect();
    argv.extend(cmd.iter());
    let via_pkexec = escalation.first().and_then(|p| Path::new(p).file_name()).is_some_and(|n| n == "pkexec");
    let mut c = Command::new(argv[0]);
    // A fixed environment: the user's PATH and variables never reach a privileged program.
    c.args(&argv[1..]).env_clear().env("PATH", TRUSTED_PATH).env("LC_ALL", "C");
    if let Some(term) = std::env::var_os("TERM") {
        c.env("TERM", term);
    }
    let spawn_err = |e: std::io::Error| Error::new(ErrorCode::InstallFailed, format!("Could not start {}: {e}", argv[0].to_string_lossy()));
    let (status, detail) = if interactive {
        (c.status().map_err(spawn_err)?, String::new())
    } else {
        let out = c.stdin(Stdio::null()).output().map_err(spawn_err)?;
        let mut d = tail_lines(&out.stderr);
        if d.is_empty() {
            d = tail_lines(&out.stdout);
        }
        (out.status, d)
    };
    if status.success() {
        return Ok(());
    }
    match status.code() {
        // 126: the prompt was dismissed or the user is not authorised. 127: the
        // authentication did not complete (wrong password, no agent after all).
        // The up-front agent check already sent "no agent" to the terminal path.
        Some(126) if via_pkexec => Err(Error::new(ErrorCode::AuthCancelled, "The permission prompt was dismissed, or this account is not allowed to install software. Nothing was installed.")),
        Some(127) if via_pkexec && detail.to_lowercase().contains("no authentication agent") => {
            Err(Error::new(ErrorCode::NeedsTerminal, "No polkit authentication agent is available, so a permission prompt cannot appear. Continue in a terminal."))
        }
        Some(127) if via_pkexec => Err(Error::new(ErrorCode::AuthFailed, "The administrator password was not accepted, or the permission prompt could not finish. Nothing was installed. You can try again or install in a terminal.")),
        code => {
            let code = code.map(|c| format!("exit status {c}")).unwrap_or_else(|| "killed by a signal".into());
            let more = if detail.is_empty() { String::new() } else { format!(": {detail}") };
            Err(Error::new(ErrorCode::InstallFailed, format!("The package manager reported an error ({code}){more}")))
        }
    }
}

fn plain_kind(kind: InstallKind) -> &'static str {
    match kind {
        InstallKind::Pacman => "pacman package",
        InstallKind::Deb => "deb package",
        InstallKind::Rpm => "rpm package",
        InstallKind::AppImage => "AppImage",
        InstallKind::Tarball => "tarball install",
        InstallKind::Nsis => "installer",
        InstallKind::AppBundle => "Mac application",
    }
}

fn admin(det: &Detection) -> &'static str {
    if det.all_users { " Administrator permission is needed." } else { "" }
}

/// Where private temp directories go: `$TMPDIR` if it is an absolute path,
/// else `/tmp`. A relative `TMPDIR` is ignored.
pub fn temp_base(tmpdir: Option<OsString>) -> PathBuf {
    match tmpdir.map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => PathBuf::from("/tmp"),
    }
}

fn private_dir() -> Result<tempfile::TempDir> {
    if cfg!(windows) {
        return Ok(sys::private_dir("praeco-", None)?);
    }
    let base = temp_base(std::env::var_os("TMPDIR"));
    let base = std::fs::canonicalize(&base).unwrap_or(base);
    Ok(sys::private_dir("praeco-", Some(&base))?)
}

/// A downloaded file that passed every check.
struct Verified {
    dir: tempfile::TempDir,
    file: PathBuf,
    digest: String,
    version: String,
    kind: InstallKind,
    det: Detection,
    escalation: Vec<OsString>,
}

/// Run the whole pipeline. Emits `resolving`, `downloading`, `verifying`,
/// `installing`, `installed`; errors are returned for the caller to report
/// (the CLI turns them into `error` / `needs_terminal` events).
pub fn install(opts: &InstallOptions, emit: &mut dyn FnMut(&Event)) -> Result<Installed> {
    install_with(&Http::for_source(&opts.source), opts, emit)
}

pub fn install_with(http: &Http, opts: &InstallOptions, emit: &mut dyn FnMut(&Event)) -> Result<Installed> {
    apply(opts, fetch(http, opts, emit)?, &mut |_| Ok(()), emit)
}

/// Like `install`, but calls `quit` once the download has passed its checks and before
/// anything is replaced, for installs where the app has to quit first
/// (`InstallKind::quits_first`). An error from `quit` stops the update.
pub fn install_after(opts: &InstallOptions, quit: &mut Quit, emit: &mut dyn FnMut(&Event)) -> Result<Installed> {
    apply(opts, fetch(&Http::for_source(&opts.source), opts, emit)?, quit, emit)
}

pub type Quit<'a> = dyn FnMut(&mut dyn FnMut(&Event)) -> Result<()> + 'a;

/// For a Windows app that links praeco and updates itself: download, check, start the
/// installer, and return without waiting for it (but after the permission prompt, for an app
/// installed for all users; if that is refused, the app just goes on). The caller then quits at once, so its
/// files can be replaced. The installer has to start the app again; `opts.installer_args`
/// says how (`/P /R /UPDATE` for one made by Tauri). Returns the version.
pub fn hand_over(opts: &InstallOptions, emit: &mut dyn FnMut(&Event)) -> Result<String> {
    let v = fetch(&Http::for_source(&opts.source), opts, emit)?;
    if !v.kind.quits_first() {
        return Err(Error::new(ErrorCode::Unsupported, format!("A {} has no installer to hand over to", plain_kind(v.kind))));
    }
    emit(&Event::Installing { kind: v.kind, message: format!("Starting the installer. The app closes now and opens again when it is done.{}", admin(&v.det)) });
    installer::start(&v.file, &v.digest, &opts.installer_args, &v.det.target, v.det.all_users)?;
    // The installer runs from this folder, so it stays.
    let _ = v.dir.keep();
    Ok(v.version)
}

fn fetch(http: &Http, opts: &InstallOptions, emit: &mut dyn FnMut(&Event)) -> Result<Verified> {
    emit(&Event::Resolving { version: opts.version.trim_start_matches(['v', 'V']).to_string() });

    let det: Detection = detect::detect(&opts.env, &opts.exe);
    let Some(kind) = det.kind else {
        return Err(Error::new(ErrorCode::Unsupported, det.reason));
    };

    let releases = fetch_releases(http, &opts.source, opts.token.as_deref(), None, true)?;
    let release = find_release(&releases, &opts.version)?;
    if release.prerelease && !opts.include_prereleases {
        return Err(Error::new(ErrorCode::NoRelease, format!("{} is a prerelease; installing it needs --prereleases", release.tag)));
    }
    let asset = assets::select(release, kind, &opts.patterns, &opts.env.arch).ok_or_else(|| {
        Error::new(
            ErrorCode::NoAsset,
            format!("Release {} has no {} file for {}", release.tag, plain_kind(kind), opts.env.arch),
        )
    })?;

    // Decide how to get administrator rights before spending a download on it.
    let escalation = if kind.needs_root() { resolve_escalation(opts)? } else { Vec::new() };

    // A packslip bundle, when the release has one, replaces the checksum check.
    let plan = signed::plan(http, &opts.source, release, opts.token.as_deref(), &opts.env)?;

    if opts.require_signed && matches!(plan, Plan::Unsigned) {
        return Err(Error::new(
            ErrorCode::SignatureMissing,
            format!("Release {} of {} is not signed, and this app only takes signed releases. It was not installed.", release.tag, opts.source.label()),
        ));
    }

    let dir = private_dir()?;
    let file = verify::download(http, &opts.source, release, asset, dir.path(), &mut |bytes, total| {
        emit(&Event::Downloading { asset: asset.name.clone(), bytes, total });
    })?;
    emit(&Event::Verifying { asset: asset.name.clone() });
    let digest = match &plan {
        Plan::Signed(s) => {
            // Hash first, so the later re-check also catches a swap between here and the signature check.
            let digest = verify::sha256_file(&file)?;
            s.verify_file(&file)?;
            emit(&Event::Signed { project: s.project().to_string(), signer: s.signer.clone() });
            digest
        }
        Plan::Unsigned => verify::verify(http, &opts.source, release, asset, &file)?,
    };

    if let Some(key) = &opts.publisher_key {
        key.check(http, &opts.source, release, asset, &file)?;
        emit(&Event::Signed { project: opts.source.label(), signer: "the publisher's key".into() });
    }
    Ok(Verified { dir, file, digest, version: release.version.to_string(), kind, det, escalation })
}

fn apply(opts: &InstallOptions, v: Verified, quit: &mut Quit, emit: &mut dyn FnMut(&Event)) -> Result<Installed> {
    let Verified { dir: _dir, file, digest, version, kind, det, escalation } = v;
    match kind {
        InstallKind::Pacman | InstallKind::Deb | InstallKind::Rpm => {
            let cmd = package_command(kind, &file, &opts.env)?;
            // Narrow the window between checking the file and handing it to a root process.
            if verify::sha256_file(&file)? != digest {
                return Err(Error::new(ErrorCode::ChecksumMismatch, "The downloaded file changed after it was checked. It was not installed."));
            }
            let who = if escalation.is_empty() { "" } else { " Administrator permission is needed." };
            emit(&Event::Installing { kind, message: format!("Installing the {}.{who}", plain_kind(kind)) });
            run_elevated(&escalation, &cmd, opts.in_terminal)?;
        }
        InstallKind::Nsis => {
            quit(emit)?;
            emit(&Event::Installing { kind, message: format!("Running the new version's installer.{}", admin(&det)) });
            installer::run(&file, &digest, &opts.installer_args, &det.target, det.all_users)?;
        }
        InstallKind::AppImage => {
            emit(&Event::Installing { kind, message: format!("Replacing {} with the new version.", det.target.display()) });
            files::replace_file_atomically(&file, &det.target)?;
        }
        InstallKind::Tarball => {
            emit(&Event::Installing { kind, message: format!("Unpacking the new version over {}.", det.target.display()) });
            files::install_tarball(&file, &det.target, opts.env.home.as_deref().unwrap_or(Path::new("/")))?;
        }
        InstallKind::AppBundle => {
            emit(&Event::Installing { kind, message: format!("Replacing {} with the new version.", det.target.display()) });
            // `exe` can be a link; its real name is the one in the bundle.
            let exe = std::fs::canonicalize(&opts.exe)?;
            files::replace_bundle(&file, &det.target, exe.file_name().unwrap_or_default())?;
        }
    }
    let done = Installed { version, kind };
    emit(&Event::Installed { version: done.version.clone(), kind });
    Ok(done)
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AssetInfo {
    pub name: String,
    pub size: u64,
}

/// What `praeco check --exe` and `praeco detect` report about installing.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstallInfo {
    /// `pacman`, `deb`, `rpm`, `appimage`, `tarball`, `nsis`, `appbundle` or `unsupported`.
    pub kind: String,
    /// Can praeco update this install (and, when a release was given, is there a file for it)?
    pub supported: bool,
    pub reason: String,
    pub detail: Option<String>,
    /// What an update replaces.
    pub target: String,
    /// The asset that would be downloaded from the release.
    pub asset: Option<AssetInfo>,
}

pub fn describe(env: &Env, exe: &Path, release: Option<&Release>, patterns: &AssetPatterns) -> InstallInfo {
    let det = detect::detect(env, exe);
    let asset = det.kind.and_then(|k| release.and_then(|r| assets::select(r, k, patterns, &env.arch)));
    let missing = det.kind.is_some() && release.is_some() && asset.is_none();
    InstallInfo {
        kind: det.kind.map(|k| k.as_str().to_string()).unwrap_or_else(|| "unsupported".to_string()),
        supported: det.kind.is_some() && !missing,
        reason: if missing { format!("{}, but the release has no matching file for {}", det.reason, env.arch) } else { det.reason },
        detail: det.detail,
        target: det.target.display().to_string(),
        asset: asset.map(|a| AssetInfo { name: a.name.clone(), size: a.size }),
    }
}
