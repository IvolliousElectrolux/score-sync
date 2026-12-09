//! 会话页图磁盘备份与内存滑动窗口 (默认 ±4).
//!
//! 磁盘 PNG 保持导入原分辨率; 内存窗口只留按画布最长边缩小的显示代理.
//! 识别 / 导出在需要时再临时解码原图.
//!
//! - 本会话打开的所有页 PNG 落在 `score_sync_session_<uuid>/`
//! - 内存最多保留当前页前后各 [`window_radius_for_bytes`] 页
//! - 退出时清理会话目录; 工程旁 `.staffcrop.cache` 不由此清理

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use image::RgbImage;
use uuid::Uuid;

/// 当前页前后各保留的页数 → 至多 2*R+1 张在内存 (小图).
pub const WINDOW_RADIUS: usize = 4;

/// 单页 RGB 超过此值则窗口收到 ±2 (约 2800×2800).
const HEAVY_PAGE_BYTES: u64 = 24 * 1024 * 1024;
/// 单页 RGB 超过此值则窗口收到 ±1 (约 4000×4000). 9 张高清页会把
/// 工作集顶到近 GB, 任意 UI 重绘都卡半拍.
const HUGE_PAGE_BYTES: u64 = 48 * 1024 * 1024;

/// 按单页解码体积收缩内存窗口; 高清谱不要再硬留 ±4.
pub fn window_radius_for_bytes(page_bytes: u64) -> usize {
    if page_bytes >= HUGE_PAGE_BYTES {
        1
    } else if page_bytes >= HEAVY_PAGE_BYTES {
        2
    } else {
        WINDOW_RADIUS
    }
}

static SESSION_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static EXTRA_TMP_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// 启动时清掉异常退出残留的旧会话目录, 并创建本次会话目录.
pub fn init_session() -> PathBuf {
    // 测试会并行进来. 清理必须和建目录放在同一把锁里, 否则后进来的
    // 会把先建好的会话目录当成过期目录删掉, 写页图就报找不到路径.
    let Ok(mut guard) = SESSION_DIR.lock() else {
        return fallback_session_dir();
    };
    if let Some(dir) = guard.as_ref() {
        return dir.clone();
    }
    cleanup_stale_sessions();
    let dir = fallback_session_dir();
    *guard = Some(dir.clone());
    dir
}

fn fallback_session_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "score_sync_session_{}",
        &Uuid::new_v4().simple().to_string()[..12]
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn session_dir() -> PathBuf {
    if let Ok(g) = SESSION_DIR.lock() {
        if let Some(d) = g.as_ref() {
            return d.clone();
        }
    }
    init_session()
}

/// 登记额外临时目录 (如 pdfium 逐页输出目录), 退出时一并删除.
#[allow(dead_code)]
pub fn register_extra_tmp(dir: PathBuf) {
    if let Ok(mut dirs) = EXTRA_TMP_DIRS.lock() {
        dirs.push(dir);
    }
}

fn cleanup_stale_sessions() {
    let tmp = std::env::temp_dir();
    let Ok(rd) = std::fs::read_dir(&tmp) else {
        return;
    };
    for ent in rd.flatten() {
        let name = ent.file_name();
        let s = name.to_string_lossy();
        if s.starts_with("score_sync_session_") || s.starts_with("crop_sheet_pdf_") {
            let _ = std::fs::remove_dir_all(ent.path());
        }
    }
}

/// 退出时清理本次会话与登记的额外 tmp (不清工程旁 `.staffcrop.cache`).
pub fn cleanup_session() {
    if let Ok(mut g) = SESSION_DIR.lock() {
        if let Some(d) = g.take() {
            let _ = std::fs::remove_dir_all(d);
        }
    }
    if let Ok(mut dirs) = EXTRA_TMP_DIRS.lock() {
        for d in dirs.drain(..) {
            let _ = std::fs::remove_dir_all(d);
        }
    }
    // 兼容旧 pdf 清理入口
    crate::pdf::cleanup_pdf_tmps();
}

