//! 启动时后台检查 GitHub 是否有更新的正式版. 只查一次, 失败/离线则静默.

use std::process::Stdio;
use std::time::Duration;

use serde::Deserialize;

const REPO: &str = "IvolliousElectrolux/score-sync";
const RELEASES_URL: &str =
    "https://api.github.com/repos/IvolliousElectrolux/score-sync/releases?per_page=100";
const ATOM_URL: &str = "https://github.com/IvolliousElectrolux/score-sync/releases.atom";
pub(crate) const USER_AGENT: &str = concat!("score-sync/", env!("CARGO_PKG_VERSION"));

#[derive(Clone)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub url: String,
    /// 比当前新的各正式版 (新的在前). 每项为 (版本号, 条目).
    pub changes: Vec<(String, Vec<String>)>,
    /// 本机平台的 MSI / DMG. 没有匹配的资源时只能打开下载页.
    pub asset: Option<UpdateAsset>,
}

#[derive(Clone, Debug)]
pub struct UpdateAsset {
    pub name: String,
    pub url: String,
    pub size: u64,
    pub sha256: Option<String>,
    pub sums_url: Option<String>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

pub enum UpdateCheck {
    UpToDate,
    Available(UpdateInfo),
    Failed(String),
}

/// 阻塞调用, 须在后台线程跑.
pub fn check_latest() -> UpdateCheck {
    let current = env!("CARGO_PKG_VERSION").to_string();
    crate::trace::log(&format!("update: 检查 GitHub, 当前 {current}"));
    let body = match fetch_text(RELEASES_URL) {
        Ok(s) => s,
        Err(e) if api_should_fallback(&e) => {
            crate::trace::log(&format!("update: 接口限流, 改读发布页 ({e})"));
            return check_from_atom(&current);
        }
        Err(e) => {
            crate::trace::log(&format!("update: 跳过 ({e})"));
            return UpdateCheck::Failed(e);
        }
    };
    let rels: Vec<GhRelease> = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            crate::trace::log(&format!("update: 解析失败 ({e})"));
            return UpdateCheck::Failed(e.to_string());
        }
    };

    select_from_releases(
        rels,
        &current,
        installer_suffix(std::env::consts::OS, std::env::consts::ARCH),
    )
}

struct Candidate {
    ver: String,
    url: String,
    bullets: Vec<String>,
    assets: Vec<GhAsset>,
}

fn select_from_releases(rels: Vec<GhRelease>, current: &str, suffix: Option<&str>) -> UpdateCheck {
    let mut newer: Vec<Candidate> = Vec::new();
    for rel in rels {
        if rel.draft || rel.prerelease {
            continue;
        }
        let ver = normalize_tag(&rel.tag_name);
        // 跳过运行时资源包等非 x.y.z 标签, 避免把 `sidecars` 当成新版本.
        if parse_semver(&ver).is_none() {
            continue;
        }
        if !is_newer(&ver, current) {
            continue;
        }
        let bullets = extract_bullets(rel.body.as_deref().unwrap_or(""));
        newer.push(Candidate {
            ver,
            url: rel.html_url,
            bullets,
            assets: rel.assets,
        });
    }
    if newer.is_empty() {
        crate::trace::log("update: 已是最新");
        return UpdateCheck::UpToDate;
    }
    newer.sort_by(|a, b| cmp_semver(&b.ver, &a.ver));
    let best = newer.remove(0);
    let latest = best.ver.clone();
    let url = best.url.clone();
    let asset = suffix.and_then(|suffix| asset_from(&best.assets, suffix));
    crate::trace::log(&format!(
        "update: GitHub 最新 {latest}, 间隔 {} 个版本, 安装包 {}",
        newer.len() + 1,
        asset
            .as_ref()
            .map(|item| item.name.as_str())
            .unwrap_or("无")
    ));
    let mut changes = vec![(best.ver, best.bullets)];
    changes.extend(newer.into_iter().map(|item| (item.ver, item.bullets)));
    UpdateCheck::Available(UpdateInfo {
        current: current.to_string(),
        latest,
        url,
        changes,
        asset,
    })
}

