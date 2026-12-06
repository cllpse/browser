//! Extensions from the Chrome Web Store, installed and kept up to date:
//! Proton Pass, for its autofill in pages.
//!
//! - Chromium loads extensions only as it starts (`--load-extension`, see
//!   `cef_app.rs`), so a new or updated extension is used from the next
//!   start on. Each start loads the newest version on disk; the update check
//!   runs in the background, at most daily.
//! - An extension is unpacked from its Web Store package (CRX3) into
//!   `<data>/extensions/<id>/<version>`, with the package's public key put in
//!   its manifest as `"key"`, so it keeps its Web Store ID. (Proton's
//!   sign-in pages message Proton Pass by that ID.)
//! - Packages come over HTTPS from Google's update service, which gives
//!   their SHA-256 too. The package must be signed with a key that hashes to
//!   the extension's ID.
//! - In our tabs, extensions' service workers and content scripts run. But
//!   our tabs aren't Chrome tabs (`chrome.tabs` and `chrome.windows` find
//!   none, and can't open one), and pages of the extension's own can't be
//!   opened in them, so there's no toolbar popup.
//! - So each of the extension's pages loads `extensions/tabs.js` first, which
//!   opens web pages asked for with `chrome.tabs.create` (or
//!   `chrome.windows.create`) in a tab of ours. That's how Proton Pass's
//!   sign-in opens, from the menu it shows in login fields; the signed-in
//!   session then comes back to it from Proton's page by message.
//!
//! `BROWSER_NO_EXTENSIONS=1` turns this off.

use sha2::{Digest as _, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

/// Web Store ID, and name for messages.
const EXTENSIONS: &[(&str, &str)] = &[("ghmbeldphafepmbegfdlkpapadhbakde", "Proton Pass")];

/// How often to ask whether an extension has an update.
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// When the update check last ran for an extension: this file's mtime.
const CHECKED: &str = ".checked";

/// Loaded first by an extension's pages (see the module docs).
const TABS_SCRIPT: &str = include_str!("extensions/tabs.js");
const TABS_SCRIPT_NAME: &str = "browser-tabs.js";

/// The newest installed version of each extension, to load. Removes older
/// versions and unfinished installs: nothing uses them before Chromium
/// starts.
pub fn installed() -> Vec<PathBuf> {
    if !enabled() {
        return Vec::new();
    }
    EXTENSIONS
        .iter()
        .filter_map(|(id, name)| {
            let dir = newest(&root().join(id), true)?;
            // Also brings the script up to date in what's installed.
            if let Err(error) = add_tabs_script(&dir) {
                eprintln!("browser: can't prepare {name}: {error}");
            }
            Some(dir)
        })
        .collect()
}

/// Installs missing extensions and updates the others, in the background.
pub fn start() {
    if !enabled() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("extensions".into())
        .spawn(|| {
            loop {
                for (id, name) in EXTENSIONS {
                    if let Err(error) = keep_up_to_date(id) {
                        eprintln!("browser: can't install or update {name}: {error}");
                    }
                }
                std::thread::sleep(Duration::from_secs(60 * 60));
            }
        });
    if let Err(error) = spawned {
        eprintln!("browser: can't start the extension updater: {error}");
    }
}

fn enabled() -> bool {
    std::env::var_os("BROWSER_NO_EXTENSIONS").is_none()
}

fn root() -> PathBuf {
    crate::cef_app::data_dir().join("extensions")
}

/// The newest version's directory in `dir`. With `prune`, removes the other
/// versions and anything else that isn't an installed version.
fn newest(dir: &Path, prune: bool) -> Option<PathBuf> {
    let mut versions: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let version = entry.file_name().to_str().and_then(parse_version);
        match version {
            Some(version) if path.join("manifest.json").is_file() => versions.push((version, path)),
            _ if prune => {
                let _ = fs::remove_dir_all(&path);
            }
            _ => {}
        }
    }
    versions.sort();
    let (_, newest) = versions.pop()?;
    if prune {
        for (_, old) in versions {
            let _ = fs::remove_dir_all(old);
        }
    }
    Some(newest)
}

