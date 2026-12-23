//! New versions: asks GitHub once a day which release is the latest, tells the user, and on their
//! word downloads the installer and opens it. Nothing is sent but the request itself.
//!
//! The host may be SYSTEM, so the download never touches the disk with those rights: it is read
//! into memory, checked against the SHA-256 GitHub publishes for the file, then saved to the user's
//! Downloads folder and started as the user. The installer asks for administrator rights itself.

use crate::host_platform::{config::Config, sys, tray, user_files};
use anyhow::{bail, ensure, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const LATEST: &str = "https://api.github.com/repos/E5N97/aether/releases/latest";
const FILES: &str = "https://github.com/E5N97/aether/releases/download/";
const PAGE: &str = "https://github.com/E5N97/aether/releases/latest";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const LARGEST: u64 = 200 << 20;

#[derive(Clone, Debug, PartialEq)]
struct Release {
    version: String,
    file: String,
    url: String,
    sha256: String,
}

/// The newer release found last.
static FOUND: Mutex<Option<Release>> = Mutex::new(None);
/// A dialog or a download is open: a second click does nothing.
static BUSY: AtomicBool = AtomicBool::new(false);

fn number(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|p| p.parse().ok());
    let v = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(v)
}

/// The release in GitHub's answer, if it is newer than `have`.
fn newer(json: &str, have: &str) -> Result<Option<Release>> {
    let r: serde_json::Value = serde_json::from_str(json).context("not an answer from GitHub")?;
    let tag = r["tag_name"].as_str().context("no version in GitHub's answer")?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let latest = number(version).with_context(|| format!("unknown version {tag:?}"))?;
    if Some(latest) <= number(have) || r["draft"] == true || r["prerelease"] == true {
        return Ok(None);
    }
    let file = format!("Aether-Setup-{version}.exe");
    let assets = r["assets"].as_array().context("no files in the release")?;
    // Published before its installer was uploaded: not yet, then.
    let Some(a) = assets.iter().find(|a| a["name"] == file.as_str()) else { return Ok(None) };
    let url = a["browser_download_url"].as_str().unwrap_or_default().to_string();
    let sha256 = a["digest"].as_str().and_then(|d| d.strip_prefix("sha256:")).unwrap_or_default().to_lowercase();
    ensure!(url.starts_with(FILES), "the download is somewhere unexpected: {url}");
    ensure!(sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()), "GitHub gives no checksum for {file}");
    Ok(Some(Release { version: version.to_string(), file, url, sha256 }))
}

/// Windows' own curl, HTTPS only, into memory.
fn get(url: &str, seconds: u32, largest: u64) -> Result<Vec<u8>> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut child = std::process::Command::new(sys::system32_exe("curl.exe"))
        .args(["-q", "-sS", "-f", "-L", "--proto", "=https", "--proto-redir", "=https", "--connect-timeout", "15", "-A", "Aether"])
        .args(["--max-time", &seconds.to_string(), "--max-filesize", &largest.to_string(), "--", url])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("curl.exe")?;
    let mut data = Vec::new();
    child.stdout.take().context("curl.exe")?.take(largest + 1).read_to_end(&mut data)?;
    if data.len() as u64 > largest {
        let _ = child.kill();
        let _ = child.wait();
        bail!("the file is too large");
    }
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("curl: "));
    Ok(data)
}

fn check(have: &str) -> Result<Option<Release>> {
    newer(std::str::from_utf8(&get(LATEST, 30, 4 << 20)?)?, have)
}

fn download(r: &Release) -> Result<Vec<u8>> {
    let data = get(&r.url, 1800, LARGEST)?;
    let sum = crate::transport::fingerprint_hex(&crate::transport::sha256(&data));
    ensure!(sum.eq_ignore_ascii_case(&r.sha256), "the download is damaged (its checksum is wrong)");
    Ok(data)
}

/// Into `dir`, never over another file; one that is the same already will do.
fn save(dir: &Path, file: &str, data: &[u8]) -> Result<PathBuf> {
    let stem = file.strip_suffix(".exe").unwrap_or(file);
    for n in 1..100 {
        let path = dir.join(if n == 1 { file.to_string() } else { format!("{stem} ({n}).exe") });
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut f) => {
                if let Err(e) = std::io::Write::write_all(&mut f, data) {
                    drop(f);
                    let _ = std::fs::remove_file(&path);
                    return Err(e.into());
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(&path).is_ok_and(|d| d == data) {
                    return Ok(path);
                }
            }
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        }
    }
    bail!("too many copies of {file} in {}", dir.display())
}

fn found(tray: &tray::Tray, r: Option<Release>) {
    tray.set_update(r.as_ref().map(|r| r.version.clone()));
    *FOUND.lock().unwrap() = r;
}

/// Once a day while the host runs, unless switched off in the menu.
pub fn watch(tray: tray::Tray) {
    std::thread::Builder::new()
        .name("aether-update".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_secs(60)); // signing in, connecting: not now
            let mut asked: Option<Instant> = None;
            loop {
                if Config::load().check_updates && asked.is_none_or(|t| t.elapsed() >= Duration::from_secs(24 * 3600)) {
                    match check(VERSION) {
                        Ok(r) => {
                            asked = Some(Instant::now());
                            found(&tray, r.clone());
                            // One notice per version; the menu keeps offering it.
                            if let Some(r) = r.filter(|r| Config::load().update_told.as_ref() != Some(&r.version)) {
                                println!("update: {} is available (this is {VERSION})", r.version);
                                tray.toast_for(&format!("Aether {} is available", r.version), "Click here to install it, or later from Aether's icon in the taskbar.", tray::Action::Update);
                                let _ = Config::update(|c| c.update_told = Some(r.version));
                            }
                        }
                        Err(e) => eprintln!("update: could not check: {e:#}"),
                    }
                }
                std::thread::sleep(Duration::from_secs(3600));
            }
        })
        .ok();
}