/// `windows` + `x86_64` 这类 `std::env::consts` 值, 对应 Release 上的安装包后缀.
fn installer_suffix(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("windows", "x86_64") => Some("windows-x64.msi"),
        ("macos", "aarch64") => Some("macos-arm64.dmg"),
        ("macos", "x86_64") => Some("macos-x64.dmg"),
        _ => None,
    }
}

fn sums_name_for_suffix(suffix: &str) -> Option<&'static str> {
    match suffix {
        "windows-x64.msi" => Some("SHA256SUMS-windows.txt"),
        "macos-arm64.dmg" => Some("SHA256SUMS-macos-arm64.txt"),
        "macos-x64.dmg" => Some("SHA256SUMS-macos-x64.txt"),
        _ => None,
    }
}

fn asset_from(assets: &[GhAsset], suffix: &str) -> Option<UpdateAsset> {
    let file = assets.iter().find(|item| item.name.ends_with(suffix))?;
    let sums =
        sums_name_for_suffix(suffix).and_then(|name| assets.iter().find(|item| item.name == name));
    Some(UpdateAsset {
        name: file.name.clone(),
        url: file.browser_download_url.clone(),
        size: file.size,
        sha256: file.digest.as_deref().and_then(parse_sha256_digest),
        sums_url: sums.map(|item| item.browser_download_url.clone()),
    })
}