/// 把已有文件拷进会话目录, 返回会话内路径.
pub fn ingest_file(src: &Path, preferred_name: &str) -> Result<PathBuf, String> {
    let dir = session_dir();
    let safe = preferred_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let stem = Path::new(&safe)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("page");
    let ext = Path::new(&safe)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("png");
    let mut dest = dir.join(format!("{stem}.{ext}"));
    let mut n = 0u32;
    while dest.exists() {
        n += 1;
        dest = dir.join(format!("{stem}_{n}.{ext}"));
    }
    std::fs::copy(src, &dest).map_err(|e| format!("拷贝页图到会话目录失败: {e}"))?;
    Ok(dest)
}

/// 将内存图写成会话 PNG, 返回路径.
pub fn write_rgb_png(image: &RgbImage, preferred_name: &str) -> Result<PathBuf, String> {
    let dir = session_dir();
    let _ = std::fs::create_dir_all(&dir);
    let safe: String = preferred_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = Path::new(&safe)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("page");
    let mut dest = dir.join(format!("{stem}.png"));
    let mut n = 0u32;
    while dest.exists() {
        n += 1;
        dest = dir.join(format!("{stem}_{n}.png"));
    }
    image
        .save(&dest)
        .map_err(|e| format!("写入会话页图失败: {e}"))?;
    Ok(dest)
}

/// 视频池等批量落盘: 快速 PNG (低压缩), 比默认 `save` 明显快, 体积略大.
pub fn save_rgb_png_fast(rgb: &RgbImage, path: &Path) -> Result<(), String> {
    use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
    use image::{ExtendedColorType, ImageEncoder};
    use std::fs::File;
    use std::io::BufWriter;
    let file =
        File::create(path).map_err(|e| format!("创建 PNG 失败 ({}): {e}", path.display()))?;
    let writer = BufWriter::new(file);
    let encoder = PngEncoder::new_with_quality(writer, CompressionType::Fast, PngFilter::Adaptive);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("写入 PNG 失败 ({}): {e}", path.display()))
}

/// 视频预览旁路: `{gid}.png` → `{gid}.prev.jpg`, 避免预览窗解码整张终稿.
pub fn pool_preview_jpeg(cache_png: &Path) -> PathBuf {
    let stem = cache_png
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pool");
    cache_png.with_file_name(format!("{stem}.prev.jpg"))
}

/// 把终稿缩到 `max_side` 后写成 JPEG (预览专用, 不参与导出).
pub fn save_rgb_preview_jpeg(rgb: &RgbImage, path: &Path, max_side: u32) -> Result<(), String> {
    use image::codecs::jpeg::JpegEncoder;
    use image::{ExtendedColorType, ImageEncoder};
    use std::fs::File;
    use std::io::BufWriter;
    let (w, h) = rgb.dimensions();
    let m = w.max(h).max(1);
    let small = if m > max_side {
        let tw = ((w as u64).saturating_mul(max_side as u64) / m as u64).max(1) as u32;
        let th = ((h as u64).saturating_mul(max_side as u64) / m as u64).max(1) as u32;
        image::imageops::thumbnail(rgb, tw, th)
    } else {
        rgb.clone()
    };
    let file =
        File::create(path).map_err(|e| format!("创建预览 JPEG 失败 ({}): {e}", path.display()))?;
    let encoder = JpegEncoder::new_with_quality(BufWriter::new(file), 80);
    encoder
        .write_image(
            small.as_raw(),
            small.width(),
            small.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| format!("写入预览 JPEG 失败 ({}): {e}", path.display()))
}

/// 按文件头识别格式再解码. `image::open` 会先信扩展名, `.png` 里的 JPEG 会失败.
pub fn open_image(path: &Path) -> Result<image::DynamicImage, String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("读取图片失败 ({}): {e}", path.display()))?;
    let sniffed = image::ImageReader::new(std::io::BufReader::new(file))
        .with_guessed_format()
        .map_err(|e| e.to_string())
        .and_then(|reader| reader.decode().map_err(|e| e.to_string()));
    match sniffed {
        Ok(img) => Ok(img),
        Err(sniff_err) => image::open(path).map_err(|e| {
            format!(
                "读取图片失败 ({}): {e} (内容识别: {sniff_err})",
                path.display()
            )
        }),
    }
}

/// 从磁盘解码 RGB.
pub fn load_rgb(path: &Path) -> Result<RgbImage, String> {
    open_image(path).map(|i| i.to_rgb8())
}