/// `1.45.0` as `[1, 45, 0]`.
fn parse_version(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|part| part.parse().ok()).collect()
}

/// Asks the Web Store for a newer version than the one installed (if it
/// didn't lately), and installs it.
fn keep_up_to_date(id: &str) -> Result<(), String> {
    let dir = root().join(id);
    let checked = dir.join(CHECKED);
    let fresh = fs::metadata(&checked)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .is_some_and(|age| age < CHECK_EVERY);
    if fresh {
        return Ok(());
    }
    let current = newest(&dir, false)
        .and_then(|path| Some(path.file_name()?.to_str()?.to_string()))
        .unwrap_or_else(|| "0.0.0".into());
    let response = String::from_utf8(get(&update_url(id, &current), 1024 * 1024)?)
        .map_err(|e| e.to_string())?;
    if let Some(update) = Update::parse(&response)? {
        let package = get(&update.url, 256 * 1024 * 1024)?;
        if hex(&Sha256::digest(&package)) != update.sha256.to_ascii_lowercase() {
            return Err("the package doesn't match its checksum".into());
        }
        install(id, &dir, &package)?;
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::write(&checked, b"").map_err(|e| e.to_string())
}

/// Google's update check for `id`, from version `current`.
fn update_url(id: &str, current: &str) -> String {
    use cef::sys::{
        CHROME_VERSION_BUILD, CHROME_VERSION_MAJOR, CHROME_VERSION_MINOR, CHROME_VERSION_PATCH,
    };
    format!(
        "https://clients2.google.com/service/update2/crx?prodversion={CHROME_VERSION_MAJOR}.\
         {CHROME_VERSION_MINOR}.{CHROME_VERSION_BUILD}.{CHROME_VERSION_PATCH}\
         &acceptformat=crx3&x=id%3D{id}%26v%3D{current}%26uc"
    )
}

/// A newer version, from the update check's answer.
#[derive(Debug, PartialEq)]
struct Update {
    url: String,
    sha256: String,
}

impl Update {
    /// `None` when there's no update.
    fn parse(response: &str) -> Result<Option<Self>, String> {
        let start = response
            .find("<updatecheck ")
            .ok_or("the update service gave no answer for the extension")?;
        let tag = &response[start..];
        let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
        let attribute = |name: &str| {
            let value = tag.split(&format!(" {name}=\"")).nth(1)?;
            Some(value[..value.find('"')?].replace("&amp;", "&"))
        };
        match attribute("status").as_deref() {
            Some("noupdate") => Ok(None),
            Some("ok") => match (attribute("codebase"), attribute("hash_sha256")) {
                (Some(url), Some(sha256)) if url.starts_with("https://") => {
                    Ok(Some(Self { url, sha256 }))
                }
                _ => Err("the update service's answer lacks the package".into()),
            },
            status => Err(format!("the update service says {status:?}")),
        }
    }
}

fn get(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();
    agent
        .get(url)
        .call()
        .and_then(|mut response| response.body_mut().with_config().limit(limit).read_to_vec())
        .map_err(|e| e.to_string())
}

/// Unpacks `package` into `dir/<its version>`.
fn install(id: &str, dir: &Path, package: &[u8]) -> Result<(), String> {
    let (key, archive) = open_crx(package, id)?;
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let unpacking = dir.join(format!(".unpacking-{}", std::process::id()));
    let _ = fs::remove_dir_all(&unpacking);
    let unpacked = (|| {
        zip::ZipArchive::new(io::Cursor::new(archive))
            .and_then(|mut zip| zip.extract(&unpacking))
            .map_err(|e| e.to_string())?;
        let manifest_path = unpacking.join("manifest.json");
        let manifest = fs::read_to_string(&manifest_path).map_err(|e| e.to_string())?;
        let mut manifest: serde_json::Value =
            serde_json::from_str(manifest.trim_start_matches('\u{feff}'))
                .map_err(|e| e.to_string())?;
        let version = manifest["version"]
            .as_str()
            .filter(|version| parse_version(version).is_some())
            .ok_or("the manifest has no version")?
            .to_string();
        use base64::Engine as _;
        manifest["key"] = base64::engine::general_purpose::STANDARD.encode(key).into();
        let manifest = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        fs::write(&manifest_path, manifest).map_err(|e| e.to_string())?;
        add_tabs_script(&unpacking)?;
        Ok::<_, String>(version)
    })();
    let result = unpacked.and_then(|version| {
        let target = dir.join(&version);
        if target.exists() {
            return Ok(());
        }
        fs::rename(&unpacking, &target).map_err(|e| e.to_string())
    });
    let _ = fs::remove_dir_all(&unpacking);
    result
}

/// Puts `TABS_SCRIPT` in the unpacked extension at `dir`, and loads it in
/// each of its pages ahead of their own scripts. Does nothing where that's
/// done already.
fn add_tabs_script(dir: &Path) -> Result<(), String> {
    let script = dir.join(TABS_SCRIPT_NAME);
    if fs::read_to_string(&script).ok().as_deref() != Some(TABS_SCRIPT) {
        fs::write(&script, TABS_SCRIPT).map_err(|e| e.to_string())?;
    }
    for entry in fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|extension| extension != "html") {
            continue;
        }
        let page = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        if let Some(page) = with_tabs_script(&page) {
            fs::write(&path, page).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// `page` with `TABS_SCRIPT_NAME` loaded before its first script, or `None`
/// if it has no scripts or already loads it.
fn with_tabs_script(page: &str) -> Option<String> {
    if page.contains(TABS_SCRIPT_NAME) {
        return None;
    }
    let first = page.find("<script")?;
    let tag = format!(r#"<script src="/{TABS_SCRIPT_NAME}" charset="UTF-8"></script>"#);
    Some(format!("{}{tag}{}", &page[..first], &page[first..]))
}

/// The public key a CRX3 package was signed with for extension `id`, and
/// its zip archive.
fn open_crx<'a>(package: &'a [u8], id: &str) -> Result<(&'a [u8], &'a [u8]), String> {
    let invalid = || "not a CRX3 package".to_string();
    if package.get(..4) != Some(b"Cr24") {
        return Err(invalid());
    }
    let word = |at: usize| {
        package
            .get(at..at + 4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()) as usize)
    };
    if word(4) != Some(3) {
        return Err(invalid());
    }
    let header_len = word(8).ok_or_else(invalid)?;
    let header = package.get(12..12 + header_len).ok_or_else(invalid)?;
    let archive = &package[12 + header_len..];
    // CrxFileHeader: RSA (2) and ECDSA (3) proofs, each with its public key (1).
    let key = protobuf_fields(header)
        .filter(|(field, _)| matches!(field, 2 | 3))
        .filter_map(|(_, proof)| protobuf_fields(proof).find(|(field, _)| *field == 1))
        .map(|(_, key)| key)
        .find(|key| extension_id(key) == id)
        .ok_or("the package isn't signed with the extension's key")?;
    Ok((key, archive))
}

/// The length-delimited fields of a protobuf message: (field number, bytes).
fn protobuf_fields(mut message: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    fn varint(bytes: &mut &[u8]) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = bytes.split_first()?;
            *bytes = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }
    std::iter::from_fn(move || {
        loop {
            let tag = varint(&mut message)?;
            match tag & 7 {
                0 => {
                    varint(&mut message)?;
                }
                1 => message = message.get(8..)?,
                5 => message = message.get(4..)?,
                2 => {
                    let len = usize::try_from(varint(&mut message)?).ok()?;
                    let value = message.get(..len)?;
                    message = &message[len..];
                    return Some((tag >> 3, value));
                }
                _ => return None,
            }
        }
    })
}

