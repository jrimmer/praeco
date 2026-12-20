//! A second proof, for apps that want one: the publisher's own minisign key, built
//! into the app. The packslip signature says the repository's release workflow made
//! the file; this one says the holder of the key agreed to it. Someone who takes over
//! the repository has the first and not the second.
//!
//! The signature is an asset beside the file: `<asset>.minisig` as minisign writes it,
//! or `<asset>.sig` as Tauri's signer does (the same text in base64). Its trusted
//! comment, which the key also signs, must name the version (`version:1.2.3`, as
//! `tauri signer sign --app-version` adds), so an old file cannot be offered as a new one.

use crate::error::{Error, ErrorCode, Result};
use crate::http::Http;
use crate::release::{Asset, Release};
use crate::source::Source;
use crate::{verify, version};
use minisign_verify::{PublicKey, Signature};
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct Key {
    key: PublicKey,
    text: String,
}

/// Tauri keeps minisign's text in base64; minisign itself does not.
fn text_of(s: &str) -> String {
    use base64::Engine as _;
    let s = s.trim();
    base64::engine::general_purpose::STANDARD.decode(s).ok().and_then(|b| String::from_utf8(b).ok()).unwrap_or_else(|| s.to_string())
}

impl Key {
    /// A public key: minisign's `RW...` line, its whole `.pub` file, or either as Tauri writes it.
    pub fn parse(s: &str) -> Result<Key> {
        let text = text_of(s);
        let text = text.trim();
        let key = if text.contains('\n') { PublicKey::decode(text) } else { PublicKey::from_base64(text) };
        key.map(|key| Key { key, text: s.trim().to_string() }).map_err(|e| Error::new(ErrorCode::Usage, format!("That is not a minisign public key: {e}")))
    }

    /// The key as it was given to `parse`.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Check `file`, the download of `asset`, against the key and the release's version.
    pub fn check(&self, http: &Http, source: &Source, release: &Release, asset: &Asset, file: &Path) -> Result<()> {
        let beside = ["minisig", "sig"].iter().find_map(|x| {
            let name = format!("{}.{x}", asset.name);
            release.assets.iter().find(|a| a.name == name)
        });
        let Some(beside) = beside else {
            return Err(Error::new(
                ErrorCode::SignatureMissing,
                format!("Release {} has no signature for {} from the publisher's key. It was not installed.", release.tag, asset.name),
            ));
        };
        let signature = verify::fetch_text(http, source, release, beside)?;
        self.check_text(&signature, &release.version, file).map_err(|why| {
            Error::new(ErrorCode::SignatureInvalid, format!("The publisher's signature on {} did not check out: {why}. It was not installed.", asset.name))
        })
    }

    fn check_text(&self, signature: &str, want: &semver::Version, file: &Path) -> std::result::Result<(), String> {
        let sig = Signature::decode(text_of(signature).trim()).map_err(|e| e.to_string())?;
        let mut v = self.key.verify_stream(&sig).map_err(|e| e.to_string())?;
        let mut f = std::fs::File::open(file).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            v.update(&buf[..n]);
        }
        v.finalize().map_err(|e| e.to_string())?;
        // Only now is the comment known to come from the key's holder.
        let named = sig.trusted_comment().split_whitespace().find_map(|w| w.strip_prefix("version:")).and_then(version::parse);
        match named {
            Some(v) if version::same(&v, want) => Ok(()),
            Some(v) => Err(format!("it is for version {v}, not {want}")),
            None => Err("it does not say which version it is for".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Made once with a throwaway key, over the bytes "the new version".
    const PUB: &str = "RWRwcmFlY28hIfWUHDw886SeMEQl/aLuI1lU+2MDbPU4C8ZImYKyvC3r";
    const TAURI_PUB: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkKUldSd2NtRmxZMjhoSWZXVUhEdzg4NlNlTUVRbC9hTHVJMWxVKzJNRGJQVTRDOFpJbVlLeXZDM3IK";
    const SIG: &str = "untrusted comment: signature\nRURwcmFlY28hIepB6VidiGQ0Q1TKYtjQ0WDC2eN5AiCiJ3xw7jnxD3cBwX/OTOuwV5LPhHSCPLu0GAsqr73ypvLqR3n/J6amKww=\ntrusted comment: timestamp:1\tfile:app\tversion:1.2.0\nvDHRk2D+rYf5ZMLt16oFVC3Oo16dzQ890ZKkrVS/+2L6m7/RvP1c6uKDKnlKFMSCEjGLsh5Xy6jeEdFE3iFaBg==\n";
    const NO_VERSION: &str = "untrusted comment: signature\nRURwcmFlY28hIepB6VidiGQ0Q1TKYtjQ0WDC2eN5AiCiJ3xw7jnxD3cBwX/OTOuwV5LPhHSCPLu0GAsqr73ypvLqR3n/J6amKww=\ntrusted comment: timestamp:1\tfile:app\nm30DW20xtIEES+3EY6AdXEXdmS3v+oWLFYV97DLVJlg9oFIb0InAFzAB5meYyqrpSeP30N794QtI9OjSlAzCCw==\n";

    fn check(key: &str, sig: &str, version: &str, file: &[u8]) -> std::result::Result<(), String> {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("app");
        std::fs::write(&f, file).unwrap();
        Key::parse(key).unwrap().check_text(sig, &semver::Version::parse(version).unwrap(), &f)
    }

    #[test]
    fn a_good_signature_in_either_form() {
        use base64::Engine as _;
        let tauri = base64::engine::general_purpose::STANDARD.encode(SIG);
        for key in [PUB, TAURI_PUB] {
            for sig in [SIG, &tauri] {
                check(key, sig, "1.2.0", b"the new version").unwrap();
            }
        }
    }

    #[test]
    fn anything_else_is_refused() {
        let other = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        assert!(check(PUB, SIG, "1.2.0", b"another file").is_err());
        assert!(check(other, SIG, "1.2.0", b"the new version").is_err());
        assert!(check(PUB, SIG, "1.3.0", b"the new version").unwrap_err().contains("for version 1.2.0"), "an old file under a new number");
        assert!(check(PUB, NO_VERSION, "1.2.0", b"the new version").unwrap_err().contains("which version"));
        let edited = SIG.replace("version:1.2.0", "version:1.3.0");
        assert!(check(PUB, &edited, "1.3.0", b"the new version").is_err(), "the comment is signed too");
        assert!(check(PUB, "nonsense", "1.2.0", b"the new version").is_err());
        assert!(Key::parse("nonsense").is_err());
    }
}