pub(crate) fn parse_sha256_digest(digest: &str) -> Option<String> {
    let hex = digest
        .strip_prefix("sha256:")
        .or_else(|| digest.strip_prefix("SHA256:"))
        .unwrap_or(digest)
        .trim();
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

pub(crate) fn sha256_for_name(sums: &str, file_name: &str) -> Option<String> {
    for line in sums.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        let name = name.trim_start_matches('*');
        if name == file_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn check_from_atom(current: &str) -> UpdateCheck {
    let xml = match fetch_text(ATOM_URL) {
        Ok(s) => s,
        Err(e) => return UpdateCheck::Failed(e),
    };
    let rels = releases_from_atom(&xml);
    if rels.is_empty() {
        return UpdateCheck::Failed("发布页没有可用版本".into());
    }
    select_from_releases(
        rels,
        current,
        installer_suffix(std::env::consts::OS, std::env::consts::ARCH),
    )
}

/// 未登录的 api.github.com 每小时 60 次, 超了是 403, 不是断网.
pub(crate) fn api_should_fallback(err: &str) -> bool {
    err.contains("status 403") || err.contains("status 429") || err.contains("rate limit")
}

fn fetch_text(url: &str) -> Result<String, String> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .build();
    match agent
        .get(url)
        .set("User-Agent", USER_AGENT)
        .set("Accept", "application/vnd.github+json")
        .call()
    {
        Ok(resp) => resp.into_string().map_err(|e| e.to_string()),
        Err(ureq::Error::Status(code, resp)) => {
            let detail = resp.into_string().unwrap_or_default();
            let detail = detail.replace('\n', " ");
            let detail = if detail.chars().count() > 180 {
                let end = detail
                    .char_indices()
                    .nth(180)
                    .map(|(i, _)| i)
                    .unwrap_or(detail.len());
                format!("{}…", &detail[..end])
            } else {
                detail
            };
            Err(format!("status {code}: {detail}"))
        }
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn releases_from_atom(xml: &str) -> Vec<GhRelease> {
    let mut out = Vec::new();
    for entry in xml.split("<entry>").skip(1) {
        let Some(rel) = atom_entry(entry) else {
            continue;
        };
        out.push(rel);
    }
    out
}

fn atom_entry(entry: &str) -> Option<GhRelease> {
    let href = attr_href(entry, "alternate")?;
    let tag = href.rsplit('/').next().unwrap_or("");
    let ver = normalize_tag(tag);
    if parse_semver(&ver).is_none() {
        return None;
    }
    let content = entry
        .split("<content")
        .nth(1)
        .and_then(|rest| rest.split('>').nth(1))
        .and_then(|rest| rest.split("</content>").next())
        .unwrap_or("");
    let bullets = html_list_items(&decode_xml(content));
    let body = if bullets.is_empty() {
        None
    } else {
        let mut text = String::from("### 主要变化\n");
        for item in &bullets {
            text.push_str("- ");
            text.push_str(item);
            text.push('\n');
        }
        Some(text)
    };
    Some(GhRelease {
        tag_name: format!("v{ver}"),
        html_url: href,
        body,
        draft: false,
        prerelease: false,
        assets: synthetic_assets(&ver),
    })
}

fn synthetic_assets(ver: &str) -> Vec<GhAsset> {
    let base = format!("https://github.com/{REPO}/releases/download/v{ver}");
    let file = |name: String| GhAsset {
        browser_download_url: format!("{base}/{name}"),
        name,
        size: 0,
        digest: None,
    };
    vec![
        file(format!("score_sync-{ver}-windows-x64.msi")),
        file(format!("score_sync-{ver}-windows-x64.zip")),
        file("SHA256SUMS-windows.txt".into()),
        file(format!("score_sync-{ver}-macos-arm64.dmg")),
        file("SHA256SUMS-macos-arm64.txt".into()),
        file(format!("score_sync-{ver}-macos-x64.dmg")),
        file("SHA256SUMS-macos-x64.txt".into()),
    ]
}

fn attr_href(entry: &str, rel: &str) -> Option<String> {
    let needle = format!("rel=\"{rel}\"");
    for link in entry.split("<link") {
        if !link.contains(&needle) {
            continue;
        }
        let href = link.split("href=\"").nth(1)?.split('"').next()?;
        return Some(decode_xml(href));
    }
    None
}

fn html_list_items(html: &str) -> Vec<String> {
    let section = html.split("主要变化").nth(1).unwrap_or(html);
    let mut out = Vec::new();
    for chunk in section.split("<li>") {
        let Some((item, _)) = chunk.split_once("</li>") else {
            continue;
        };
        let plain = strip_tags(item);
        let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
        if !plain.is_empty() {
            out.push(plain);
        }
    }
    out
}

fn strip_tags(text: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for ch in text.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn decode_xml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn normalize_tag(s: &str) -> String {
    s.trim().trim_start_matches(['v', 'V']).to_string()
}

fn parse_semver(s: &str) -> Option<(u32, u32, u32)> {
    let s = normalize_tag(s);
    let mut parts = s.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn cmp_semver(a: &str, b: &str) -> std::cmp::Ordering {
    match (parse_semver(a), parse_semver(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        _ => a.cmp(b),
    }
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_semver(latest), parse_semver(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// 从 GitHub Release body 抽出「主要变化」条目, 去掉安装说明.
fn extract_bullets(body: &str) -> Vec<String> {
    let text = body.replace('\r', "");
    let after = if let Some((_, rest)) = split_heading(&text, "主要变化") {
        rest
    } else {
        skip_install_section(&text)
    };
    let section = cut_at_next_heading(after);
    let mut out = Vec::new();
    for line in section.lines() {
        let t = line.trim();
        let item = if let Some(s) = t.strip_prefix("- ") {
            s
        } else if let Some(s) = t.strip_prefix("* ") {
            s
        } else {
            continue;
        };
        let item = item.replace("**", "").replace('`', "");
        let item = item.trim();
        if !item.is_empty() {
            out.push(item.to_string());
        }
    }
    out
}

fn split_heading<'a>(text: &'a str, title: &str) -> Option<(&'a str, &'a str)> {
    for prefix in ["### ", "## "] {
        let needle = format!("{prefix}{title}");
        if let Some(idx) = text.find(&needle) {
            let rest = &text[idx + needle.len()..];
            let rest = rest.strip_prefix('\n').unwrap_or(rest);
            return Some((&text[..idx], rest));
        }
    }
    None
}

fn skip_install_section(text: &str) -> &str {
    let Some((_, rest)) = split_heading(text, "安装") else {
        return text;
    };
    for (i, line) in rest.lines().enumerate() {
        let t = line.trim();
        if i > 0 && (t.starts_with("### ") || t.starts_with("## ")) {
            let pos = rest.find(line).unwrap_or(0);
            return &rest[pos..];
        }
    }
    ""
}

fn cut_at_next_heading(text: &str) -> &str {
    let mut seen_content = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("### ") || t.starts_with("## ") {
            if seen_content {
                if let Some(pos) = text.find(line) {
                    return &text[..pos];
                }
            }
        } else if !t.is_empty() {
            seen_content = true;
        }
    }
    text
}

pub fn open_in_browser(url: &str) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_1_3_2: &str = r#"## Score Sync 1.3.2

### 安装
解压后把这些文件放在同一目录:
- `score_sync.exe`
- `ffmpeg.exe` (视频导出)
- `pdfium.dll` (PDF 打开)
- `底色.png` (随包装好的底色图, 工程面板可直接选用)

### 主要变化
- **加底色**: 谱面按工程比例完整装进画布; 装得下则宽=谱面宽、上下补边, 上下会裁则改按高度、左右补边
- **视频**: 导出分辨率取素材中最大的一张; 总谱不再因按宽对齐而被上下截断
"#;

    #[test]
    fn extract_skips_install_keeps_changes() {
        let bullets = extract_bullets(SAMPLE_1_3_2);
        assert_eq!(bullets.len(), 2);
        assert!(bullets[0].starts_with("加底色"));
        assert!(bullets[1].starts_with("视频"));
        assert!(!bullets.iter().any(|b| b.contains("score_sync.exe")));
    }

    #[test]
    fn extract_empty_body() {
        assert!(extract_bullets("").is_empty());
        assert!(extract_bullets("### 安装\n- foo\n").is_empty());
    }

    #[test]
    fn newer_compares_semver() {
        assert!(is_newer("1.3.2", "1.3.1"));
        assert!(is_newer("v1.4.0", "1.3.9"));
        assert!(!is_newer("1.3.1", "1.3.1"));
        assert!(!is_newer("1.2.9", "1.3.0"));
    }

    #[test]
    fn sidecar_tags_are_not_app_updates() {
        assert!(!is_newer("sidecars", "1.3.6"));
        assert!(!is_newer("v0.0.0-sidecars", "1.3.6"));
        assert!(parse_semver("sidecars").is_none());
        assert!(parse_semver("1.3.6").is_some());
    }

    fn sample_assets() -> Vec<GhAsset> {
        vec![
            GhAsset {
                name: "score_sync-1.2.0-windows-x64.zip".into(),
                browser_download_url: "https://example/zip".into(),
                size: 1,
                digest: None,
            },
            GhAsset {
                name: "score_sync-1.2.0-windows-x64.msi".into(),
                browser_download_url: "https://example/msi".into(),
                size: 9,
                digest: Some(
                    "sha256:ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789"
                        .into(),
                ),
            },
            GhAsset {
                name: "SHA256SUMS-windows.txt".into(),
                browser_download_url: "https://example/sums-win".into(),
                size: 2,
                digest: None,
            },
            GhAsset {
                name: "score_sync-1.2.0-macos-arm64.dmg".into(),
                browser_download_url: "https://example/dmg".into(),
                size: 8,
                digest: None,
            },
            GhAsset {
                name: "SHA256SUMS-macos-arm64.txt".into(),
                browser_download_url: "https://example/sums-mac".into(),
                size: 2,
                digest: None,
            },
        ]
    }

    #[test]
    #[test]
    fn rate_limit_uses_the_atom_feed_not_an_offline_error() {
        assert!(api_should_fallback(
            "status 403: API rate limit exceeded for 1.2.3.4"
        ));
        assert!(api_should_fallback("status 429: too many"));
        assert!(!api_should_fallback("status 404: missing"));
        let xml = r#"
            <entry>
              <link rel="alternate" href="https://github.com/IvolliousElectrolux/score-sync/releases/tag/v1.10.3"/>
              <content type="html">&lt;h3&gt;主要变化&lt;/h3&gt;&lt;ul&gt;&lt;li&gt;macOS: 再打开&lt;/li&gt;&lt;/ul&gt;</content>
            </entry>
            <entry>
              <link rel="alternate" href="https://github.com/IvolliousElectrolux/score-sync/releases/tag/sidecars"/>
            </entry>
        "#;
        let rels = releases_from_atom(xml);
        assert_eq!(rels.len(), 1);
        let UpdateCheck::Available(info) =
            select_from_releases(rels, "1.10.2", Some("windows-x64.msi"))
        else {
            panic!("atom fallback should see 1.10.3");
        };
        assert_eq!(info.latest, "1.10.3");
        assert_eq!(info.changes[0].1, vec!["macOS: 再打开".to_string()]);
        let asset = info.asset.unwrap();
        assert_eq!(asset.name, "score_sync-1.10.3-windows-x64.msi");
        assert_eq!(
            asset.url,
            "https://github.com/IvolliousElectrolux/score-sync/releases/download/v1.10.3/score_sync-1.10.3-windows-x64.msi"
        );
        assert_eq!(
            asset.sums_url.as_deref(),
            Some(
                "https://github.com/IvolliousElectrolux/score-sync/releases/download/v1.10.3/SHA256SUMS-windows.txt"
            )
        );
    }

    #[test]
    fn installer_suffix_matches_release_names() {
        assert_eq!(
            installer_suffix("windows", "x86_64"),
            Some("windows-x64.msi")
        );
        assert_eq!(
            installer_suffix("macos", "aarch64"),
            Some("macos-arm64.dmg")
        );
        assert_eq!(installer_suffix("macos", "x86_64"), Some("macos-x64.dmg"));
        assert_eq!(installer_suffix("linux", "x86_64"), None);
        assert_eq!(installer_suffix("windows", "aarch64"), None);
    }

    #[test]
    fn asset_pick_uses_digest_or_sums_file() {
        let assets = sample_assets();
        let msi = asset_from(&assets, "windows-x64.msi").unwrap();
        assert_eq!(msi.name, "score_sync-1.2.0-windows-x64.msi");
        assert_eq!(msi.url, "https://example/msi");
        assert_eq!(
            msi.sha256.as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert_eq!(msi.sums_url.as_deref(), Some("https://example/sums-win"));

        let dmg = asset_from(&assets, "macos-arm64.dmg").unwrap();
        assert!(dmg.sha256.is_none());
        assert_eq!(dmg.sums_url.as_deref(), Some("https://example/sums-mac"));
        assert!(asset_from(&assets, "macos-x64.dmg").is_none());
    }

    #[test]
    fn digest_and_sums_parse() {
        assert!(parse_sha256_digest("sha256:abcd").is_none());
        assert_eq!(
            parse_sha256_digest(
                "SHA256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            )
            .as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        let sums = "\
# comment
abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789  other.txt
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *score_sync-1.2.0-windows-x64.msi
";
        assert_eq!(
            sha256_for_name(sums, "score_sync-1.2.0-windows-x64.msi").as_deref(),
            Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
        );
        assert!(sha256_for_name(sums, "missing.msi").is_none());
    }

    #[test]
    fn latest_release_keeps_its_installer() {
        let rels = vec![
            GhRelease {
                tag_name: "v1.1.0".into(),
                html_url: "https://example/1.1.0".into(),
                body: Some("### 主要变化\n- 旧\n".into()),
                draft: false,
                prerelease: false,
                assets: Vec::new(),
            },
            GhRelease {
                tag_name: "v1.2.0".into(),
                html_url: "https://example/1.2.0".into(),
                body: Some("### 主要变化\n- 新安装包\n".into()),
                draft: false,
                prerelease: false,
                assets: sample_assets(),
            },
            GhRelease {
                tag_name: "sidecars".into(),
                html_url: "https://example/sidecars".into(),
                body: None,
                draft: false,
                prerelease: false,
                assets: Vec::new(),
            },
        ];
        let UpdateCheck::Available(info) =
            select_from_releases(rels, "1.0.0", Some("windows-x64.msi"))
        else {
            panic!("expected an update");
        };
        assert_eq!(info.latest, "1.2.0");
        assert_eq!(info.changes.len(), 2);
        assert_eq!(info.asset.unwrap().name, "score_sync-1.2.0-windows-x64.msi");
    }
}
