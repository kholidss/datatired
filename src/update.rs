//! Check for Updates / Update and Restart from the GitHub releases that `scripts/bundle*.sh` publish
//! and `install.sh` installs: the macOS arm64 `.app` and the Windows x64 `.exe`.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const REPO: &str = "kholidss/datatired";
pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

pub struct Release {
    pub version: String,
    pub notes: String,
    pub page: String,
}

/// Release asset of this platform's build; `None` where no build is published.
fn asset(version: &str) -> Option<String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some(format!("DataTired-{version}-macos-arm64.zip")),
        ("windows", "x86_64") => Some(format!("DataTired-{version}-windows-x64.zip")),
        _ => None,
    }
}

/// A build for this platform is published, so it can update itself.
pub fn supported() -> bool {
    asset("").is_some()
}

/// curl ships with macOS and Windows 10+.
fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = crate::config::quiet("curl")
        .args(["-fsSL", "--connect-timeout", "15", "--max-time", "600"])
        .args(args)
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(out.stdout)
}

/// Latest published release (blocking: call it off the UI thread).
pub fn latest() -> Result<Release, String> {
    parse_release(&curl(&["-H", "Accept: application/vnd.github+json", &format!("https://api.github.com/repos/{REPO}/releases/latest")])?)
}

fn parse_release(body: &[u8]) -> Result<Release, String> {
    let v: serde_json::Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let tag = v["tag_name"].as_str().ok_or("no published release")?;
    Ok(Release {
        version: tag.trim_start_matches('v').into(),
        notes: v["body"].as_str().unwrap_or_default().replace("\r\n", "\n"),
        page: v["html_url"].as_str().unwrap_or_default().into(),
    })
}

/// `a` is a later version than `b` (dotted numbers).
pub fn newer(a: &str, b: &str) -> bool {
    let n = |s: &str| s.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    n(a) > n(b)
}

/// The installed app this process runs from: the `.app` bundle (macOS) or the `.exe` (Windows).
pub fn installed_app() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if cfg!(target_os = "macos") {
        exe.ancestors()
            .nth(3)
            .filter(|p| p.extension().is_some_and(|e| e == "app"))
            .map(Path::to_path_buf)
            .ok_or_else(|| "DataTired is not running from DataTired.app (development build)".into())
    } else {
        Ok(exe)
    }
}

/// Downloads `version`, checks its SHA-256 and swaps it in place of `app` (blocking). The running
/// process keeps working; the new version starts with the next launch.
pub fn install(version: &str, app: &Path) -> Result<(), String> {
    let name = asset(version).ok_or("no DataTired build for this platform")?;
    let dir = app.parent().ok_or("unexpected install location")?;
    // staged next to the app: same volume, so the swap is two renames
    let stage = dir.join(".DataTired-update");
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| format!("cannot write to {}: {e}", dir.display()))?;
    let res = download_and_swap(version, &name, app, &stage);
    let _ = std::fs::remove_dir_all(&stage);
    res
}

fn download_and_swap(version: &str, name: &str, app: &Path, stage: &Path) -> Result<(), String> {
    let url = format!("https://github.com/{REPO}/releases/download/v{version}/{name}");
    let zip = stage.join(name);
    curl(&["-o", &zip.to_string_lossy(), &url])?;
    let sum = curl(&[&format!("{url}.sha256")])?;
    let expected = String::from_utf8_lossy(&sum).split_whitespace().next().unwrap_or_default().to_lowercase();
    let bytes = std::fs::read(&zip).map_err(|e| e.to_string())?;
    if sha256_hex(&bytes) != expected {
        return Err(format!("checksum mismatch for {name}"));
    }
    // ditto keeps the bundle's signature and attributes; Windows 10+ has bsdtar
    let (cmd, args): (&str, Vec<String>) = if cfg!(target_os = "macos") {
        ("ditto", vec!["-x".into(), "-k".into(), zip.to_string_lossy().into(), stage.to_string_lossy().into()])
    } else {
        ("tar", vec!["-xf".into(), zip.to_string_lossy().into(), "-C".into(), stage.to_string_lossy().into()])
    };
    let out = crate::config::quiet(cmd).args(&args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if !out.status.success() {
        return Err(format!("cannot unpack {name}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let new = if cfg!(target_os = "macos") {
        stage.join("DataTired.app")
    } else {
        stage.join(format!("DataTired-{version}-windows-x64")).join("DataTired.exe")
    };
    if !new.exists() {
        return Err(format!("{name} does not contain {}", new.display()));
    }
    // the running app moves aside (Windows can rename a running .exe, not overwrite it)
    let old = if cfg!(target_os = "macos") { stage.join("old.app") } else { old_exe(app) };
    let _ = std::fs::remove_file(&old);
    std::fs::rename(app, &old).map_err(|e| format!("cannot replace {}: {e}", app.display()))?;
    if let Err(e) = std::fs::rename(&new, app) {
        let _ = std::fs::rename(&old, app);
        return Err(format!("cannot replace {}: {e}", app.display()));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn old_exe(exe: &Path) -> PathBuf {
    exe.with_extension("exe.old")
}

/// Removes the executable a Windows update moved aside (it was still running then).
pub fn cleanup() {
    if cfg!(windows)
        && let Ok(exe) = std::env::current_exe()
    {
        let _ = std::fs::remove_file(old_exe(&exe));
    }
}

/// Starts `app` once this process has exited (call before closing the window).
pub fn relaunch(app: &Path) -> Result<(), String> {
    let pid = std::process::id().to_string();
    let app = app.to_string_lossy().into_owned();
    let mut c = if cfg!(windows) {
        let mut c = crate::config::quiet("powershell");
        let script = format!(
            "Wait-Process -Id {pid} -ErrorAction SilentlyContinue; Start-Process -FilePath '{}'",
            app.replace('\'', "''")
        );
        c.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
        c
    } else {
        let mut c = crate::config::quiet("sh");
        c.args(["-c", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; open \"$2\"", "sh", &pid, &app]);
        c
    };
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_releases() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("0.2.0", "0.1.9"));
        assert!(!newer("0.1.4", "0.1.4"));
        assert!(!newer("0.1.3", "0.1.4"));
        let r = parse_release(br#"{"tag_name": "v0.1.5", "body": "a\r\nb", "html_url": "https://x/v0.1.5"}"#).unwrap();
        assert_eq!((r.version.as_str(), r.notes.as_str(), r.page.as_str()), ("0.1.5", "a\nb", "https://x/v0.1.5"));
        assert!(parse_release(br#"{"message": "Not Found"}"#).is_err());
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    /// Installs the published release over a dummy `DataTired.app` (network; `cargo test -- --ignored`).
    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn installs_latest_release() {
        let dir = std::env::temp_dir().join(format!("DataTired-update-{}", std::process::id()));
        let app = dir.join("DataTired.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        let r = latest().unwrap();
        install(&r.version, &app).unwrap();
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains(&format!("<string>{}</string>", r.version)), "{plist}");
        assert!(!dir.join(".DataTired-update").exists(), "staging removed");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
