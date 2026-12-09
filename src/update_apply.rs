//! 下载安装包, 校验 SHA256, 然后替换当前安装并重新打开.
//! 只有 MSI 装上的 Windows 程序, 以及已经拷出磁盘映像的 macOS .app, 才走这条路.

use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::update::{sha256_for_name, UpdateAsset, USER_AGENT};

#[derive(Debug)]
pub enum UpdateFailure {
    Cancelled,
    NoChecksum,
    BadChecksum,
    SumsMissing,
    Network(String),
    Io(String),
    Apply(String),
}

pub enum ApplyOutcome {
    /// 替换程序已经交给系统, 调用方应马上退出.
    Restarting,
    /// 装不上 (多半是目录不可写). 安装镜像已经打开, 请用户自己拖过去.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    OpenedDiskImage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub enum MacAppLocation {
    Installed,
    DiskImage,
    Translocated,
    NotBundle,
}

pub fn supports_auto_update() -> bool {
    #[cfg(windows)]
    {
        windows_is_msi_install()
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        classify_macos_exe(&exe) == MacAppLocation::Installed
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
pub fn classify_macos_exe(exe: &Path) -> MacAppLocation {
    let Some(macos_dir) = exe.parent() else {
        return MacAppLocation::NotBundle;
    };
    if macos_dir.file_name().and_then(|name| name.to_str()) != Some("MacOS") {
        return MacAppLocation::NotBundle;
    }
    let Some(contents) = macos_dir.parent() else {
        return MacAppLocation::NotBundle;
    };
    if contents.file_name().and_then(|name| name.to_str()) != Some("Contents") {
        return MacAppLocation::NotBundle;
    }
    let Some(app) = contents.parent() else {
        return MacAppLocation::NotBundle;
    };
    if app.extension().and_then(|name| name.to_str()) != Some("app") {
        return MacAppLocation::NotBundle;
    }
    if path_contains_component(app, "AppTranslocation") {
        return MacAppLocation::Translocated;
    }
    if is_under_volumes(app) {
        return MacAppLocation::DiskImage;
    }
    MacAppLocation::Installed
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn path_contains_component(path: &Path, name: &str) -> bool {
    path.components().any(|component| match component {
        Component::Normal(part) => part == name,
        _ => false,
    })
}

#[cfg_attr(not(any(test, target_os = "macos")), allow(dead_code))]
fn is_under_volumes(path: &Path) -> bool {
    let mut parts = path.components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::RootDir), Some(Component::Normal(name))) if name == "Volumes"
    )
}

pub fn same_install_dir(exe_dir: &Path, install_dir: &str) -> bool {
    normalize_dir(&exe_dir.to_string_lossy()) == normalize_dir(install_dir)
}

fn normalize_dir(path: &str) -> String {
    let mut text = path.trim().replace('/', "\\");
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        text = rest.to_string();
    }
    while text.ends_with('\\') {
        text.pop();
    }
    text.to_ascii_lowercase()
}

pub fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file:")?;
    let rest = rest.trim_start_matches("//");
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let decoded = percent_decode(rest);
    #[cfg(windows)]
    {
        let decoded = decoded.trim_start_matches('/').replace('/', "\\");
        if decoded.is_empty() {
            return None;
        }
        Some(PathBuf::from(decoded))
    }
    #[cfg(not(windows))]
    {
        if !decoded.starts_with('/') {
            return None;
        }
        Some(PathBuf::from(decoded))
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(
                std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or(""),
                16,
            ) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn download_verified(
    asset: &UpdateAsset,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, UpdateFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(UpdateFailure::Cancelled);
    }
    let expected = expected_sha256(asset, cancel)?;
    let dir = update_download_dir();
    fs::create_dir_all(&dir).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    let final_path = dir.join(&asset.name);
    if final_path.is_file() {
        if let Ok(got) = hash_file(&final_path) {
            if got == expected {
                let len = fs::metadata(&final_path)
                    .map(|meta| meta.len())
                    .unwrap_or(0);
                progress(len, Some(len));
                return Ok(final_path);
            }
        }
        fs::remove_file(&final_path).ok();
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(UpdateFailure::Cancelled);
    }

    let partial = dir.join(format!("{}.partial", asset.name));
    if let Err(err) = download_to(asset, &partial, cancel, &mut progress) {
        fs::remove_file(&partial).ok();
        return Err(err);
    }
    if cancel.load(Ordering::Relaxed) {
        fs::remove_file(&partial).ok();
        return Err(UpdateFailure::Cancelled);
    }
    let got = hash_file(&partial)?;
    if got != expected {
        fs::remove_file(&partial).ok();
        return Err(UpdateFailure::BadChecksum);
    }
    if final_path.exists() {
        fs::remove_file(&final_path).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    }
    fs::rename(&partial, &final_path).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    Ok(final_path)
}