/// An extension's ID: the first half of its key's SHA-256, a–p for each
/// hex digit.
fn extension_id(key: &[u8]) -> String {
    Sha256::digest(key)[..16]
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0xf])
        .map(|digit| char::from(b'a' + digit))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_update_check() {
        let ok = r#"<gupdate><app appid="x" status="ok"><updatecheck _esbAllowlist="true" codebase="https://example.com/x.crx" hash_sha256="AB12" status="ok" version="1.45.0"/></app></gupdate>"#;
        assert_eq!(
            Update::parse(ok),
            Ok(Some(Update {
                url: "https://example.com/x.crx".into(),
                sha256: "AB12".into()
            }))
        );
        let none = r#"<gupdate><app status="ok"><updatecheck _esbAllowlist="true" status="noupdate"/></app></gupdate>"#;
        assert_eq!(Update::parse(none), Ok(None));
        assert!(Update::parse("<gupdate/>").is_err());
    }

    #[test]
    fn loads_the_tabs_script_first() {
        let page = "<html><head><link rel=\"stylesheet\" href=\"a.css\" /></head>\n\
                    <body><script src=\"polyfills.js\"></script><script src=\"app.js\" defer></script></body></html>";
        let patched = with_tabs_script(page).expect("the page has scripts");
        let tabs = patched.find("/browser-tabs.js").unwrap();
        assert!(tabs < patched.find("polyfills.js").unwrap());
        assert_eq!(patched.matches("<script").count(), 3);
        assert_eq!(with_tabs_script(&patched), None, "added once");
        assert_eq!(with_tabs_script("<html><body>text</body></html>"), None);
    }

    #[test]
    fn computes_extension_ids() {
        // Proton Pass's public key (from its Web Store package), and its ID.
        const KEY: &str = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAiZt8pKnvrDkvOuKzjfj1TtrPc0lwlUc/pvAOAoLmtQ9i5IdVisA7m4zqLKFONapyI3FWPsThpGRteYpLSgIf0LY8E2TGCHRDobYMLagS7OAbVySapvYCqj4LBQ7EOSYNVOEOUgyTAWqDB4udB6vgQXkRV6f2n2hAsAvrkutW1U4Unovg1zksp24bOTwyOxM5rJ6vbqGVzuhiblqaOpinmN+TQ53+8xCmVduWrQCMO3I+/hOPmw6S9nPMFj1Wsc+qIsNMCLT8kEGRGa51gw7ZK7TaYQ1MGB/O+lbUjcL5bjYYvcYXA7bL3Ol8vhSLN5yhhxox9w19O/+bwoyib4OAHQIDAQAB";
        use base64::Engine as _;
        let key = base64::engine::general_purpose::STANDARD
            .decode(KEY)
            .unwrap();
        assert_eq!(extension_id(&key), EXTENSIONS[0].0);
    }

    #[test]
    fn rejects_packages_signed_for_another_extension() {
        let mut proof = vec![0x0a, 3];
        proof.extend_from_slice(b"key");
        let mut header = vec![0x12, proof.len() as u8];
        header.extend_from_slice(&proof);
        let mut package = b"Cr24".to_vec();
        package.extend_from_slice(&3u32.to_le_bytes());
        package.extend_from_slice(&(header.len() as u32).to_le_bytes());
        package.extend_from_slice(&header);
        package.extend_from_slice(b"PK");
        let id = extension_id(b"key");
        assert_eq!(open_crx(&package, &id), Ok((&b"key"[..], &b"PK"[..])));
        assert!(open_crx(&package, "ghmbeldphafepmbegfdlkpapadhbakde").is_err());
        assert!(open_crx(b"PK\x03\x04", &id).is_err());
    }
}