/// 按文件头读宽高, 不看扩展名. `image::image_dimensions` 只信扩展名,
/// `.png` 里的 JPEG 会失败或读错.
pub fn image_file_dimensions(path: &Path) -> Result<(u32, u32), String> {
    let file =
        std::fs::File::open(path).map_err(|e| format!("读取图片失败 ({}): {e}", path.display()))?;
    image::ImageReader::new(std::io::BufReader::new(file))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_dimensions()
        .map_err(|e| format!("读取图片尺寸失败 ({}): {e}", path.display()))
}

/// 交互预览默认最长边 (画布尚未量到时). GUI 会按视口改成屏幕尺寸.
pub const DEFAULT_DISPLAY_MAX_SIDE: u32 = 1920;

/// 解码全图后立刻缩到显示尺寸并丢掉原图像素. 返回 `(原宽, 原高, 显示图)`.
pub fn load_rgb_display(path: &Path, max_side: u32) -> Result<(u32, u32, RgbImage), String> {
    let full = load_rgb(path)?;
    let (w, h) = full.dimensions();
    Ok((w, h, shrink_rgb_max_owned(full, max_side)))
}

/// 同 [`shrink_rgb_max`], 已够小则原样返回, 不 clone.
pub fn shrink_rgb_max_owned(rgb: RgbImage, max_side: u32) -> RgbImage {
    let m = rgb.width().max(rgb.height()).max(1);
    if max_side == 0 || m <= max_side {
        rgb
    } else {
        shrink_rgb_max(&rgb, max_side)
    }
}

/// 把原图纵坐标条带 `[y0, y0+height)` 映到缩小后的显示图.
pub fn map_band_to_proxy(y0: u32, height: u32, orig_h: u32, proxy_h: u32) -> (u32, u32) {
    if orig_h == 0 || proxy_h == 0 {
        return (0, 1);
    }
    if proxy_h == orig_h {
        let y0 = y0.min(proxy_h.saturating_sub(1));
        let h = height.min(proxy_h.saturating_sub(y0)).max(1);
        return (y0, h);
    }
    let py0 = ((y0 as u64).saturating_mul(proxy_h as u64) / orig_h as u64) as u32;
    let py1 = ((y0 as u64 + height as u64).saturating_mul(proxy_h as u64) / orig_h as u64) as u32;
    let py0 = py0.min(proxy_h.saturating_sub(1));
    let py1 = py1.max(py0.saturating_add(1)).min(proxy_h);
    (py0, py1 - py0)
}

/// 整矩形裁切, 按行 `copy_from_slice`.
pub fn crop_rect_fast(src: &RgbImage, x: u32, y: u32, w: u32, h: u32) -> RgbImage {
    let sw = src.width();
    let sh = src.height();
    if sw == 0 || sh == 0 {
        return RgbImage::new(1, 1);
    }
    let x = x.min(sw.saturating_sub(1));
    let y = y.min(sh.saturating_sub(1));
    let w = w.min(sw.saturating_sub(x)).max(1);
    let h = h.min(sh.saturating_sub(y)).max(1);
    let mut out = RgbImage::new(w, h);
    let src_buf: &[u8] = src;
    let dst_buf: &mut [u8] = &mut out;
    let row_bytes = w as usize * 3;
    for row in 0..h {
        let s = ((y + row) as usize * sw as usize + x as usize) * 3;
        let d = row as usize * row_bytes;
        dst_buf[d..d + row_bytes].copy_from_slice(&src_buf[s..s + row_bytes]);
    }
    out
}

/// 把 `src` 缩到 `tw×th`. 已是目标尺寸则 clone.
pub fn scale_rgb(src: &RgbImage, tw: u32, th: u32) -> RgbImage {
    let tw = tw.max(1);
    let th = th.max(1);
    if src.width() == tw && src.height() == th {
        return src.clone();
    }
    image::imageops::thumbnail(src, tw, th)
}

/// 「组织页面」缩略图最长边 (像素). 与 GUI `ORG_THUMB_MAX_SIDE` 相同.
pub const ORG_THUMB_SIDE: u32 = 192;