fn expected_sha256(asset: &UpdateAsset, cancel: &AtomicBool) -> Result<String, UpdateFailure> {
    if let Some(hash) = asset.sha256.as_ref() {
        return Ok(hash.to_ascii_lowercase());
    }
    let Some(url) = asset.sums_url.as_ref() else {
        return Err(UpdateFailure::NoChecksum);
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(UpdateFailure::Cancelled);
    }
    let text = fetch_text(url)?;
    sha256_for_name(&text, &asset.name).ok_or(UpdateFailure::SumsMissing)
}

fn download_to(
    asset: &UpdateAsset,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(u64, Option<u64>),
) -> Result<(), UpdateFailure> {
    let response = http_agent()
        .get(&asset.url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(net_err)?;
    let total = response
        .header("content-length")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|len| *len > 0)
        .or_else(|| (asset.size > 0).then_some(asset.size));
    let mut reader = response.into_reader();
    let mut file = fs::File::create(dest).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    let mut buf = [0u8; 65536];
    let mut received = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(UpdateFailure::Cancelled);
        }
        let count = reader
            .read(&mut buf)
            .map_err(|err| UpdateFailure::Io(err.to_string()))?;
        if count == 0 {
            break;
        }
        file.write_all(&buf[..count])
            .map_err(|err| UpdateFailure::Io(err.to_string()))?;
        received += count as u64;
        progress(received, total);
    }
    file.flush()
        .map_err(|err| UpdateFailure::Io(err.to_string()))?;
    if received == 0 {
        return Err(UpdateFailure::Io("下载是空的".into()));
    }
    Ok(())
}

fn fetch_text(url: &str) -> Result<String, UpdateFailure> {
    http_agent()
        .get(url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "text/plain")
        .call()
        .map_err(net_err)?
        .into_string()
        .map_err(|err| UpdateFailure::Io(err.to_string()))
}

fn http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(60))
        .build()
}

fn net_err(err: ureq::Error) -> UpdateFailure {
    match err {
        ureq::Error::Status(code, _) => UpdateFailure::Network(format!("HTTP {code}")),
        other => UpdateFailure::Network(other.to_string()),
    }
}

fn hash_file(path: &Path) -> Result<String, UpdateFailure> {
    let mut file = fs::File::open(path).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let count = file
            .read(&mut buf)
            .map_err(|err| UpdateFailure::Io(err.to_string()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    Ok(to_hex(&hasher.finalize()))
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

fn update_download_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("score_sync")
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME")
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Caches")
                    .join("score_sync")
            })
            .unwrap_or_else(std::env::temp_dir)
    } else if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME") {
        PathBuf::from(xdg).join("score_sync")
    } else {
        std::env::var_os("HOME")
            .map(|home| PathBuf::from(home).join(".cache").join("score_sync"))
            .unwrap_or_else(std::env::temp_dir)
    };
    base.join("update")
}

pub fn apply_downloaded(path: &Path, cancel: &AtomicBool) -> Result<ApplyOutcome, UpdateFailure> {
    if cancel.load(Ordering::Relaxed) {
        return Err(UpdateFailure::Cancelled);
    }
    #[cfg(windows)]
    {
        apply_msi(path)
    }
    #[cfg(target_os = "macos")]
    {
        apply_dmg(path)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = path;
        Err(UpdateFailure::Apply("这个系统不能在程序内安装更新".into()))
    }
}

#[cfg(windows)]
fn windows_is_msi_install() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = exe.canonicalize().unwrap_or(exe);
    let Some(dir) = exe.parent() else {
        return false;
    };
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey(r"Software\ScoreSync") else {
        return false;
    };
    let Ok(kind) = key.get_value::<String, _>("InstallType") else {
        return false;
    };
    let Ok(install_dir) = key.get_value::<String, _>("InstallDir") else {
        return false;
    };
    kind == "msi" && same_install_dir(dir, &install_dir)
}

#[cfg(windows)]
fn apply_msi(msi: &Path) -> Result<ApplyOutcome, UpdateFailure> {
    let msi = msi.canonicalize().unwrap_or_else(|_| msi.to_path_buf());
    let mut cmd = Command::new("powershell.exe");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-WindowStyle",
        "Hidden",
        "-Command",
        "Wait-Process -Id $env:SCORE_SYNC_UPDATE_PID -ErrorAction SilentlyContinue; Start-Process -FilePath msiexec.exe -ArgumentList @('/i',$env:SCORE_SYNC_UPDATE_MSI,'AUTOLAUNCH=1','/passive','/norestart')",
    ]);
    cmd.env("SCORE_SYNC_UPDATE_PID", std::process::id().to_string());
    cmd.env("SCORE_SYNC_UPDATE_MSI", &msi);
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::null());
    cmd.stderr(Stdio::null());
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()
        .map_err(|err| UpdateFailure::Apply(err.to_string()))?;
    Ok(ApplyOutcome::Restarting)
}