/// From the menu or the notice, on a thread of its own: dialogs wait for the user.
fn one_at_a_time(f: impl FnOnce() + Send + 'static) {
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        struct Done;
        impl Drop for Done {
            fn drop(&mut self) {
                BUSY.store(false, Ordering::Release);
            }
        }
        let _done = Done;
        f();
    });
}

/// "Check for updates now".
pub fn check_now(tray: tray::Tray) {
    one_at_a_time(move || match check(VERSION) {
        Ok(None) => {
            found(&tray, None);
            tray::info_box(&format!("You have the latest version of Aether, {VERSION}."));
        }
        Ok(Some(r)) => {
            found(&tray, Some(r.clone()));
            install(&tray, &r);
        }
        Err(e) => failed("Could not check for updates", &e),
    });
}

/// "Update to Aether …".
pub fn install_found(tray: tray::Tray) {
    let Some(r) = FOUND.lock().unwrap().clone() else { return check_now(tray) };
    one_at_a_time(move || install(&tray, &r));
}

fn install(tray: &tray::Tray, r: &Release) {
    let v = &r.version;
    if !tray::confirm(&format!(
        "Aether {v} is available. You have {VERSION}.\n\nDownload it and open the installer? It is saved to your Downloads folder. Windows asks for your approval, and a connected device is disconnected for a few seconds."
    )) {
        return;
    }
    tray.toast(&format!("Downloading Aether {v}"), "The installer opens when it is ready.");
    let done = (|| -> Result<()> {
        let data = download(r)?;
        let dir = user_files::downloads()?;
        let mut saved = None;
        user_files::as_user(&mut || saved = Some(save(&dir, &r.file, &data)))?;
        let path = saved.context("not saved")??;
        println!("update: {} downloaded and checked; opening the installer", r.file);
        sys::start_for_user(&path).map_err(anyhow::Error::msg)
    })();
    if let Err(e) = done {
        failed(&format!("Could not install Aether {v}"), &e);
    }
}

fn failed(what: &str, e: &anyhow::Error) {
    eprintln!("update: {what}: {e:#}");
    if tray::confirm(&format!("{what}:\n\n{e:#}\n\nOpen the download page instead?")) {
        if let Err(e) = sys::run_for_user("explorer.exe", PAGE) {
            tray::error_box(&format!("Could not open {PAGE}:\n\n{e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(tag: &str, url: &str, digest: &str) -> String {
        let file = format!("Aether-Setup-{}.exe", tag.trim_start_matches('v'));
        serde_json::json!({ "tag_name": tag, "draft": false, "prerelease": false, "assets": [
            { "name": "Aether-Host-1.0.17.dmg", "browser_download_url": "https://example.com/x", "digest": null },
            { "name": file, "browser_download_url": url, "digest": digest },
        ]})
        .to_string()
    }

    #[test]
    fn only_newer_versions() {
        let sum = format!("sha256:{}", "ab".repeat(32));
        let url = format!("{FILES}v1.0.17/Aether-Setup-1.0.17.exe");
        let a = answer("v1.0.17", &url, &sum);
        let r = newer(&a, "1.0.16").unwrap().unwrap();
        assert_eq!((r.version.as_str(), r.file.as_str(), r.sha256.len()), ("1.0.17", "Aether-Setup-1.0.17.exe", 64));
        assert_eq!(newer(&a, "1.0.17").unwrap(), None);
        assert_eq!(newer(&a, "1.1.0").unwrap(), None);
        assert!(newer(&answer("v1.0.100", &url, &sum), "1.0.99").unwrap().is_some(), "numbers, not text");
        assert_eq!(newer(&a.replace("Aether-Setup", "Other"), "1.0.16").unwrap(), None, "no installer yet");
        assert_eq!(newer(&a.replace("\"prerelease\":false", "\"prerelease\":true"), "1.0.16").unwrap(), None);
    }

    #[test]
    fn nothing_unexpected_is_downloaded() {
        let sum = format!("sha256:{}", "ab".repeat(32));
        let url = format!("{FILES}v1.0.17/Aether-Setup-1.0.17.exe");
        assert!(newer(&answer("v1.0.17", "https://github.com.example.com/a.exe", &sum), "1.0.16").is_err());
        assert!(newer(&answer("v1.0.17", &url, ""), "1.0.16").is_err(), "no checksum");
        assert!(newer(&answer("v1.0.17\\..\\x", &url, &sum), "1.0.16").is_err());
        assert!(newer("{\"message\":\"rate limit\"}", "1.0.16").is_err());
    }

    #[test]
    fn saving_never_replaces_a_file() {
        let dir = std::env::temp_dir().join(format!("aether-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("A.exe"), b"mine").unwrap();
        let p = save(&dir, "A.exe", b"new").unwrap();
        assert_eq!(p, dir.join("A (2).exe"));
        assert_eq!(save(&dir, "A.exe", b"new").unwrap(), p, "the same download again");
        assert_eq!(std::fs::read(dir.join("A.exe")).unwrap(), b"mine");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The real thing, up to saving: `cargo test -p aether-host -- --ignored from_github --nocapture`
    #[test]
    #[ignore]
    fn from_github() {
        let r = check("1.0.0").unwrap().expect("a release");
        eprintln!("latest: {r:?}");
        let data = download(&r).unwrap();
        assert!(data.starts_with(b"MZ"));
        eprintln!("{} bytes, checksum right", data.len());
        assert!(download(&Release { sha256: "0".repeat(64), ..r }).is_err(), "a wrong checksum is refused");
        assert_eq!(check("99.0.0").unwrap(), None);
    }
}