/// 会话页图旁的组织缩略图: `foo.png` → `foo.org.jpg`.
pub fn org_thumb_path(disk_png: &Path) -> PathBuf {
    let stem = disk_png
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("page");
    disk_png.with_file_name(format!("{stem}.org.jpg"))
}

/// 按最长边缩小 (已小于等于目标则 clone). 大图用 `thumbnail` 整数抽样, 比
/// Triangle 整页卷积快一个数量级, 192px 预览足够.
pub fn shrink_rgb_max(rgb: &RgbImage, max_side: u32) -> RgbImage {
    let w = rgb.width().max(1);
    let h = rgb.height().max(1);
    let m = w.max(h);
    if m <= max_side {
        return rgb.clone();
    }
    let tw = ((w as u64).saturating_mul(max_side as u64) / m as u64).max(1) as u32;
    let th = ((h as u64).saturating_mul(max_side as u64) / m as u64).max(1) as u32;
    image::imageops::thumbnail(rgb, tw, th)
}

/// 把已缩好的组织缩略图写成 JPEG sidecar.
pub fn save_org_thumb(thumb: &RgbImage, disk_png: &Path) -> Result<(), String> {
    let path = org_thumb_path(disk_png);
    thumb
        .save_with_format(&path, image::ImageFormat::Jpeg)
        .map_err(|e| format!("写组织缩略图失败: {e}"))
}

/// 从全分辨率页图写出组织缩略图 sidecar (导入/写 PNG 时顺手做, 打开弹窗就不用再解全图).
pub fn write_org_thumb(rgb: &RgbImage, disk_png: &Path) -> Result<(), String> {
    let thumb = shrink_rgb_max(rgb, ORG_THUMB_SIDE);
    save_org_thumb(&thumb, disk_png)
}

/// 复制一份会话内页图文件 (用于「复制本页」).
/// 同一卷上先做硬链接, 不把整页 PNG 再读进界面线程. 链接失败再退回拷贝.
pub fn duplicate_disk_png(src: &Path) -> Result<PathBuf, String> {
    let name = src
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("page.png");
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("page");
    let dest = link_or_copy_into_session(src, &format!("{stem}_copy.png"))?;
    let src_thumb = org_thumb_path(src);
    if src_thumb.is_file() {
        let dest_thumb = org_thumb_path(&dest);
        if std::fs::hard_link(&src_thumb, &dest_thumb).is_err() {
            let _ = std::fs::copy(&src_thumb, &dest_thumb);
        }
    }
    Ok(dest)
}

fn link_or_copy_into_session(src: &Path, preferred_name: &str) -> Result<PathBuf, String> {
    let dir = session_dir();
    let safe = preferred_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let stem = Path::new(&safe)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("page");
    let ext = Path::new(&safe)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("png");
    let mut dest = dir.join(format!("{stem}.{ext}"));
    let mut n = 0u32;
    while dest.exists() {
        n += 1;
        dest = dir.join(format!("{stem}_{n}.{ext}"));
    }
    if std::fs::hard_link(src, &dest).is_ok() {
        return Ok(dest);
    }
    std::fs::copy(src, &dest).map_err(|e| format!("拷贝页图到会话目录失败: {e}"))?;
    Ok(dest)
}

/// 工程旁视频池缓存目录: `foo.staffcrop` → `foo.staffcrop.cache`.
pub fn project_cache_dir(project_path: &Path) -> PathBuf {
    let mut s = project_path.as_os_str().to_os_string();
    s.push(".cache");
    PathBuf::from(s)
}

#[allow(dead_code)]
pub fn pool_cache_png(project_path: &Path, group_id: &str) -> PathBuf {
    project_cache_dir(project_path)
        .join("pool")
        .join(format!("{group_id}.png"))
}

#[allow(dead_code)]
pub fn pool_thumb_png(project_path: &Path, group_id: &str) -> PathBuf {
    project_cache_dir(project_path)
        .join("pool")
        .join(format!("{group_id}_thumb.png"))
}