#[cfg(target_os = "macos")]
fn apply_dmg(dmg: &Path) -> Result<ApplyOutcome, UpdateFailure> {
    let exe = std::env::current_exe().map_err(|err| UpdateFailure::Apply(err.to_string()))?;
    let app = bundle_app_dir(&exe).ok_or_else(|| UpdateFailure::Apply("当前不是 .app".into()))?;
    let parent = app
        .parent()
        .ok_or_else(|| UpdateFailure::Apply("找不到应用程序所在目录".into()))?;
    let mount = std::env::temp_dir().join(format!("score_sync-dmg-{}", std::process::id()));
    let _ = fs::remove_dir_all(&mount);
    fs::create_dir_all(&mount).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    let attached = Command::new("hdiutil")
        .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(&mount)
        .arg(dmg)
        .output();
    match attached {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            let _ = fs::remove_dir_all(&mount);
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(UpdateFailure::Apply(if detail.is_empty() {
                "无法挂载安装镜像".into()
            } else {
                detail
            }));
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&mount);
            return Err(UpdateFailure::Apply(err.to_string()));
        }
    }
    let src = mount.join("Score Sync.app");
    if !src.is_dir() {
        detach_mount(&mount);
        return Err(UpdateFailure::Apply("安装镜像里没有 Score Sync.app".into()));
    }
    let dest = parent.join("Score Sync.app.new");
    if dest.exists() {
        fs::remove_dir_all(&dest).ok();
    }
    let copied = Command::new("ditto")
        .arg(&src)
        .arg(&dest)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    detach_mount(&mount);
    if !copied {
        fs::remove_dir_all(&dest).ok();
        open_path(dmg)?;
        return Ok(ApplyOutcome::OpenedDiskImage);
    }
    spawn_swap(std::process::id(), &app, &dest)?;
    Ok(ApplyOutcome::Restarting)
}

#[cfg(target_os = "macos")]
fn bundle_app_dir(exe: &Path) -> Option<PathBuf> {
    if classify_macos_exe(exe) == MacAppLocation::NotBundle {
        return None;
    }
    exe.parent()?
        .parent()?
        .parent()
        .map(|path| path.to_path_buf())
}

#[cfg(target_os = "macos")]
fn detach_mount(mount: &Path) {
    let _ = Command::new("hdiutil")
        .args(["detach", "-force"])
        .arg(mount)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_dir_all(mount);
}

#[cfg(target_os = "macos")]
fn open_path(path: &Path) -> Result<(), UpdateFailure> {
    Command::new("open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| UpdateFailure::Apply(err.to_string()))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn spawn_swap(pid: u32, old: &Path, new: &Path) -> Result<(), UpdateFailure> {
    let script = update_download_dir().join("swap.sh");
    if let Some(parent) = script.parent() {
        fs::create_dir_all(parent).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    }
    fs::write(&script, SWAP_SH).map_err(|err| UpdateFailure::Io(err.to_string()))?;
    Command::new("/bin/sh")
        .arg(&script)
        .arg(pid.to_string())
        .arg(old)
        .arg(new)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| UpdateFailure::Apply(err.to_string()))?;
    Ok(())
}

#[cfg(target_os = "macos")]
const SWAP_SH: &str = r#"#!/bin/sh
pid="$1"
old="$2"
new="$3"
while kill -0 "$pid" 2>/dev/null; do
  sleep 0.2
done
sleep 0.3
bak="${old}.bak"
rm -rf "$bak"
if ! mv "$old" "$bak"; then
  exit 1
fi
if ! mv "$new" "$old"; then
  mv "$bak" "$old"
  exit 1
fi
rm -rf "$bak"
open "$old"
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_of_abc() {
        use sha2::Digest;
        assert_eq!(
            to_hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn install_dirs_ignore_slash_and_case() {
        let exe = Path::new(r"C:\Users\a\AppData\Local\Programs\Score Sync");
        assert!(same_install_dir(
            exe,
            r"C:\Users\a\AppData\Local\Programs\Score Sync\"
        ));
        assert!(same_install_dir(
            exe,
            r"c:/users/a/appdata/local/programs/score sync"
        ));
        assert!(!same_install_dir(exe, r"D:\Score Sync"));
    }

    #[test]
    fn macos_bundle_location_from_exe_path() {
        assert_eq!(
            classify_macos_exe(Path::new(
                "/Applications/Score Sync.app/Contents/MacOS/score_sync"
            )),
            MacAppLocation::Installed
        );
        assert_eq!(
            classify_macos_exe(Path::new(
                "/Volumes/Score Sync/Score Sync.app/Contents/MacOS/score_sync"
            )),
            MacAppLocation::DiskImage
        );
        assert_eq!(
            classify_macos_exe(Path::new(
                "/private/var/folders/ab/AppTranslocation/xyz/d/Score Sync.app/Contents/MacOS/score_sync"
            )),
            MacAppLocation::Translocated
        );
        assert_eq!(
            classify_macos_exe(Path::new("/usr/local/bin/score_sync")),
            MacAppLocation::NotBundle
        );
    }

    #[test]
    fn file_urls_become_paths() {
        assert!(file_url_to_path("https://example.com/a.staffcrop").is_none());
        let path = file_url_to_path("file:///Users/me/a%20b.staffcrop").unwrap();
        let text = path.to_string_lossy().replace('\\', "/");
        assert!(text.ends_with("Users/me/a b.staffcrop"), "{text}");
    }
}
