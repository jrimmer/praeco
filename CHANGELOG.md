# Changelog

## Unreleased

- Windows: apps put there by an NSIS installer (Tauri and electron-builder make such
  installers), for one user or for all, can be checked for and updated, with the CLI or the library.
  praeco checks the download while the app runs, then closes the app, runs the installer
  silently in the same folder and starts the app again. An install for all users goes
  through Windows' permission prompt. See Windows in the README.
- `hand_over` for Windows apps that link praeco and update themselves.
- `--force-quit` (`RestartSpec::force`) ends an app that does not quit when asked.
- `--publisher-key` (`InstallOptions::publisher_key`) also requires a signature by the
  publisher's own minisign key, which must name the version.
- `--require-signed` refuses a release without a packslip signature, also the first time.
- macOS: an application bundle (`MyApp.app`) can be updated from a `*.app.tar.gz`, with the CLI or
  the library. The kind is `appbundle`. The whole bundle is replaced, so its code signature
  stays valid. See macOS in the README.
- On macOS, praeco no longer takes every running app for one that has quit.
- A tarball install no longer picks a `*.app.tar.gz`.
- `InstallKind`, `InstallOptions`, `RestartSpec`, `Detection` and `Env` have new variants and fields, which matters to
  code that matches on or builds them in full. `restart::make_session_leader` is now
  `sys::detach`.

## 0.4.0 (2026-11-02)

Signed releases, built on [packslip](https://github.com/jdx/packslip). The signed
format, the verifier praeco embeds and the action that signs praeco's own releases are
packslip's; thank you to its authors.

- When a GitHub release carries a packslip bundle (`packslip*.sigstore.json`), praeco
  verifies it before downloading anything and checks the download against the signed
  digest instead of a checksum. A project that has been signed once cannot go back to
  unsigned releases (`signature_missing`); a bad or mismatched signature is
  `signature_invalid`. praeco remembers the repository ID and signer in
  `~/.config/praeco/signers.json`. Releases without a bundle, and Forgejo and GitHub
  Enterprise sources, keep the checksum check. Signing is never required.
- praeco's own releases are signed. Each carries `packslip.sigstore.json`, covering both
  binaries; see "Verifying the praeco you ship" in the README. The release workflow
  creates the release as a draft, signs, attaches the bundle and only then publishes it.
- Packaging changed. The static binary is 7.7 MB on x86_64 and 5.9 MB on aarch64 (3.2 MB
  and 2.8 MB in 0.3.1). Building from source needs Rust 1.93 (`rust-version` is now
  1.93, up from 1.85) and a C compiler, and with makepkg's default link-time optimisation
  the link fails: add `options=(!lto)` to the PKGBUILD. The README's packaging section is
  rewritten, with how to verify the binary you ship and how to sign your own app's
  releases.
- New cargo feature `signed`, on by default. Rust apps that link the library and do not
  want the signature check, or the 90 or so crates it brings (169 against 79 in a Linux
  build), use `default-features = false`.
- New `signed` event in `install`, new `signature_invalid` and `signature_missing` error
  codes, new library module `signed`.
- Test fix: scripts written by the tests no longer fail now and then with "Text file
  busy" when another test thread forks while they are being written.

## 0.3.1 (2026-10-28)

The 0.3.0 tag was never released: its release build failed one test on aarch64 (a bug
in the test, not in praeco), so nothing was published for it. 0.3.1 is the same code
with that test fixed. The 0.2.0 GitHub release was never published to crates.io; this
is the next crates.io release after 0.1.1 and includes everything in 0.2.0.

- Apps that link praeco as a library, with no `praeco` program of their own, can now
  update with the system: they register with an update command (`praeco init
  --update-cmd -- PROGRAM ARGS`, or `integrate::register`), and the system update runs
  that command through a hook of its own (`50-praeco-NAME` on Omarchy). The app's
  settings decide whether it updates; the command runs without a terminal unless
  `--needs-terminal` says it may need `sudo`. `updateall::update_hosted` is the call
  for the app's headless update.
- New library API: `integrate::{register, unregister}`, `hook::{ensure_app_hook,
  remove_app_hook}`, `updateall::Options::from_process`, `SourceSpec::from(&Source)`.
  `update-all` reports such apps as `hosted` and leaves them to their own hook.
- Registrations may omit `version_cmd` when they have an `update_cmd`; `registry::App`
  gains `update_cmd` and `needs_terminal`, so code that builds one by hand must set them.

## 0.2.0 (2026-10-28)

- New `praeco init`: an app registers itself once (name, source, executable) and
  praeco adds itself to the system's update command where there is one.
- New `praeco update-all`: updates every registered app silently, one failure never
  stopping the others, with sudo from the current terminal when there is one.
- `praeco init --remove --name NAME` takes an app back out, and the system hook with
  the last one. Files praeco did not write are never deleted.
- On Omarchy, `praeco init` adds a `post-update` hook, so `omarchy update` also
  updates the registered apps with the password it already asked for. The hook is
  installed with `omarchy-hook-install` when it is available.
- Dialog mode now recognises the polkit agent that Omarchy and other Quickshell
  desktops run inside the `quickshell` process, so installs there show the
  desktop's permission prompt instead of falling back to a terminal.
- Library: `detect::Env` has a new public field, `config_home` (`XDG_CONFIG_HOME`).
  Code that builds an `Env` by hand must set it; `Env::from_process()` does.

## 0.1.1 (2026-10-26)

Packaging and documentation only; praeco behaves as in 0.1.0.

- Each GitHub release now carries static binaries for x86_64 and aarch64 Linux,
  each with a `.sha256` file, and a `SHA256SUMS` listing both.
- Published on crates.io: Rust apps can `cargo add praeco`.
- The README has a table of contents, says how an app ships and updates its own
  praeco, and its examples call praeco by full path and use a placeholder app.

## 0.1.0 (2026-10-26)

First release: `check`, `detect` and `install` for apps released on GitHub or
Forgejo, installed as a pacman, deb or rpm package, an AppImage or a tarball, with
SHA-256 verification, a permission dialog or terminal fallback, and restart.