/// 删掉当前组合列表里已经没有的缓存 PNG, 避免删组后磁盘一直涨.
pub fn prune_pool_cache(cache_root: &Path, live_group_ids: &std::collections::HashSet<String>) {
    let Ok(rd) = std::fs::read_dir(cache_root) else {
        return;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let gid = if let Some(stem) = name.strip_suffix(".png") {
            stem.strip_suffix("_thumb").unwrap_or(stem)
        } else if let Some(stem) = name.strip_suffix(".prev.jpg") {
            stem
        } else {
            continue;
        };
        if !live_group_ids.contains(gid) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// 可用物理内存字节 (启发式). 失败时给一个保守默认.
pub fn available_memory_bytes() -> u64 {
    #[cfg(windows)]
    {
        windows_available_memory().unwrap_or(2 * 1024 * 1024 * 1024)
    }
    #[cfg(target_os = "macos")]
    {
        macos_available_memory().unwrap_or(2 * 1024 * 1024 * 1024)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        2 * 1024 * 1024 * 1024
    }
}

/// 从 PNG 文件头读宽高, 不解码像素.
pub fn png_ihdr_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 24 || &bytes[..8] != SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if w == 0 || h == 0 {
        None
    } else {
        Some((w, h))
    }
}

/// 只读 PNG 前 24 字节. 不是 PNG 时返回 None.
pub fn png_file_dimensions(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 24];
    file.read_exact(&mut buf).ok()?;
    png_ihdr_dimensions(&buf)
}

/// 后台重渲等不要和界面抢 CPU. 失败时保持默认优先级.
pub fn set_background_thread_priority() {
    #[cfg(windows)]
    unsafe {
        const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    #[cfg(target_os = "macos")]
    unsafe {
        const QOS_CLASS_BACKGROUND: u32 = 0x09;
        extern "C" {
            fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
        }
        let _ = pthread_set_qos_class_self_np(QOS_CLASS_BACKGROUND, 0);
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn GetCurrentThread() -> isize;
    fn SetThreadPriority(thread: isize, priority: i32) -> i32;
}

/// 根据可用内存与单任务峰值估算并发度 (至少 1).
pub fn concurrency_for_peak(peak_bytes: u64) -> usize {
    let avail = available_memory_bytes();
    let budget = (avail as f64 * 0.45) as u64;
    let peak = peak_bytes.max(64 * 1024 * 1024);
    ((budget / peak).max(1) as usize).clamp(1, 4)
}

#[cfg(target_os = "macos")]
fn macos_available_memory() -> Option<u64> {
    #[repr(C)]
    struct VmStatistics64 {
        free_count: u32,
        active_count: u32,
        inactive_count: u32,
        wire_count: u32,
        zero_fill_count: u64,
        reactivations: u64,
        pageins: u64,
        pageouts: u64,
        faults: u64,
        cow_faults: u64,
        lookups: u64,
        hits: u64,
        purges: u64,
        purgeable_count: u32,
        speculative_count: u32,
        decompressions: u64,
        compressions: u64,
        swapins: u64,
        swapouts: u64,
        compressor_page_count: u32,
        throttled_count: u32,
        external_page_count: u32,
        internal_page_count: u32,
        total_uncompressed_pages_in_compressor: u64,
    }
    extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics64(host: u32, flavor: i32, info: *mut u8, count: *mut u32) -> i32;
        fn sysctlbyname(
            name: *const i8,
            oldp: *mut u8,
            oldlenp: *mut usize,
            newp: *mut u8,
            newlen: usize,
        ) -> i32;
    }
    const HOST_VM_INFO64: i32 = 4;
    unsafe {
        let mut pagesize: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        if sysctlbyname(
            c"hw.pagesize".as_ptr(),
            (&mut pagesize as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        ) != 0
            || pagesize == 0
        {
            return None;
        }
        let mut stats = std::mem::MaybeUninit::<VmStatistics64>::uninit();
        let mut count = (std::mem::size_of::<VmStatistics64>() / std::mem::size_of::<u32>()) as u32;
        if host_statistics64(
            mach_host_self(),
            HOST_VM_INFO64,
            stats.as_mut_ptr().cast(),
            &mut count,
        ) != 0
        {
            return None;
        }
        let stats = stats.assume_init();
        let pages = stats.free_count as u64
            + stats.inactive_count as u64
            + stats.speculative_count as u64;
        Some(pages.saturating_mul(pagesize))
    }
}

#[cfg(windows)]
fn windows_available_memory() -> Option<u64> {
    use std::mem::MaybeUninit;
    #[repr(C)]
    struct MemoryStatusEx {
        dw_length: u32,
        dw_memory_load: u32,
        ull_total_phys: u64,
        ull_avail_phys: u64,
        ull_total_page_file: u64,
        ull_avail_page_file: u64,
        ull_total_virtual: u64,
        ull_avail_virtual: u64,
        ull_avail_extended_virtual: u64,
    }
    extern "system" {
        fn GlobalMemoryStatusEx(lpBuffer: *mut MemoryStatusEx) -> i32;
    }
    let mut st = MaybeUninit::<MemoryStatusEx>::uninit();
    unsafe {
        let p = st.as_mut_ptr();
        (*p).dw_length = std::mem::size_of::<MemoryStatusEx>() as u32;
        if GlobalMemoryStatusEx(p) == 0 {
            return None;
        }
        Some((*p).ull_avail_phys)
    }
}

#[cfg(test)]
mod window_radius_tests {
    use super::org_thumb_path;
    use super::window_radius_for_bytes;
    use std::path::PathBuf;

    #[test]
    fn small_pages_keep_default_radius() {
        assert_eq!(window_radius_for_bytes(8 * 1024 * 1024), 4);
    }

    #[test]
    fn heavy_pages_shrink_to_two() {
        assert_eq!(window_radius_for_bytes(30 * 1024 * 1024), 2);
    }

    #[test]
    fn huge_pages_shrink_to_one() {
        assert_eq!(window_radius_for_bytes(80 * 1024 * 1024), 1);
    }

    #[test]
    fn png_ihdr_matches_encoded_image() {
        use image::{Rgb, RgbImage};
        let img = RgbImage::from_pixel(13, 27, Rgb([1, 2, 3]));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        assert_eq!(super::png_ihdr_dimensions(bytes.get_ref()), Some((13, 27)));
    }

    #[test]
    fn org_thumb_sidecar_keeps_stem() {
        let p = PathBuf::from("tmp/Chopin_p012.png");
        assert_eq!(
            org_thumb_path(&p).file_name().and_then(|s| s.to_str()),
            Some("Chopin_p012.org.jpg")
        );
    }

    #[test]
    fn map_band_identity_when_same_height() {
        assert_eq!(super::map_band_to_proxy(100, 50, 1000, 1000), (100, 50));
    }

    #[test]
    fn jpeg_named_png_opens_by_header() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../月光下的德累斯顿.png");
        if !path.is_file() {
            return;
        }
        let img = super::open_image(&path).expect("按文件头打开底色");
        assert_eq!((img.width(), img.height()), (1422, 800));
        assert_eq!(
            super::image_file_dimensions(&path).expect("按文件头读尺寸"),
            (1422, 800)
        );
    }

    #[test]
    fn map_band_scales_to_proxy() {
        let (y, h) = super::map_band_to_proxy(1000, 500, 6000, 1200);
        assert_eq!(y, 200);
        assert_eq!(h, 100);
    }

    #[test]
    fn crop_rect_fast_copies_block() {
        let mut img = image::RgbImage::from_pixel(8, 6, image::Rgb([1, 2, 3]));
        img.put_pixel(3, 2, image::Rgb([9, 8, 7]));
        let c = super::crop_rect_fast(&img, 2, 1, 3, 2);
        assert_eq!(c.dimensions(), (3, 2));
        assert_eq!(*c.get_pixel(1, 1), image::Rgb([9, 8, 7]));
    }

    #[test]
    fn save_rgb_png_fast_roundtrip() {
        let dir = std::env::temp_dir().join("score_sync_png_fast_test");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("tiny.png");
        let img = image::RgbImage::from_pixel(4, 3, image::Rgb([9, 8, 7]));
        super::save_rgb_png_fast(&img, &path).unwrap();
        let back = super::load_rgb(&path).unwrap();
        assert_eq!(back.dimensions(), (4, 3));
        assert_eq!(*back.get_pixel(1, 1), image::Rgb([9, 8, 7]));
        let prev = super::pool_preview_jpeg(&path);
        super::save_rgb_preview_jpeg(&img, &prev, 2048).unwrap();
        let prev_im = image::open(&prev).unwrap().to_rgb8();
        assert_eq!(prev_im.dimensions(), (4, 3));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&prev);
    }
}
