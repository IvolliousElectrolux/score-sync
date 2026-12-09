//! ffmpeg 导出流水线.
//!
//! 预览跟音频时钟 (秒). 输出时长 = 帧数 / fps, 跟音频 `-t` 同一把尺子.
//! 每一帧该显示哪一页, 仍按时间轴的 `covering_*` 算, 不在接缝上丢帧.
//!
//! 内存: 同时只解码当前页, 以及刷入/交叠要用的另一页. 不再把整池 RGBA 留到导出结束.
//!
//! 速度有两条路, 看 sidecar 有没有 `concat` 解复用器:
//! - 有: 静止段往编码器只送一帧, 滤镜 `tpad` 按导出帧率克隆成这一页的帧数
//!   (没有 `tpad` 时改为在管道里重复送同一帧). 编码器写出 1 个关键帧和几乎为空的
//!   P 帧, 大约每 30 秒一个关键帧. 不能把同一份关键帧在样品表里重复 N 次再
//!   `-c copy` 拼接, 拼接时每个重复都会被原样写成一份完整关键帧, 体积按帧数膨胀.
//!   转场段按帧画. 各段再 `-c copy` 拼起来. 容器和码流都是一帧 1/fps.
//!   本机硬件编码器可用, 且画面不超过该编码的硬件上限时, 静止和转场都交给它.
//!   AVC 任一边超过 4096 直接改用软件编码器. 硬件中途失败则整条时间轴改用同编码的
//!   软件编码器, 帧数不变. 两套参数不混在同一次拼接里.
//! - 没有: 仍按帧写入 stdin, 但先转成编码器要的 nv12 / yuv420p, 不再每帧做 RGBA→YUV.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use image::RgbaImage;

use crate::hw_encode::{
    AVC_HW_MAX_EDGE, resolve_encoder, select_video_encoder, video_codec_args, VideoEncoder,
};
use crate::model::{AudioClip, FadeKind, MaterialItem, Timeline};
use crate::yuv::{rgba_to_yuv420, Yuv420};

/// ffmpeg 可执行文件路径: 优先找程序自身同目录下的 `ffmpeg(.exe)` (发行包
/// 自带, 用户不用单独装 ffmpeg), 找不到再退回 PATH 里的 `ffmpeg` (方便开发
/// 环境直接用系统装的那份).
///
/// 这是裁剪版 sidecar, 不是完整 ffmpeg. 能/不能做什么见仓库 README
/// 「裁剪版 ffmpeg」, 准绳是 `scripts/build_ffmpeg.sh` 的 configure 列表.
pub(crate) fn ffmpeg_path() -> PathBuf {
    let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(&name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(name)
}

/// 导出画面用的编码. AVC 始终可选. HEVC / AV1 只在本机硬件编码器探测通过后出现.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    Avc,
    Hevc,
    Av1,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::Avc => "AVC",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mkv,
}

impl Container {
    pub fn ext(&self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mkv => "mkv",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Container::Mp4 => "MP4",
            Container::Mkv => "MKV",
        }
    }

    /// 音频编码: MP4 用有损 AAC (兼容性最好), MKV 用无损 FLAC (体积更大,
    /// 音质无损).
    pub fn audio_codec(&self) -> &'static str {
        match self {
            Container::Mp4 => "aac",
            Container::Mkv => "flac",
        }
    }

    fn audio_ext(&self) -> &'static str {
        match self {
            Container::Mp4 => "m4a",
            Container::Mkv => "flac",
        }
    }

    /// UI 提示文案: 说明两种容器对应的音频压缩方式.
    pub fn audio_hint(&self) -> &'static str {
        match self {
            Container::Mp4 => "MP4: 音频转码为有损 AAC, 兼容性最好, 体积较小.",
            Container::Mkv => "MKV: 音频保留为无损 FLAC, 音质无损, 体积较大.",
        }
    }
}

#[derive(Clone)]
pub struct ExportOptions {
    pub container: Container,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub crf: u32,
    pub out_path: PathBuf,
    /// 「保持背景为底色」时 ffmpeg fade 的目标色.
    pub fade_bg_rgb: [u8; 3],
}

impl ExportOptions {
    /// 分辨率不再让用户选: 加底色后各图比例相同, 但高矮谱面像素可能不同
    /// (contain: 宽条上下补边、高图左右补边). 取池中面积最大的一张, 其余
    /// dump 时 `fit_pad` 装进同一画布. 素材池为空时给一个保守的默认值
    /// (此时也导不出任何内容, 不会真正用到).
    ///
    /// libx264 + `yuv420p` 要求宽高都是偶数, 奇数分辨率会在打开编码器时直接
    /// 报 `Error while opening encoder - maybe incorrect parameters such as
    /// bit_rate, rate, width or height`. 这里向上取偶, 再在 dump 时用黑边补齐.
    pub fn size_from_pool(pool: &[MaterialItem]) -> (u32, u32) {
        let (w, h) = pool
            .iter()
            .map(|m| (m.width, m.height))
            .max_by_key(|&(w, h)| (w as u64).saturating_mul(h as u64))
            .unwrap_or((1920, 1080));
        (even_dim(w), even_dim(h))
    }
}

/// 向上取偶且至少为 2 (x264 / yuv420p 硬性要求).
fn even_dim(n: u32) -> u32 {
    let n = n.max(2);
    if n % 2 == 0 {
        n
    } else {
        n + 1
    }
}

pub enum ExportMsg {
    Progress(String),
    Done(Result<PathBuf, String>),
}

/// 时间轴上连续相同画面 (同一页 + 同一淡入淡出状态) 的一段, 单位是整帧.
struct FrameRun {
    gid: String,
    frames: u64,
    fade: Option<(FadeKind, bool)>,
}

/// 第一个 PTS >= `t` 的帧号 (`ceil(t * fps)`).
///
/// 第 `F` 帧从 `F / fps` 开始显示. 若用 `round(t * fps)`, 翻页会发生在切点
/// *之前* 的那一帧起点上, 导出就会相对预览向前偏.
fn frame_at_or_after(t: f64, fps: u32) -> u64 {
    let fps = fps.max(1) as f64;
    if !t.is_finite() || t <= 0.0 {
        return 0;
    }
    let x = t * fps;
    let r = x.round();
    if (x - r).abs() <= 1e-9 {
        r.max(0.0) as u64
    } else {
        x.ceil().max(0.0) as u64
    }
}

fn frames_to_seconds(frames: u64, fps: u32) -> f64 {
    frames as f64 / fps.max(1) as f64
}

fn frame_time(f: u64, fps: u32) -> f64 {
    f as f64 / fps.max(1) as f64
}

/// 先冻结时间轴, 再按预览同一套 `covering_*` 把每一帧贴到 `t = F/fps`.
fn build_frame_runs(timeline: &Timeline, fps: u32) -> Vec<FrameRun> {
    let fps = fps.max(1);
    let end_f = frame_at_or_after(timeline.timeline_end(), fps);
    if end_f == 0 {
        return Vec::new();
    }

    let mut cuts: Vec<u64> = vec![0, end_f];
    for c in &timeline.video_clips {
        cuts.push(frame_at_or_after(c.start, fps).min(end_f));
        cuts.push(frame_at_or_after(c.end, fps).min(end_f));
    }
    for fade in &timeline.fades {
        cuts.push(frame_at_or_after(fade.start, fps).min(end_f));
        cuts.push(frame_at_or_after(fade.end, fps).min(end_f));
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut runs: Vec<FrameRun> = Vec::new();
    for w in cuts.windows(2) {
        let f0 = w[0];
        let f1 = w[1];
        if f1 <= f0 {
            continue;
        }
        let t = frame_time(f0, fps);
        let gid = timeline
            .covering_clip(t)
            .map(|c| c.group_id.clone())
            .unwrap_or_else(|| BLACK_KEY.to_string());
        let fade = timeline.covering_fade(t).map(|f| (f.kind, f.keep_bg));
        if let Some(last) = runs.last_mut() {
            if last.gid == gid && last.fade == fade {
                last.frames += f1 - f0;
                continue;
            }
        }
        runs.push(FrameRun {
            gid,
            frames: f1 - f0,
            fade,
        });
    }
    runs
}

const BLACK_KEY: &str = "__black__";

struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> std::io::Result<Self> {
        let dir = std::env::temp_dir()
            .join("score_video")
            .join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 把图片等比缩放到不超过 `target_w x target_h`, 再用不透明黑色居中补齐到
/// 目标尺寸 (等价于以前交给 ffmpeg `scale=...:force_original_aspect_ratio=
/// decrease,pad=...` 做的事, 挪到这边用 Rust 提前算好). 已经是目标尺寸就
/// 直接照抄, 不用再走一遍缩放.
///
/// 这样做是因为素材池里各图片理论上尺寸该完全一致 (加底色后统一画布), 但
/// 只要有一张不完全一致 (或黑场帧尺寸算法不完全对齐), ffmpeg 拿 concat
/// demuxer 顺序喂图给 `scale,pad,fps,format` 这条 `-vf` 链时, 中途切换到不同
/// 尺寸/像素格式的输入会触发它重新协商 filter graph, 这个"重新协商"在部分
/// ffmpeg 版本上并不稳定, 会报 `Error reinitializing filters!` /
/// `Invalid argument` 而直接失败. 提前在这里统一好尺寸和像素格式 (都是不
/// 带透明的 RGBA, alpha 全 255), 喂给 ffmpeg 的每一帧就完全一致, 不会再触发
/// 这个重协商路径.
fn fit_pad(img: &RgbaImage, target_w: u32, target_h: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let target_w = even_dim(target_w);
    let target_h = even_dim(target_h);
    if w == target_w && h == target_h {
        return img.clone();
    }
    let scale = (target_w as f64 / w.max(1) as f64).min(target_h as f64 / h.max(1) as f64);
    let nw = ((w as f64 * scale).round() as u32).clamp(1, target_w);
    let nh = ((h as f64 * scale).round() as u32).clamp(1, target_h);
    // 缩放后的宽高也取偶, 避免 overlay 到偶数画布时出现半像素偏差.
    let nw = even_dim(nw).min(target_w);
    let nh = even_dim(nh).min(target_h);
    let resized = image::imageops::resize(img, nw, nh, image::imageops::FilterType::Lanczos3);
    let mut canvas = RgbaImage::from_pixel(target_w, target_h, image::Rgba([0, 0, 0, 255]));
    let ox = ((target_w - nw) / 2) as i64;
    let oy = ((target_h - nh) / 2) as i64;
    image::imageops::overlay(&mut canvas, &resized, ox, oy);
    canvas
}

/// 导出期间的页缓存: 最多留两张 RGBA (当前页 + 转场的另一页).
/// 预览贴图是缩小后的 JPEG, 和这里的全分辨率不是同一份, 不互相占用.
struct PageSource<'a> {
    pool: &'a [MaterialItem],
    w: u32,
    h: u32,
    slots: Vec<(String, Arc<Vec<u8>>)>,
    black: Arc<Vec<u8>>,
}

impl<'a> PageSource<'a> {
    fn new(pool: &'a [MaterialItem], w: u32, h: u32) -> Self {
        let w = even_dim(w);
        let h = even_dim(h);
        let black = RgbaImage::from_pixel(w, h, image::Rgba([0, 0, 0, 255])).into_raw();
        Self {
            pool,
            w,
            h,
            slots: Vec::new(),
            black: Arc::new(black),
        }
    }

    fn rgba(&mut self, gid: &str) -> Result<Arc<Vec<u8>>, String> {
        if gid == BLACK_KEY {
            return Ok(Arc::clone(&self.black));
        }
        if let Some(i) = self.slots.iter().position(|(id, _)| id == gid) {
            let slot = self.slots.remove(i);
            let arc = Arc::clone(&slot.1);
            self.slots.insert(0, slot);
            return Ok(arc);
        }
        let item = self
            .pool
            .iter()
            .find(|m| m.group_id == gid)
            .ok_or_else(|| format!("素材 {gid} 缺少图片, 无法导出"))?;
        let rgba = item.load_rgba()?;
        let (iw, ih) = rgba.dimensions();
        let raw = if iw == self.w && ih == self.h {
            rgba.into_raw()
        } else {
            fit_pad(&rgba, self.w, self.h).into_raw()
        };
        let arc = Arc::new(raw);
        self.slots.insert(0, (gid.to_string(), Arc::clone(&arc)));
        if self.slots.len() > 2 {
            self.slots.pop();
        }
        Ok(arc)
    }
}

/// 静止段和转场段都按导出帧率出这么多帧. 静止段后面是预测帧, 不是再存一张关键帧.
fn segment_pictures(frames: u64) -> u64 {
    frames.max(1)
}

/// 静止页大约每 30 秒一个关键帧. 至少 2, 避免 GOP 写成 0.
fn still_gop(fps: u32) -> u32 {
    fps.max(1).saturating_mul(30).max(2)
}

/// 输入只有 1 帧时, 在末尾克隆出其余帧. `stop` 是额外的帧数.
fn still_pad_filter(frames: u64) -> String {
    format!("tpad=stop_mode=clone:stop={}", frames.saturating_sub(1))
}

fn without_format_filter(args: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
            continue;
        }
        if arg == "-vf" {
            skip = true;
            continue;
        }
        out.push(arg);
    }
    out
}

fn concat_demuxer_available() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let mut cmd = Command::new(ffmpeg_path());
        cmd.args(["-hide_banner", "-demuxers"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let Ok(output) = cmd.output() else {
            return false;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        text.lines()
            .any(|line| line.split_whitespace().nth(1) == Some("concat"))
    })
}

/// 裁剪版 sidecar 要带 `tpad`. 旧 sidecar 没有时, 静止段改为在管道里重复送帧.
fn tpad_available() -> bool {
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| {
        let mut cmd = Command::new(ffmpeg_path());
        cmd.args(["-hide_banner", "-filters"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let Ok(output) = cmd.output() else {
            return false;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        text.split_whitespace().any(|word| word == "tpad")
    })
}

fn ffconcat_path(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "/")
        .replace('\'', "'\\''")
}

/// 把一帧 (或一段转场的每一帧) 画进 `frame`. `layout = None` 时 `frame` 是 RGBA.
struct FramePainter<'a> {
    source: PageSource<'a>,
    w: u32,
    h: u32,
    layout: Option<Yuv420>,
    scratch: Vec<u8>,
    frame: Vec<u8>,
    fade_bg: [u8; 3],
}

impl<'a> FramePainter<'a> {
    fn new(
        pool: &'a [MaterialItem],
        w: u32,
        h: u32,
        layout: Option<Yuv420>,
        fade_bg: [u8; 3],
    ) -> Self {
        let w = even_dim(w);
        let h = even_dim(h);
        let rgba_len = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        Self {
            source: PageSource::new(pool, w, h),
            w,
            h,
            layout,
            scratch: vec![0u8; rgba_len],
            frame: Vec::new(),
            fade_bg,
        }
    }

    fn fill_still(&mut self, gid: &str) -> Result<(), String> {
        let rgba = self.source.rgba(gid)?;
        match self.layout {
            None => {
                self.frame.clear();
                self.frame.extend_from_slice(&rgba);
            }
            Some(layout) => rgba_to_yuv420(&rgba, self.w, self.h, layout, &mut self.frame),
        }
        Ok(())
    }

    /// 转场这一帧. 没有实际叠色时退回静止页.
    fn fill_at(&mut self, timeline: &Timeline, run: &FrameRun, t: f64) -> Result<(), String> {
        let kind = run.fade.map(|(k, _)| k);
        let blended = match kind {
            Some(FadeKind::WipeLtr) => {
                if let Some((prev, next, p, _)) = timeline.page_blend_at(t) {
                    let prev_img = self.source.rgba(prev)?;
                    let next_img = self.source.rgba(next)?;
                    apply_wipe(&prev_img, &next_img, &mut self.scratch, p as f32, self.w);
                    true
                } else {
                    false
                }
            }
            Some(FadeKind::Dissolve) => {
                if let Some((prev, next, p, _)) = timeline.page_blend_at(t) {
                    let prev_img = self.source.rgba(prev)?;
                    let next_img = self.source.rgba(next)?;
                    apply_dissolve(&prev_img, &next_img, &mut self.scratch, p as f32);
                    true
                } else {
                    false
                }
            }
            _ => match fade_overlay_at(timeline, t, self.fade_bg) {
                Some((alpha, bg)) if alpha > 0.004 => {
                    let pixels = self.source.rgba(&run.gid)?;
                    apply_fade_overlay(&pixels, &mut self.scratch, alpha, bg);
                    true
                }
                _ => false,
            },
        };
        if blended {
            match self.layout {
                None => {
                    self.frame.clear();
                    self.frame.extend_from_slice(&self.scratch);
                }
                Some(layout) => {
                    rgba_to_yuv420(&self.scratch, self.w, self.h, layout, &mut self.frame)
                }
            }
        } else {
            self.fill_still(&run.gid)?;
        }
        Ok(())
    }
}

fn fade_overlay_at(timeline: &Timeline, t: f64, fade_bg: [u8; 3]) -> Option<(f32, [u8; 3])> {
    let fade = timeline.covering_fade(t)?;
    if fade.kind.is_page_cut() {
        return None;
    }
    let span = (fade.end - fade.start).max(1e-6);
    let p = ((t - fade.start) / span).clamp(0.0, 1.0);
    let alpha = match fade.kind {
        FadeKind::In => 1.0 - p,
        FadeKind::Out => p,
        FadeKind::WipeLtr | FadeKind::Dissolve => return None,
    } as f32;
    let bg = if fade.keep_bg { fade_bg } else { [0, 0, 0] };
    Some((alpha, bg))
}

fn apply_fade_overlay(src: &[u8], dst: &mut [u8], alpha: f32, bg: [u8; 3]) {
    let a = alpha.clamp(0.0, 1.0);
    let ia = 1.0 - a;
    for (out, px) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        out[0] = (px[0] as f32 * ia + bg[0] as f32 * a + 0.5) as u8;
        out[1] = (px[1] as f32 * ia + bg[1] as f32 * a + 0.5) as u8;
        out[2] = (px[2] as f32 * ia + bg[2] as f32 * a + 0.5) as u8;
        out[3] = 255;
    }
}

/// 左→右硬切擦除: `progress` 为 0 时整帧上一页, 1 时整帧下一页.
/// 两页线性叠化: `progress` 为 0 时整帧上一页, 1 时整帧下一页.
fn apply_dissolve(prev: &[u8], next: &[u8], dst: &mut [u8], progress: f32) {
    let p = progress.clamp(0.0, 1.0);
    let ip = 1.0 - p;
    if dst.len() != prev.len() || dst.len() != next.len() || dst.len() % 4 != 0 {
        if dst.len() == next.len() {
            dst.copy_from_slice(next);
        }
        return;
    }
    for (out, (a, b)) in dst
        .chunks_exact_mut(4)
        .zip(prev.chunks_exact(4).zip(next.chunks_exact(4)))
    {
        out[0] = (a[0] as f32 * ip + b[0] as f32 * p + 0.5) as u8;
        out[1] = (a[1] as f32 * ip + b[1] as f32 * p + 0.5) as u8;
        out[2] = (a[2] as f32 * ip + b[2] as f32 * p + 0.5) as u8;
        out[3] = 255;
    }
}

fn apply_wipe(prev: &[u8], next: &[u8], dst: &mut [u8], progress: f32, width: u32) {
    let width = width.max(1) as usize;
    let split = ((progress.clamp(0.0, 1.0) * width as f32) as usize).min(width);
    let row_bytes = width * 4;
    if dst.len() != prev.len() || dst.len() != next.len() || row_bytes == 0 {
        dst.copy_from_slice(next);
        return;
    }
    for (out_row, (prev_row, next_row)) in dst.chunks_exact_mut(row_bytes).zip(
        prev.chunks_exact(row_bytes)
            .zip(next.chunks_exact(row_bytes)),
    ) {
        let left = split * 4;
        out_row[..left].copy_from_slice(&next_row[..left]);
        out_row[left..].copy_from_slice(&prev_row[left..]);
    }
}

fn run_ffmpeg(
    args: &[std::ffi::OsString],
    step: &str,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    run_ffmpeg_in(args, step, tx, None)
}

fn run_ffmpeg_in(
    args: &[std::ffi::OsString],
    step: &str,
    tx: &async_channel::Sender<ExportMsg>,
    cwd: Option<&Path>,
) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg_path());
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| {
        crate::error::Error::FfmpegSpawn {
            step: step.to_string(),
            source: e,
        }
        .to_string()
    })?;

    let tail = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let reader_handle = child.stderr.take().map(|stderr| {
        let tx = tx.clone();
        let step = step.to_string();
        let tail = tail.clone();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stderr);
            let mut buf: Vec<u8> = Vec::new();
            let mut last_sent: Option<Instant> = None;
            for byte in reader.by_ref().bytes() {
                let Ok(b) = byte else { break };
                if b != b'\n' && b != b'\r' {
                    buf.push(b);
                    continue;
                }
                if buf.is_empty() {
                    continue;
                }
                let text = String::from_utf8_lossy(&buf).trim().to_string();
                buf.clear();
                if text.is_empty() {
                    continue;
                }
                if let Ok(mut t) = tail.lock() {
                    push_log_tail(&mut t, &text);
                }
                let should_send = last_sent
                    .map(|t| t.elapsed() >= Duration::from_millis(150))
                    .unwrap_or(true);
                if should_send {
                    last_sent = Some(Instant::now());
                    let _ = tx.send_blocking(ExportMsg::Progress(format!("[{step}] {text}")));
                }
            }
        })
    });

    let status = child.wait().map_err(|e| {
        crate::error::Error::Ffmpeg {
            step: step.to_string(),
            detail: format!("等待进程结束失败: {e}"),
        }
        .to_string()
    })?;
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    if !status.success() {
        let detail = tail
            .lock()
            .map(|t| t.trim().to_string())
            .unwrap_or_default();
        let detail = if detail.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            format!("退出码 {:?}:\n{detail}", status.code())
        };
        return Err(crate::error::Error::Ffmpeg {
            step: step.to_string(),
            detail,
        }
        .to_string());
    }
    Ok(())
}

fn push_log_tail(tail: &mut String, text: &str) {
    tail.push_str(text);
    tail.push('\n');
    const MAX: usize = 6000;
    if tail.len() <= MAX {
        return;
    }
    let mut cut = tail.len() - MAX;
    while cut < tail.len() && !tail.is_char_boundary(cut) {
        cut += 1;
    }
    tail.drain(0..cut);
}

/// 探测结果再按分辨率收一次. 超限时直接用软件编码器, 并给出要显示的原因.
fn pick_encoder_for(codec: VideoCodec, w: u32, h: u32) -> (VideoEncoder, Option<String>) {
    let detected = select_video_encoder(codec);
    let chosen = resolve_encoder(detected, codec, w, h);
    if chosen == detected {
        return (chosen, None);
    }
    (
        chosen,
        Some(format!(
            "画面 {w}x{h} 超过 AVC 硬件编码上限 {AVC_HW_MAX_EDGE}, 改用 {} (选 HEVC 可走硬件)",
            VideoEncoder::Software.ffmpeg_name(codec)
        )),
    )
}

/// 错误文本的最后一行有内容的话. 第一行通常只是「ffmpeg 执行失败」.
fn error_brief(err: &str) -> String {
    err.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(180)
        .collect()
}

fn os(s: impl Into<String>) -> std::ffi::OsString {
    std::ffi::OsString::from(s.into())
}
fn os_path(p: &Path) -> std::ffi::OsString {
    p.as_os_str().to_owned()
}

struct EncodeFailure {
    message: String,
    /// 编码器拒绝了这条命令. 换 libx264 再试一次.
    retryable: bool,
}

impl From<String> for EncodeFailure {
    fn from(message: String) -> Self {
        let retryable = message.contains("退出码")
            || message.contains("写入帧失败")
            || message.contains("刷新帧数据失败")
            || message.contains("ffmpeg 执行失败");
        Self { message, retryable }
    }
}

fn encode_raw_video(
    pool: &[MaterialItem],
    timeline: &Timeline,
    runs: &[FrameRun],
    n_frames: u64,
    opts: &ExportOptions,
    encoder: VideoEncoder,
    out_path: &Path,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), EncodeFailure> {
    let fps = opts.fps.max(1);
    let w = even_dim(opts.width);
    let h = even_dim(opts.height);
    let layout = encoder.stored_yuv();
    let label = encoder.label(opts.codec);
    let mut args = vec![
        os("-y"),
        os("-f"),
        os("rawvideo"),
        os("-pix_fmt"),
        os(layout.ffmpeg_name()),
        os("-s"),
        os(format!("{w}x{h}")),
        os("-framerate"),
        os(fps.to_string()),
        os("-i"),
        os("-"),
        os("-frames:v"),
        os(n_frames.to_string()),
    ];
    for arg in without_format_filter(video_codec_args(opts.codec, encoder, opts.crf)) {
        args.push(os(arg));
    }
    args.extend([
        os("-video_track_timescale"),
        os(fps.to_string()),
        os("-an"),
        os_path(out_path),
    ]);

    let mut cmd = Command::new(ffmpeg_path());
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().map_err(|e| {
        crate::error::Error::FfmpegSpawn {
            step: "按帧编码".to_string(),
            source: e,
        }
        .to_string()
    })?;

    let tail = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let reader_handle = child.stderr.take().map(|stderr| {
        let tx = tx.clone();
        let tail = tail.clone();
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stderr);
            let mut buf: Vec<u8> = Vec::new();
            let mut last_sent: Option<Instant> = None;
            for byte in reader.by_ref().bytes() {
                let Ok(b) = byte else { break };
                if b != b'\n' && b != b'\r' {
                    buf.push(b);
                    continue;
                }
                if buf.is_empty() {
                    continue;
                }
                let text = String::from_utf8_lossy(&buf).trim().to_string();
                buf.clear();
                if text.is_empty() {
                    continue;
                }
                if let Ok(mut t) = tail.lock() {
                    push_log_tail(&mut t, &text);
                }
                let should_send = last_sent
                    .map(|t| t.elapsed() >= Duration::from_millis(150))
                    .unwrap_or(true);
                if should_send {
                    last_sent = Some(Instant::now());
                    let _ = tx.send_blocking(ExportMsg::Progress(format!("[按帧编码] {text}")));
                }
            }
        })
    });

    let write_result = (|| -> Result<(), String> {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg stdin 不可写".to_string())?;
        let mut painter = FramePainter::new(pool, w, h, Some(layout), opts.fade_bg_rgb);
        let mut written = 0u64;
        let started = Instant::now();
        let mut last_progress = Instant::now() - Duration::from_secs(1);
        let mut report = |written: u64| {
            if last_progress.elapsed() < Duration::from_millis(200) {
                return;
            }
            last_progress = Instant::now();
            let head = format!("编码 {written}/{n_frames} 帧 ({label})");
            let _ = tx.send_blocking(ExportMsg::Progress(with_remaining(
                &head,
                started.elapsed().as_secs_f64(),
                written,
                n_frames,
            )));
        };
        for run in runs {
            if run.fade.is_none() {
                painter.fill_still(&run.gid)?;
                for _ in 0..run.frames {
                    stdin
                        .write_all(&painter.frame)
                        .map_err(|e| format!("写入帧失败: {e}"))?;
                    written += 1;
                    report(written);
                }
            } else {
                let base = written;
                for i in 0..run.frames {
                    painter.fill_at(timeline, run, frame_time(base + i, fps))?;
                    stdin
                        .write_all(&painter.frame)
                        .map_err(|e| format!("写入帧失败: {e}"))?;
                    written += 1;
                    report(written);
                }
            }
        }
        if written != n_frames {
            return Err(format!("写出 {written} 帧, 期望 {n_frames}"));
        }
        stdin.flush().map_err(|e| format!("刷新帧数据失败: {e}"))?;
        Ok(())
    })();

    drop(child.stdin.take());
    let status = child.wait().map_err(|e| {
        crate::error::Error::Ffmpeg {
            step: "按帧编码".to_string(),
            detail: format!("等待进程结束失败: {e}"),
        }
        .to_string()
    })?;
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    if let Err(e) = write_result {
        let detail = tail
            .lock()
            .map(|t| t.trim().to_string())
            .unwrap_or_default();
        if detail.is_empty() {
            return Err(e.into());
        }
        return Err(format!("{e}\n{detail}").into());
    }
    if !status.success() {
        let detail = tail
            .lock()
            .map(|t| t.trim().to_string())
            .unwrap_or_default();
        let detail = if detail.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            format!("退出码 {:?}:\n{detail}", status.code())
        };
        return Err(crate::error::Error::Ffmpeg {
            step: "按帧编码".to_string(),
            detail,
        }
        .to_string()
        .into());
    }
    Ok(())
}

fn build_audio(
    clips: &[AudioClip],
    target_duration: f64,
    out_audio: &Path,
    codec: &str,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    for c in clips {
        if !c.path.is_file() {
            return Err(crate::error::Error::AudioMissing(c.path.clone()).to_string());
        }
    }
    let target = format!("{target_duration:.9}");
    if clips.is_empty() {
        let args = vec![
            os("-y"),
            os("-f"),
            os("lavfi"),
            os("-i"),
            os("anullsrc=r=44100:cl=stereo"),
            os("-t"),
            os(target),
            os("-c:a"),
            os(codec),
            os_path(out_audio),
        ];
        return run_ffmpeg(&args, "生成静音音轨", tx);
    }
    // 每段用 atrim 按 `offset`/`duration` 裁切, 再 pad/trim 成时间轴上声明的
    // 整段时长, 最后 concat. 不要用输入侧 `-ss`/`-t`: 压缩格式按包对齐,
    // 多段接缝每段差几十毫秒, 后面的乐章会越偏越远; 单轨没有接缝所以从前
    // 看不出来. 输出再 apad + `-t` 对齐量化后的视频时长.
    let mut args = vec![os("-y")];
    for c in clips {
        args.push(os("-i"));
        args.push(os_path(&c.path));
    }
    args.push(os("-filter_complex"));
    args.push(os(audio_concat_filter(clips)));
    args.push(os("-map"));
    args.push(os("[aout]"));
    args.push(os("-t"));
    args.push(os(target));
    args.push(os("-c:a"));
    args.push(os(codec));
    args.push(os_path(out_audio));
    let step = if clips.len() == 1 {
        "转码音频"
    } else {
        "合并多段音频"
    };
    run_ffmpeg(&args, step, tx)
}

/// 每段先裁到 `[offset, offset+duration)`, 统一成立体声, 再强制输出恰好
/// `duration` 秒 (短则静音补齐, 长则截断), 这样 concat 接缝落在时间轴边界上.
fn audio_concat_filter(clips: &[AudioClip]) -> String {
    let mut parts = Vec::with_capacity(clips.len() + 1);
    for (i, c) in clips.iter().enumerate() {
        let start = c.offset.max(0.0);
        let dur = c.duration.max(0.0);
        parts.push(format!(
            "[{i}:a:0]atrim=start={start:.9}:duration={dur:.9},asetpts=PTS-STARTPTS,\
             aformat=sample_fmts=fltp:channel_layouts=stereo,\
             apad=whole_dur={dur:.9},atrim=end={dur:.9},asetpts=PTS-STARTPTS[a{i}]"
        ));
    }
    let mut labels = String::new();
    for i in 0..clips.len() {
        labels.push_str(&format!("[a{i}]"));
    }
    if clips.len() == 1 {
        parts.push(format!("{labels}apad[aout]"));
    } else {
        parts.push(format!(
            "{labels}concat=n={}:v=0:a=1,apad[aout]",
            clips.len()
        ));
    }
    parts.join(";")
}

fn mux_final(
    video: &Path,
    audio: &Path,
    out_path: &Path,
    duration: f64,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    // 音频在 `build_audio` 里已经按容器要求编码成 aac/flac 了, 这里只是把
    // 两路已经编码好的流封装进同一个容器, 直接 copy 即可, 不必再转一次码
    // (否则 MKV 无损 flac 会在这一步又被强行转成有损 aac, 白做了).
    // 时长锁在视频的整帧网格上, 不用 `-shortest` (AAC 帧对齐可能让音频略短,
    // 再截一刀会把片尾画面切掉).
    let args = vec![
        os("-y"),
        os("-i"),
        os_path(video),
        os("-i"),
        os_path(audio),
        os("-map"),
        os("0:v:0"),
        os("-map"),
        os("1:a:0"),
        os("-c:v"),
        os("copy"),
        os("-c:a"),
        os("copy"),
        os("-t"),
        os(format!("{duration:.9}")),
        os_path(out_path),
    ];
    run_ffmpeg(&args, "合并音视频", tx)
}

fn push_still_pad(args: &mut Vec<std::ffi::OsString>, frames: u64, dynamic: bool, pad_still: bool) {
    if pad_still && !dynamic && frames > 1 {
        args.push(os("-vf"));
        args.push(os(still_pad_filter(frames)));
    }
}

fn held_hw_segment_args(
    codec: VideoCodec,
    encoder: VideoEncoder,
    fps: u32,
    w: u32,
    h: u32,
    frames: u64,
    dynamic: bool,
    pad_still: bool,
    crf: u32,
    out: &Path,
) -> Vec<std::ffi::OsString> {
    let pictures = segment_pictures(frames);
    let layout = encoder.stored_yuv();
    let mut args = vec![
        os("-y"),
        os("-hide_banner"),
        os("-loglevel"),
        os("error"),
        os("-progress"),
        os("pipe:2"),
        os("-framerate"),
        os(fps.max(1).to_string()),
        os("-f"),
        os("rawvideo"),
        os("-pix_fmt"),
        os(layout.ffmpeg_name()),
        os("-s"),
        os(format!("{w}x{h}")),
        os("-i"),
        os("-"),
        os("-frames:v"),
        os(pictures.to_string()),
        os("-fps_mode"),
        os("passthrough"),
    ];
    push_still_pad(&mut args, frames, dynamic, pad_still);
    for arg in without_format_filter(video_codec_args(codec, encoder, crf)) {
        args.push(os(arg));
    }
    // Media Foundation 不认 -bf / -g. 其余硬件关掉 B 帧, 大约每 30 秒一个关键帧.
    // 短转场才拼得稳, 静止页也不会每帧都是一份完整关键帧.
    if encoder != VideoEncoder::MediaFoundation {
        args.extend([os("-bf"), os("0"), os("-g"), os(still_gop(fps).to_string())]);
    }
    args.extend([
        os("-video_track_timescale"),
        os(fps.max(1).to_string()),
        os("-an"),
        os_path(out),
    ]);
    args
}

fn held_segment_args(
    codec: VideoCodec,
    fps: u32,
    w: u32,
    h: u32,
    frames: u64,
    dynamic: bool,
    pad_still: bool,
    crf: u32,
    preset: &str,
    out: &Path,
) -> Vec<std::ffi::OsString> {
    let pictures = segment_pictures(frames);
    let crf = crf.clamp(1, 51).to_string();
    let gop = still_gop(fps).to_string();
    let mut args = vec![
        os("-y"),
        os("-hide_banner"),
        os("-loglevel"),
        os("error"),
        os("-progress"),
        os("pipe:2"),
        os("-framerate"),
        os(fps.max(1).to_string()),
        os("-f"),
        os("rawvideo"),
        os("-pix_fmt"),
        os("yuv420p"),
        os("-s"),
        os(format!("{w}x{h}")),
        os("-i"),
        os("-"),
        os("-frames:v"),
        os(pictures.to_string()),
        os("-fps_mode"),
        os("passthrough"),
    ];
    push_still_pad(&mut args, frames, dynamic, pad_still);
    match codec {
        VideoCodec::Avc => args.extend([
            os("-c:v"),
            os("libx264"),
            os("-preset"),
            os(preset),
            os("-tune"),
            os("stillimage"),
            os("-bf"),
            os("0"),
            os("-g"),
            os(gop.as_str()),
            os("-sc_threshold"),
            os("0"),
            os("-profile:v"),
            os("high"),
            os("-crf"),
            os(crf.as_str()),
        ]),
        VideoCodec::Hevc => args.extend([
            os("-c:v"),
            os("libx265"),
            os("-preset"),
            os(preset),
            os("-tag:v"),
            os("hvc1"),
            os("-x265-params"),
            os("bframes=0:scenecut=0"),
            os("-g"),
            os(gop.as_str()),
            os("-crf"),
            os(crf.as_str()),
        ]),
        VideoCodec::Av1 => args.extend([
            os("-c:v"),
            os("libsvtav1"),
            os("-preset"),
            os(preset),
            os("-crf"),
            os(crf.as_str()),
            os("-svtav1-params"),
            os(format!("keyint={gop}:scd=0")),
        ]),
    }
    args.extend([
        os("-pix_fmt"),
        os("yuv420p"),
        os("-video_track_timescale"),
        os(fps.max(1).to_string()),
        os("-an"),
        os_path(out),
    ]);
    args
}

/// 已完成 `done` 张画面, 用掉 `elapsed_secs` 秒时, 剩下的还要多久.
fn eta_seconds(elapsed_secs: f64, done: u64, total: u64) -> Option<f64> {
    if done == 0 || total <= done || !(elapsed_secs > 0.0) {
        return None;
    }
    Some(elapsed_secs * (total - done) as f64 / done as f64)
}

fn format_eta(seconds: f64) -> String {
    let whole = seconds.round().max(1.0) as u64;
    let hours = whole / 3600;
    let mins = (whole % 3600) / 60;
    let secs = whole % 60;
    if hours > 0 {
        if mins == 0 {
            format!("{hours} 小时")
        } else {
            format!("{hours} 小时 {mins} 分")
        }
    } else if mins > 0 {
        if secs == 0 {
            format!("{mins} 分")
        } else {
            format!("{mins} 分 {secs} 秒")
        }
    } else {
        format!("{secs} 秒")
    }
}

fn with_remaining(head: &str, elapsed_secs: f64, done: u64, total: u64) -> String {
    match eta_seconds(elapsed_secs, done, total) {
        Some(seconds) if seconds < 1.0 => format!("{head}, 剩余不到 1 秒..."),
        Some(seconds) => format!("{head}, 剩余 {}...", format_eta(seconds)),
        None => format!("{head}..."),
    }
}

fn progress_frame(text: &str) -> Option<u64> {
    let rest = text.trim().strip_prefix("frame=")?.trim();
    if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn is_progress_noise(text: &str) -> bool {
    let text = text.trim();
    progress_frame(text).is_some()
        || text.starts_with("fps=")
        || text.starts_with("stream_")
        || text.starts_with("bitrate=")
        || text.starts_with("total_size=")
        || text.starts_with("out_time")
        || text.starts_with("dup_frames=")
        || text.starts_with("drop_frames=")
        || text.starts_with("speed=")
        || text == "progress=continue"
        || text == "progress=end"
}

struct PictureClock {
    start: Instant,
    total: u64,
    done: u64,
    last_sent: Instant,
}

impl PictureClock {
    fn new(total: u64) -> Self {
        let now = Instant::now();
        Self {
            start: now,
            total,
            done: 0,
            last_sent: now - Duration::from_secs(1),
        }
    }
}

fn report_encoded(
    tx: &async_channel::Sender<ExportMsg>,
    clock: &Mutex<PictureClock>,
    base: u64,
    pictures: u64,
    frame: u64,
    segment_no: usize,
    segments: usize,
    label: Option<&str>,
    force: bool,
) {
    let Ok(mut clock) = clock.lock() else {
        return;
    };
    let done = base.saturating_add(frame.min(pictures));
    if done > clock.done {
        clock.done = done.min(clock.total);
    } else if !force {
        return;
    }
    if !force && clock.last_sent.elapsed() < Duration::from_millis(200) {
        return;
    }
    clock.last_sent = Instant::now();
    let head = match label {
        Some(label) => format!("编码画面 {segment_no}/{segments} ({label})"),
        None => format!("编码画面 {segment_no}/{segments}"),
    };
    let line = with_remaining(
        &head,
        clock.start.elapsed().as_secs_f64(),
        clock.done,
        clock.total,
    );
    let _ = tx.send_blocking(ExportMsg::Progress(line));
}

fn ffmpeg_with_stdin<W, F>(
    args: &[std::ffi::OsString],
    step: &str,
    on_frame: F,
    write: W,
) -> Result<(), String>
where
    W: FnOnce(&mut ChildStdin) -> Result<(), String>,
    F: Fn(u64) + Send + 'static,
{
    let mut cmd = Command::new(ffmpeg_path());
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|e| {
        crate::error::Error::FfmpegSpawn {
            step: step.to_string(),
            source: e,
        }
        .to_string()
    })?;
    let stderr = child.stderr.take();
    let tail = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let reader_tail = Arc::clone(&tail);
    let reader = stderr.map(move |stderr| {
        let tail = reader_tail;
        std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stderr);
            let mut buf = Vec::new();
            for byte in reader.by_ref().bytes() {
                let Ok(b) = byte else { break };
                if b != b'\n' && b != b'\r' {
                    buf.push(b);
                    continue;
                }
                if buf.is_empty() {
                    continue;
                }
                let text = String::from_utf8_lossy(&buf).trim().to_string();
                buf.clear();
                if text.is_empty() {
                    continue;
                }
                if let Some(frame) = progress_frame(&text) {
                    on_frame(frame);
                    continue;
                }
                if is_progress_noise(&text) {
                    continue;
                }
                if let Ok(mut guard) = tail.lock() {
                    push_log_tail(&mut guard, &text);
                }
            }
        })
    });
    let write_result = (|| {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg stdin 不可写".to_string())?;
        write(&mut stdin)?;
        stdin.flush().map_err(|e| format!("刷新帧数据失败: {e}"))?;
        Ok(())
    })();
    drop(child.stdin.take());
    let status = child.wait().map_err(|e| format!("等待进程结束失败: {e}"))?;
    if let Some(handle) = reader {
        let _ = handle.join();
    }
    let detail = tail
        .lock()
        .map(|t| t.trim().to_string())
        .unwrap_or_default();
    if let Err(err) = write_result {
        if detail.is_empty() {
            return Err(err);
        }
        return Err(format!("{err}\n{detail}"));
    }
    if !status.success() {
        let detail = if detail.is_empty() {
            format!("退出码 {:?}", status.code())
        } else {
            format!("退出码 {:?}:\n{detail}", status.code())
        };
        return Err(crate::error::Error::Ffmpeg {
            step: step.to_string(),
            detail,
        }
        .to_string());
    }
    Ok(())
}

fn concat_segments(
    list: &Path,
    out_path: &Path,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    let args = vec![
        os("-y"),
        os("-f"),
        os("concat"),
        os("-safe"),
        os("0"),
        os("-i"),
        os_path(list),
        os("-c"),
        os("copy"),
        os_path(out_path),
    ];
    run_ffmpeg(&args, "拼接画面", tx)
}

fn write_run_frames(
    painter: &mut FramePainter<'_>,
    timeline: &Timeline,
    run: &FrameRun,
    base: u64,
    fps: u32,
    dynamic: bool,
    repeat_still: bool,
    stdin: &mut ChildStdin,
) -> Result<(), String> {
    if dynamic {
        for index in 0..run.frames {
            painter.fill_at(timeline, run, frame_time(base + index, fps))?;
            stdin
                .write_all(&painter.frame)
                .map_err(|e| format!("写入帧失败: {e}"))?;
        }
    } else {
        painter.fill_still(&run.gid)?;
        // 有 tpad 时只送一帧, 滤镜克隆其余帧. 没有 tpad 时在这里重复送, 编码器仍看到 N 帧.
        let copies = if repeat_still { run.frames.max(1) } else { 1 };
        for _ in 0..copies {
            stdin
                .write_all(&painter.frame)
                .map_err(|e| format!("写入帧失败: {e}"))?;
        }
    }
    Ok(())
}

/// 静止段送一帧再展开, 转场段逐帧. 硬件整段失败时改回同编码的软件编码器.
/// 缺图不改路. 两条路都失败时, 调用方再改走按帧编码.
fn encode_held(
    pool: &[MaterialItem],
    timeline: &Timeline,
    runs: &[FrameRun],
    opts: &ExportOptions,
    out_path: &Path,
    work: &Path,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    let (encoder, limit_note) =
        pick_encoder_for(opts.codec, even_dim(opts.width), even_dim(opts.height));
    if let Some(note) = limit_note {
        let _ = tx.send_blocking(ExportMsg::Progress(note));
    }
    if encoder.is_hardware() {
        match encode_held_hw(pool, timeline, runs, opts, encoder, out_path, work, tx) {
            Ok(()) => return Ok(()),
            Err(err) if err.contains("缺少图片") => return Err(err),
            Err(err) => {
                let _ = tx.send_blocking(ExportMsg::Progress(format!(
                    "硬件编码失败, 改用 {}: {}",
                    VideoEncoder::Software.ffmpeg_name(opts.codec),
                    error_brief(&err)
                )));
            }
        }
    }
    encode_held_software(pool, timeline, runs, opts, out_path, work, tx)
}

fn encode_held_hw(
    pool: &[MaterialItem],
    timeline: &Timeline,
    runs: &[FrameRun],
    opts: &ExportOptions,
    encoder: VideoEncoder,
    out_path: &Path,
    work: &Path,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    let fps = opts.fps.max(1);
    let w = even_dim(opts.width);
    let h = even_dim(opts.height);
    let label = encoder.label(opts.codec);
    let total_pictures: u64 = runs.iter().map(|run| segment_pictures(run.frames)).sum();
    let clock = Arc::new(Mutex::new(PictureClock::new(total_pictures)));
    let mut painter = FramePainter::new(pool, w, h, Some(encoder.stored_yuv()), opts.fade_bg_rgb);
    let mut script = String::from("ffconcat version 1.0\n");
    let mut cursor = 0u64;
    let mut encoded = 0u64;
    for (i, run) in runs.iter().enumerate() {
        let seg = work.join(format!("s{i:05}.mp4"));
        let dynamic = run.fade.is_some();
        let pad = !dynamic && run.frames > 1 && tpad_available();
        let args = held_hw_segment_args(
            opts.codec, encoder, fps, w, h, run.frames, dynamic, pad, opts.crf, &seg,
        );
        let base = cursor;
        let pictures = segment_pictures(run.frames);
        let encoded_base = encoded;
        let segment_no = i + 1;
        let segments = runs.len();
        let watch = {
            let tx = tx.clone();
            let clock = Arc::clone(&clock);
            move |frame: u64| {
                report_encoded(
                    &tx,
                    &clock,
                    encoded_base,
                    pictures,
                    frame,
                    segment_no,
                    segments,
                    Some(label),
                    false,
                );
            }
        };
        ffmpeg_with_stdin(&args, "按页编码", watch, |stdin| {
            write_run_frames(
                &mut painter,
                timeline,
                run,
                base,
                fps,
                dynamic,
                !dynamic && !pad,
                stdin,
            )
        })?;
        report_encoded(
            tx,
            &clock,
            encoded_base,
            pictures,
            pictures,
            segment_no,
            segments,
            Some(label),
            true,
        );
        script.push_str(&format!("file '{}'\n", ffconcat_path(&seg)));
        cursor += run.frames;
        encoded += pictures;
    }
    let list = work.join("segments.txt");
    std::fs::write(&list, script).map_err(|e| format!("写出拼接列表失败: {e}"))?;
    concat_segments(&list, out_path, tx)
}

fn encode_held_software(
    pool: &[MaterialItem],
    timeline: &Timeline,
    runs: &[FrameRun],
    opts: &ExportOptions,
    out_path: &Path,
    work: &Path,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    let fps = opts.fps.max(1);
    let w = even_dim(opts.width);
    let h = even_dim(opts.height);
    let total_pictures: u64 = runs.iter().map(|run| segment_pictures(run.frames)).sum();
    let clock = Arc::new(Mutex::new(PictureClock::new(total_pictures)));
    let mut painter = FramePainter::new(pool, w, h, Some(Yuv420::I420), opts.fade_bg_rgb);
    let mut script = String::from("ffconcat version 1.0\n");
    let mut cursor = 0u64;
    let mut encoded = 0u64;
    for (i, run) in runs.iter().enumerate() {
        let seg = work.join(format!("s{i:05}.mp4"));
        let dynamic = run.fade.is_some();
        let pad = !dynamic && run.frames > 1 && tpad_available();
        let preset = match opts.codec {
            VideoCodec::Av1 => "6",
            VideoCodec::Avc | VideoCodec::Hevc => "medium",
        };
        let args = held_segment_args(
            opts.codec, fps, w, h, run.frames, dynamic, pad, opts.crf, preset, &seg,
        );
        let base = cursor;
        let pictures = segment_pictures(run.frames);
        let encoded_base = encoded;
        let segment_no = i + 1;
        let segments = runs.len();
        let watch = {
            let tx = tx.clone();
            let clock = Arc::clone(&clock);
            move |frame: u64| {
                report_encoded(
                    &tx,
                    &clock,
                    encoded_base,
                    pictures,
                    frame,
                    segment_no,
                    segments,
                    None,
                    false,
                );
            }
        };
        ffmpeg_with_stdin(&args, "按页编码", watch, |stdin| {
            write_run_frames(
                &mut painter,
                timeline,
                run,
                base,
                fps,
                dynamic,
                !dynamic && !pad,
                stdin,
            )
        })?;
        report_encoded(
            tx,
            &clock,
            encoded_base,
            pictures,
            pictures,
            segment_no,
            segments,
            None,
            true,
        );
        script.push_str(&format!("file '{}'\n", ffconcat_path(&seg)));
        cursor += run.frames;
        encoded += pictures;
    }
    let list = work.join("segments.txt");
    std::fs::write(&list, script).map_err(|e| format!("写出拼接列表失败: {e}"))?;
    concat_segments(&list, out_path, tx)
}

fn encode_cfr(
    pool: &[MaterialItem],
    timeline: &Timeline,
    runs: &[FrameRun],
    total_frames: u64,
    opts: &ExportOptions,
    out_path: &Path,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<(), String> {
    let _ = tx.send_blocking(ExportMsg::Progress("检测本机视频编码器...".to_string()));
    let (encoder, limit_note) =
        pick_encoder_for(opts.codec, even_dim(opts.width), even_dim(opts.height));
    if let Some(note) = limit_note {
        let _ = tx.send_blocking(ExportMsg::Progress(note));
    }
    let _ = tx.send_blocking(ExportMsg::Progress(format!(
        "编码 {} 帧 ({}, {}), {} 页切点...",
        total_frames,
        opts.codec.label(),
        encoder.label(opts.codec),
        runs.len()
    )));
    match encode_raw_video(
        pool,
        timeline,
        runs,
        total_frames,
        opts,
        encoder,
        out_path,
        tx,
    ) {
        Ok(()) => Ok(()),
        Err(err) if err.retryable && encoder.is_hardware() => {
            let software = VideoEncoder::Software;
            let _ = tx.send_blocking(ExportMsg::Progress(format!(
                "硬件编码失败, 改用 {}: {}",
                software.ffmpeg_name(opts.codec),
                error_brief(&err.message)
            )));
            encode_raw_video(
                pool,
                timeline,
                runs,
                total_frames,
                opts,
                software,
                out_path,
                tx,
            )
            .map_err(|err| err.message)
        }
        Err(err) => Err(err.message),
    }
}

/// 静止页如果被存成「每帧一份关键帧」, 平均会远高于 0.25 bit/像素.
/// 只写进进度, 不因此失败: 运动很多或 crf 极低时也可能偏高.
fn bloated_export_note(path: &Path, frames: u64, width: u32, height: u32) -> Option<String> {
    if frames < 30 || width < 2 || height < 2 {
        return None;
    }
    let bytes = std::fs::metadata(path).ok()?.len();
    if bytes == 0 {
        return None;
    }
    let bpp = (bytes as f64) * 8.0 / (frames as f64) / f64::from(width) / f64::from(height);
    if bpp < 0.25 {
        return None;
    }
    let mb = bytes as f64 / (1024.0 * 1024.0);
    Some(format!(
        "画面体积异常 ({mb:.0} MB, 约 {bpp:.2} bit/像素/帧). 静止页应当几乎只占一个关键帧."
    ))
}

fn run_export(
    timeline: &Timeline,
    pool: &[MaterialItem],
    opts: &ExportOptions,
    tx: &async_channel::Sender<ExportMsg>,
) -> Result<PathBuf, String> {
    let work = WorkDir::new()
        .map_err(|e| crate::error::Error::export(format!("创建临时目录失败: {e}")).to_string())?;
    let fps = opts.fps.max(1);
    let _ = tx.send_blocking(ExportMsg::Progress("按帧对齐时间轴...".to_string()));
    let runs = build_frame_runs(timeline, fps);
    let total_frames: u64 = runs.iter().map(|r| r.frames).sum();
    if runs.is_empty() || total_frames == 0 {
        return Err(crate::error::Error::export("时间轴为空, 无法导出").to_string());
    }

    let silent_video = work.path().join("silent.mp4");
    if concat_demuxer_available() {
        let stills = runs.iter().filter(|r| r.fade.is_none()).count();
        let _ = tx.send_blocking(ExportMsg::Progress(format!(
            "按页编码 {} 段 (其中 {} 段静止页只送一帧, 再展开成这一页的帧数), 共 {} 帧...",
            runs.len(),
            stills,
            total_frames
        )));
        if let Err(err) = encode_held(pool, timeline, &runs, opts, &silent_video, work.path(), tx) {
            let missing = err.contains("缺少图片");
            if missing {
                return Err(err);
            }
            let _ = tx.send_blocking(ExportMsg::Progress(format!(
                "按页编码失败, 改按帧编码: {err}"
            )));
            encode_cfr(pool, timeline, &runs, total_frames, opts, &silent_video, tx)?;
        }
    } else {
        encode_cfr(pool, timeline, &runs, total_frames, opts, &silent_video, tx)?;
    }

    let video_dur = frames_to_seconds(total_frames, fps);
    let _ = tx.send_blocking(ExportMsg::Progress("合成音频...".to_string()));
    let audio_out = work
        .path()
        .join(format!("audio.{}", opts.container.audio_ext()));
    build_audio(
        &timeline.audio_clips,
        video_dur,
        &audio_out,
        opts.container.audio_codec(),
        tx,
    )?;

    let _ = tx.send_blocking(ExportMsg::Progress("合并音视频...".to_string()));
    if let Some(parent) = opts.out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    mux_final(&silent_video, &audio_out, &opts.out_path, video_dur, tx)?;
    if let Some(note) = bloated_export_note(
        &opts.out_path,
        total_frames,
        even_dim(opts.width),
        even_dim(opts.height),
    ) {
        let _ = tx.send_blocking(ExportMsg::Progress(note));
    }

    Ok(opts.out_path.clone())
}

/// 后台线程跑导出, 通过 channel 回传进度/结果.
pub fn export_async(
    timeline: Timeline,
    pool: Vec<MaterialItem>,
    opts: ExportOptions,
) -> async_channel::Receiver<ExportMsg> {
    let (tx, rx) = async_channel::unbounded();
    std::thread::spawn(move || {
        let _busy = ui_kit::BusyGuard::enter();
        let result = run_export(&timeline, &pool, &opts, &tx);
        let _ = tx.send_blocking(ExportMsg::Done(result));
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::VideoClip;
    use std::io::Write;
    use std::process::{Command, Stdio};
    use uuid::Uuid;

    fn clip(gid: &str, start: f64, end: f64) -> VideoClip {
        VideoClip {
            id: Uuid::nil(),
            group_id: gid.into(),
            start,
            end,
        }
    }

    fn fade(kind: FadeKind, start: f64, end: f64) -> crate::model::FadeSpan {
        crate::model::FadeSpan {
            id: Uuid::new_v4(),
            start,
            end,
            kind,
            keep_bg: false,
        }
    }

    fn occupancy(runs: &[FrameRun]) -> Vec<(String, u64, bool)> {
        runs.iter()
            .map(|r| (r.gid.clone(), r.frames, r.fade.is_some()))
            .collect()
    }

    fn arg_text(args: &[std::ffi::OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn error_brief_keeps_the_last_real_line() {
        let err = "ffmpeg 执行失败 (按页编码):\n退出码 Some(-40):\n[h264_qsv] Selected ratecontrol mode is unsupported\n";
        assert_eq!(
            error_brief(err),
            "[h264_qsv] Selected ratecontrol mode is unsupported"
        );
        assert_eq!(error_brief("   \n"), "");
    }

    #[test]
    fn still_pad_clones_every_frame_but_the_first() {
        assert_eq!(segment_pictures(17), 17);
        assert_eq!(segment_pictures(0), 1);
        assert_eq!(still_gop(60), 1800);
        assert_eq!(still_gop(1), 30);
        assert_eq!(still_pad_filter(17), "tpad=stop_mode=clone:stop=16");
    }

    #[test]
    fn software_still_is_constant_rate_with_a_long_gop() {
        let args = held_segment_args(
            VideoCodec::Avc,
            60,
            1280,
            720,
            600,
            false,
            true,
            14,
            "medium",
            Path::new("a.mp4"),
        );
        let text = arg_text(&args);
        assert!(text.windows(2).any(|pair| pair == ["-framerate", "60"]));
        assert!(text.windows(2).any(|pair| pair == ["-frames:v", "600"]));
        assert!(text
            .windows(2)
            .any(|pair| pair == ["-vf", "tpad=stop_mode=clone:stop=599"]));
        assert!(text.windows(2).any(|pair| pair == ["-g", "1800"]));
        assert!(text.windows(2).any(|pair| pair == ["-sc_threshold", "0"]));
        assert!(text.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
        assert!(!text.iter().any(|arg| arg.contains('/')));

        let bare = held_segment_args(
            VideoCodec::Avc,
            60,
            1280,
            720,
            600,
            false,
            false,
            14,
            "medium",
            Path::new("a.mp4"),
        );
        let bare_text = arg_text(&bare);
        assert!(bare_text
            .windows(2)
            .any(|pair| pair == ["-frames:v", "600"]));
        assert!(!bare_text
            .iter()
            .any(|arg| arg == "-vf" || arg.starts_with("tpad=")));

        let hevc = held_segment_args(
            VideoCodec::Hevc,
            30,
            64,
            64,
            90,
            false,
            true,
            28,
            "ultrafast",
            Path::new("b.mp4"),
        );
        let hevc_text = arg_text(&hevc);
        assert!(hevc_text.iter().any(|arg| arg.contains("scenecut=0")));
        assert!(hevc_text.windows(2).any(|pair| pair == ["-g", "900"]));
        assert!(hevc_text
            .windows(2)
            .any(|pair| pair == ["-preset", "ultrafast"]));

        let av1 = held_segment_args(
            VideoCodec::Av1,
            30,
            64,
            64,
            90,
            false,
            false,
            32,
            "8",
            Path::new("c.mp4"),
        );
        let av1_text = arg_text(&av1);
        assert!(av1_text.iter().any(|arg| arg == "keyint=900:scd=0"));

        let fade = held_segment_args(
            VideoCodec::Avc,
            60,
            64,
            64,
            30,
            true,
            true,
            18,
            "medium",
            Path::new("d.mp4"),
        );
        let fade_text = arg_text(&fade);
        assert!(fade_text.windows(2).any(|pair| pair == ["-frames:v", "30"]));
        assert!(!fade_text.iter().any(|arg| arg.starts_with("tpad=")));
    }

    #[test]
    fn hardware_still_pads_inside_ffmpeg_and_keeps_a_long_gop() {
        let args = held_hw_segment_args(
            VideoCodec::Hevc,
            VideoEncoder::Qsv,
            60,
            1280,
            720,
            600,
            false,
            true,
            18,
            Path::new("a.mp4"),
        );
        let text = arg_text(&args);
        assert!(text.windows(2).any(|pair| pair == ["-framerate", "60"]));
        assert!(text.windows(2).any(|pair| pair == ["-frames:v", "600"]));
        assert!(text
            .windows(2)
            .any(|pair| pair == ["-vf", "tpad=stop_mode=clone:stop=599"]));
        assert!(text.windows(2).any(|pair| pair == ["-c:v", "hevc_qsv"]));
        assert!(text.windows(2).any(|pair| pair == ["-pix_fmt", "nv12"]));
        assert!(text.windows(2).any(|pair| pair == ["-bf", "0"]));
        assert!(text.windows(2).any(|pair| pair == ["-g", "1800"]));
        assert!(text
            .windows(2)
            .any(|pair| pair == ["-video_track_timescale", "60"]));
        assert!(!text.iter().any(|arg| arg.contains('/')));

        let transition = held_hw_segment_args(
            VideoCodec::Avc,
            VideoEncoder::Qsv,
            60,
            640,
            360,
            30,
            true,
            true,
            18,
            Path::new("b.mp4"),
        );
        let transition_text = arg_text(&transition);
        assert!(transition_text
            .windows(2)
            .any(|pair| pair == ["-frames:v", "30"]));
        assert!(transition_text
            .windows(2)
            .any(|pair| pair == ["-c:v", "h264_qsv"]));
        assert!(!transition_text.iter().any(|arg| arg.starts_with("tpad=")));

        let mf = held_hw_segment_args(
            VideoCodec::Avc,
            VideoEncoder::MediaFoundation,
            30,
            640,
            360,
            10,
            false,
            true,
            18,
            Path::new("c.mp4"),
        );
        let mf_text = arg_text(&mf);
        assert!(mf_text.windows(2).any(|pair| pair == ["-c:v", "h264_mf"]));
        assert!(mf_text.windows(2).any(|pair| pair == ["-frames:v", "10"]));
        assert!(mf_text.iter().any(|arg| arg.starts_with("tpad=")));
        assert!(!mf_text.windows(2).any(|pair| pair == ["-bf", "0"]));
        assert!(!mf_text.iter().any(|arg| arg == "-g"));
    }

    #[test]
    fn bloated_note_flags_an_all_intra_sized_file() {
        let path = std::env::temp_dir().join(format!("sv_bloat_{}.bin", Uuid::new_v4().simple()));
        // 64x64, 300 帧, 0.5 bit/像素.
        std::fs::write(&path, vec![0u8; 76_800]).unwrap();
        assert!(bloated_export_note(&path, 300, 64, 64).is_some());
        std::fs::write(&path, vec![0u8; 1_000]).unwrap();
        assert!(bloated_export_note(&path, 300, 64, 64).is_none());
        assert!(bloated_export_note(&path, 10, 64, 64).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encode_eta_scales_with_pictures_left() {
        assert_eq!(eta_seconds(20.0, 10, 40), Some(60.0));
        assert_eq!(eta_seconds(1.0, 0, 10), None);
        assert_eq!(eta_seconds(5.0, 10, 10), None);
        assert_eq!(format_eta(5.2), "5 秒");
        assert_eq!(format_eta(65.0), "1 分 5 秒");
        assert_eq!(format_eta(60.0), "1 分");
        assert_eq!(format_eta(90.0), "1 分 30 秒");
        assert_eq!(format_eta(3720.0), "1 小时 2 分");
        assert_eq!(format_eta(3600.0), "1 小时");
        assert_eq!(
            with_remaining("编码画面 1/4", 20.0, 10, 40),
            "编码画面 1/4, 剩余 1 分..."
        );
        assert_eq!(
            with_remaining("编码画面 1/4", 0.2, 1, 4),
            "编码画面 1/4, 剩余不到 1 秒..."
        );
        assert_eq!(with_remaining("编码画面 1/4", 0.0, 0, 4), "编码画面 1/4...");
        assert_eq!(progress_frame("frame=12"), Some(12));
        assert_eq!(progress_frame("frame=  3"), Some(3));
        assert_eq!(progress_frame("bitrate=1"), None);
    }

    fn flat_yuv(y: u8) -> Vec<u8> {
        let mut yuv = vec![y; 64 * 64];
        yuv.extend(std::iter::repeat(128u8).take(64 * 64 / 2));
        yuv
    }

    fn encode_still_page(
        codec: VideoCodec,
        frames: u64,
        y: u8,
        pad: bool,
        path: &Path,
    ) -> Result<(), String> {
        let preset = match codec {
            VideoCodec::Av1 => "12",
            VideoCodec::Avc | VideoCodec::Hevc => "ultrafast",
        };
        let args = held_segment_args(codec, 30, 64, 64, frames, false, pad, 32, preset, path);
        let yuv = flat_yuv(y);
        let copies = if pad || frames <= 1 { 1 } else { frames };
        ffmpeg_with_stdin(
            &args,
            "测试静止页",
            |_| {},
            |stdin| {
                for _ in 0..copies {
                    stdin
                        .write_all(&yuv)
                        .map_err(|e| format!("写入帧失败: {e}"))?;
                }
                Ok(())
            },
        )
    }

    fn run_ff_ok(head: &[&str], tail: &[&std::ffi::OsStr]) -> bool {
        let mut cmd = Command::new(ffmpeg_path());
        cmd.args(head)
            .args(tail)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.status().map(|status| status.success()).unwrap_or(false)
    }

    fn decode_all_frames(path: &Path) -> Vec<u8> {
        let mut cmd = Command::new(ffmpeg_path());
        cmd.args(["-hide_banner", "-loglevel", "error", "-i"])
            .arg(path)
            .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let output = cmd.output().expect("decode");
        assert!(output.status.success(), "decode failed");
        let frame = 64 * 64 * 3 / 2;
        let n = output.stdout.len() - output.stdout.len() % frame;
        output.stdout[..n].to_vec()
    }

    #[test]
    fn still_pages_stay_small_and_do_not_drift() {
        if !ffmpeg_available() {
            eprintln!("skip: ffmpeg missing");
            return;
        }
        // 3 页 x 5 秒 @ 30 fps. 体积必须远小于「每帧一份关键帧」.
        let pages = [(16u8, 150u64), (96, 150), (200, 150)];
        let total: u64 = pages.iter().map(|(_, frames)| *frames).sum();
        let modes = [
            ("avc-pad", VideoCodec::Avc, true),
            ("avc-repeat", VideoCodec::Avc, false),
            ("hevc-pad", VideoCodec::Hevc, true),
        ];
        for (name, codec, pad) in modes {
            if pad && !tpad_available() {
                eprintln!("skip: {name} needs tpad");
                continue;
            }
            let dir =
                std::env::temp_dir().join(format!("sv_still_{name}_{}", Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            let one = dir.join("one.mp4");
            if let Err(err) = encode_still_page(codec, 1, pages[0].0, false, &one) {
                let _ = std::fs::remove_dir_all(&dir);
                if codec == VideoCodec::Avc {
                    panic!("{name}: {err}");
                }
                eprintln!("skip: {name} encoder unavailable: {err}");
                continue;
            }
            let one_len = std::fs::metadata(&one).unwrap().len().max(1);
            let mut files = Vec::new();
            let mut failed = None;
            for (i, (y, frames)) in pages.iter().enumerate() {
                let seg = dir.join(format!("s{i}.mp4"));
                if let Err(err) = encode_still_page(codec, *frames, *y, pad, &seg) {
                    failed = Some(err);
                    break;
                }
                files.push(seg);
            }
            if let Some(err) = failed {
                let _ = std::fs::remove_dir_all(&dir);
                if codec == VideoCodec::Avc {
                    panic!("{name}: {err}");
                }
                eprintln!("skip: {name} encode failed: {err}");
                continue;
            }
            let list = dir.join("list.txt");
            let mut script = String::from("ffconcat version 1.0\n");
            for file in &files {
                script.push_str(&format!("file '{}'\n", ffconcat_path(file)));
            }
            std::fs::write(&list, script).unwrap();
            let joined = dir.join("joined.mp4");
            assert!(
                run_ff_ok(
                    &[
                        "-y",
                        "-hide_banner",
                        "-loglevel",
                        "error",
                        "-f",
                        "concat",
                        "-safe",
                        "0",
                        "-i"
                    ],
                    &[
                        list.as_os_str(),
                        std::ffi::OsStr::new("-c"),
                        std::ffi::OsStr::new("copy"),
                        joined.as_os_str()
                    ],
                ),
                "{name} concat"
            );
            let joined_len = std::fs::metadata(&joined).unwrap().len();
            assert!(
                joined_len
                    < one_len
                        .saturating_mul(pages.len() as u64)
                        .saturating_mul(12),
                "{name} joined {joined_len} vs one keyframe {one_len}"
            );
            assert!(
                joined_len.saturating_mul(4) < one_len.saturating_mul(total),
                "{name} looks like a repeated keyframe: joined {joined_len}, one {one_len}, frames {total}"
            );
            let raw = decode_all_frames(&joined);
            let frame = 64 * 64 * 3 / 2;
            assert_eq!(raw.len() / frame, total as usize, "{name} frame count");
            let mut cursor = 0usize;
            for (i, (y, frames)) in pages.iter().enumerate() {
                let at = cursor * frame;
                let got = raw[at];
                assert!(got.abs_diff(*y) <= 8, "{name} cut {i} Y {got} want {y}");
                let last = (cursor + *frames as usize - 1) * frame;
                let got_last = raw[last];
                assert!(
                    got_last.abs_diff(*y) <= 8,
                    "{name} cut {i} last Y {got_last} want {y}"
                );
                cursor += *frames as usize;
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn each_page_snaps_its_own_endpoints() {
        let mut tl = Timeline::new();
        tl.video_clips = vec![
            clip("a", 0.0, 1.016666),
            clip("b", 1.016666, 2.0),
            clip("c", 2.0, 3.7),
        ];
        let fps = 30;
        let runs = build_frame_runs(&tl, fps);
        let total: u64 = runs.iter().map(|r| r.frames).sum();
        assert_eq!(total, frame_at_or_after(3.7, fps));
        assert!(runs.iter().all(|r| r.frames > 0));

        let a_frames: u64 = runs.iter().filter(|r| r.gid == "a").map(|r| r.frames).sum();
        let b_frames: u64 = runs.iter().filter(|r| r.gid == "b").map(|r| r.frames).sum();
        assert_eq!(a_frames, frame_at_or_after(1.016666, fps));
        assert_eq!(
            b_frames,
            frame_at_or_after(2.0, fps) - frame_at_or_after(1.016666, fps)
        );
        assert_eq!(
            occupancy(&runs)
                .into_iter()
                .map(|(g, _, _)| g)
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn duration_rounding_is_not_used() {
        let mut tl = Timeline::new();
        let fps = 30u32;
        let n = 400usize;
        let mut t = 0.0;
        for i in 0..n {
            let dur = 3.0 + ((i % 7) as f64) * 0.017;
            tl.video_clips.push(clip(&format!("g{i}"), t, t + dur));
            t += dur;
        }
        let runs = build_frame_runs(&tl, fps);
        let total: u64 = runs.iter().map(|r| r.frames).sum();
        assert_eq!(total, frame_at_or_after(t, fps));
        let duration_sum: u64 = tl
            .video_clips
            .iter()
            .map(|c| ((c.end - c.start) * fps as f64).round() as u64)
            .sum();
        assert_ne!(duration_sum, total);
        for c in &tl.video_clips {
            let got: u64 = runs
                .iter()
                .filter(|r| r.gid == c.group_id)
                .map(|r| r.frames)
                .sum();
            assert_eq!(
                got,
                frame_at_or_after(c.end, fps).saturating_sub(frame_at_or_after(c.start, fps))
            );
        }
    }

    #[test]
    fn fade_overlay_matches_preview_formula() {
        let mut tl = Timeline::new();
        tl.video_clips = vec![clip("a", 0.0, 10.0)];
        tl.fades.push(fade(FadeKind::In, 0.0, 2.0));
        let (alpha0, bg0) = fade_overlay_at(&tl, 0.0, [1, 2, 3]).unwrap();
        assert!((alpha0 - 1.0).abs() < 1e-5);
        assert_eq!(bg0, [0, 0, 0]);
        let (alpha1, _) = fade_overlay_at(&tl, 1.0, [1, 2, 3]).unwrap();
        assert!((alpha1 - 0.5).abs() < 1e-5);
        assert!(fade_overlay_at(&tl, 2.0, [1, 2, 3]).is_none());
        tl.fades[0].keep_bg = true;
        let (_, bg) = fade_overlay_at(&tl, 0.5, [9, 8, 7]).unwrap();
        assert_eq!(bg, [9, 8, 7]);
    }

    #[test]
    fn wipe_overlay_is_not_a_color_fade() {
        let mut tl = Timeline::new();
        tl.video_clips = vec![clip("a", 0.0, 5.0), clip("b", 5.0, 10.0)];
        tl.fades.push(fade(FadeKind::WipeLtr, 5.0, 6.0));
        assert!(fade_overlay_at(&tl, 5.5, [1, 2, 3]).is_none());
        let (prev, next, p) = tl.wipe_at(5.5).unwrap();
        assert_eq!(prev, "a");
        assert_eq!(next, "b");
        assert!((p - 0.5).abs() < 1e-9);
    }

    #[test]
    fn apply_wipe_copies_left_from_next() {
        // 2x1 RGBA: prev = red, next = blue; p=0.5 → left blue, right red.
        let prev = vec![255, 0, 0, 255, 255, 0, 0, 255];
        let next = vec![0, 0, 255, 255, 0, 0, 255, 255];
        let mut dst = vec![0u8; 8];
        apply_wipe(&prev, &next, &mut dst, 0.5, 2);
        assert_eq!(&dst[..4], &[0, 0, 255, 255]);
        assert_eq!(&dst[4..], &[255, 0, 0, 255]);
        apply_wipe(&prev, &next, &mut dst, 0.0, 2);
        assert_eq!(dst, prev);
        apply_wipe(&prev, &next, &mut dst, 1.0, 2);
        assert_eq!(dst, next);
    }

    #[test]
    fn apply_dissolve_is_a_linear_mix() {
        let prev = vec![0, 0, 0, 255, 100, 0, 0, 255];
        let next = vec![100, 0, 0, 255, 0, 0, 0, 255];
        let mut dst = vec![0u8; 8];
        apply_dissolve(&prev, &next, &mut dst, 0.0);
        assert_eq!(dst, prev);
        apply_dissolve(&prev, &next, &mut dst, 1.0);
        assert_eq!(dst, next);
        apply_dissolve(&prev, &next, &mut dst, 0.5);
        assert_eq!(&dst[..4], &[50, 0, 0, 255]);
        assert_eq!(&dst[4..], &[50, 0, 0, 255]);

        let mut tl = Timeline::new();
        tl.video_clips = vec![clip("a", 0.0, 5.0), clip("b", 5.0, 10.0)];
        tl.fades.push(fade(FadeKind::Dissolve, 5.0, 6.0));
        assert!(fade_overlay_at(&tl, 5.5, [1, 2, 3]).is_none());
        let (prev_id, next_id, p, kind) = tl.page_blend_at(5.5).unwrap();
        assert_eq!((prev_id, next_id, kind), ("a", "b", FadeKind::Dissolve));
        assert!((p - 0.5).abs() < 1e-9);
    }

    #[test]
    fn fade_splits_a_page_without_shifting_neighbors() {
        let mut tl = Timeline::new();
        tl.video_clips = vec![clip("a", 0.0, 10.0)];
        tl.fades.push(fade(FadeKind::In, 0.0, 2.0));
        tl.fades.push(fade(FadeKind::Out, 8.0, 10.0));
        let fps = 30;
        let runs = build_frame_runs(&tl, fps);
        assert_eq!(runs.len(), 3);
        assert!(runs[0].fade.is_some());
        assert!(runs[1].fade.is_none());
        assert!(runs[2].fade.is_some());
        let total: u64 = runs.iter().map(|r| r.frames).sum();
        assert_eq!(total, frame_at_or_after(10.0, fps));
        assert_eq!(runs[0].frames, frame_at_or_after(2.0, fps));
        assert_eq!(
            runs[2].frames,
            frame_at_or_after(10.0, fps) - frame_at_or_after(8.0, fps)
        );
    }

    #[test]
    fn page_turn_is_not_before_preview_clock() {
        let cut = 1.016666;
        let fps = 30u32;
        let mut tl = Timeline::new();
        tl.video_clips = vec![clip("a", 0.0, cut), clip("b", cut, 2.0)];
        let runs = build_frame_runs(&tl, fps);
        let a_frames: u64 = runs.iter().filter(|r| r.gid == "a").map(|r| r.frames).sum();
        let rounded = (cut * fps as f64).round() as u64;
        assert!(a_frames >= rounded);
        assert!(frame_time(a_frames, fps) + 1e-9 >= cut);
        assert!(frame_time(a_frames.saturating_sub(1), fps) < cut);
        assert_eq!(
            tl.covering_clip(frame_time(a_frames.saturating_sub(1), fps))
                .map(|c| c.group_id.as_str()),
            Some("a")
        );
        assert_eq!(
            tl.covering_clip(frame_time(a_frames, fps))
                .map(|c| c.group_id.as_str()),
            Some("b")
        );
    }

    fn audio_clip(path: PathBuf, duration: f64, offset: f64) -> AudioClip {
        AudioClip {
            id: Uuid::new_v4(),
            path,
            label: "a".into(),
            duration,
            offset,
        }
    }

    #[test]
    fn audio_concat_filter_forces_each_clip_duration() {
        let clips = vec![
            audio_clip(PathBuf::from("a.m4a"), 5.0, 0.0),
            audio_clip(PathBuf::from("b.m4a"), 4.25, 1.5),
        ];
        let f = audio_concat_filter(&clips);
        assert!(f.contains("[0:a:0]atrim=start=0.000000000:duration=5.000000000"));
        assert!(f.contains("[1:a:0]atrim=start=1.500000000:duration=4.250000000"));
        assert!(f.contains("apad=whole_dur=5.000000000"));
        assert!(f.contains("apad=whole_dur=4.250000000"));
        assert!(f.contains("concat=n=2:v=0:a=1,apad[aout]"));
        assert!(!f.contains("-ss"));
        let one = audio_concat_filter(&[audio_clip(PathBuf::from("a.wav"), 10.0, 0.0)]);
        assert!(one.ends_with("[a0]apad[aout]"));
        assert!(!one.contains("concat="));
    }

    fn ffmpeg_available() -> bool {
        std::process::Command::new(ffmpeg_path())
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn write_beep_wav(path: &Path, sr: u32, duration: f64, beep: f64) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        let n = (duration * sr as f64).round() as u32;
        let beep_n = (beep * sr as f64).round() as u32;
        for i in 0..n {
            let s = if i < beep_n {
                (((i as f64) * 440.0 * 2.0 * std::f64::consts::PI / sr as f64).sin() * 20000.0)
                    as i16
            } else {
                0
            };
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
    }

    fn beep_onsets(path: &Path, sr: u32) -> Vec<f64> {
        let mut reader = hound::WavReader::open(path).unwrap();
        let ch = reader.spec().channels.max(1) as usize;
        let samples: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();
        let mut onsets = Vec::new();
        let mut prev_loud = false;
        let min_gap = (sr as usize) / 5;
        let mut last_onset: Option<usize> = None;
        for (i, frame) in samples.chunks(ch).enumerate() {
            let loud = frame.iter().any(|s| s.abs() > 800);
            if loud && !prev_loud {
                let far_enough = last_onset
                    .map(|j| i.saturating_sub(j) >= min_gap)
                    .unwrap_or(true);
                if far_enough {
                    onsets.push(i as f64 / sr as f64);
                    last_onset = Some(i);
                }
            }
            prev_loud = loud;
        }
        onsets
    }

    #[test]
    fn multi_clip_concat_keeps_timeline_boundaries() {
        if !ffmpeg_available() {
            eprintln!("skip: ffmpeg missing");
            return;
        }
        let dir = std::env::temp_dir().join(format!("sv_ac_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let sr = 8000u32;
        let clips_n = 4;
        let dur = 2.0;
        let mut clips = Vec::new();
        for i in 0..clips_n {
            let p = dir.join(format!("c{i}.wav"));
            write_beep_wav(&p, sr, dur, 0.08);
            clips.push(audio_clip(p, dur, 0.0));
        }
        let out = dir.join("out.wav");
        let (tx, _rx) = async_channel::unbounded();
        build_audio(&clips, dur * clips_n as f64, &out, "pcm_s16le", &tx).unwrap();
        let onsets = beep_onsets(&out, sr);
        assert_eq!(onsets.len(), clips_n, "onsets={onsets:?}");
        for (i, t) in onsets.iter().enumerate() {
            let exp = i as f64 * dur;
            assert!((t - exp).abs() < 0.005, "clip {i} onset {t} expected {exp}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn aac_multi_clip_concat_does_not_accumulate() {
        if !ffmpeg_available() {
            eprintln!("skip: ffmpeg missing");
            return;
        }
        let dir = std::env::temp_dir().join(format!("sv_aac_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let sr = 44100u32;
        let clips_n = 8;
        let dur = 1.0;
        let mut clips = Vec::new();
        for i in 0..clips_n {
            let wav = dir.join(format!("c{i}.wav"));
            let m4a = dir.join(format!("c{i}.m4a"));
            write_beep_wav(&wav, sr, dur, 0.08);
            let mut cmd = std::process::Command::new(ffmpeg_path());
            cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
                .arg(&wav)
                .args(["-c:a", "aac", "-b:a", "128k"])
                .arg(&m4a);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let status = cmd.status().unwrap();
            assert!(status.success());
            clips.push(audio_clip(m4a, dur, 0.0));
        }
        let out = dir.join("out.wav");
        let (tx, _rx) = async_channel::unbounded();
        build_audio(&clips, dur * clips_n as f64, &out, "pcm_s16le", &tx).unwrap();
        let onsets = beep_onsets(&out, sr);
        assert_eq!(onsets.len(), clips_n, "onsets={onsets:?}");
        for (i, t) in onsets.iter().enumerate() {
            let exp = i as f64 * dur;
            assert!(
                (t - exp).abs() < 0.02,
                "clip {i} onset {t} expected {exp} (accumulated drift)"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn split_clips_from_one_file_keep_offsets() {
        if !ffmpeg_available() {
            eprintln!("skip: ffmpeg missing");
            return;
        }
        let dir = std::env::temp_dir().join(format!("sv_as_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let sr = 8000u32;
        let src = dir.join("src.wav");
        // 8s, 蜂鸣出现在 0 / 2 / 4 / 6
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        {
            let mut w = hound::WavWriter::create(&src, spec).unwrap();
            let n = 8 * sr;
            for i in 0..n {
                let t = i as f64 / sr as f64;
                let local = t % 2.0;
                let s = if local < 0.08 {
                    ((t * 440.0 * 2.0 * std::f64::consts::PI).sin() * 20000.0) as i16
                } else {
                    0
                };
                w.write_sample(s).unwrap();
            }
            w.finalize().unwrap();
        }
        let clips: Vec<AudioClip> = (0..4)
            .map(|i| audio_clip(src.clone(), 2.0, i as f64 * 2.0))
            .collect();
        let out = dir.join("out.wav");
        let (tx, _rx) = async_channel::unbounded();
        build_audio(&clips, 8.0, &out, "pcm_s16le", &tx).unwrap();
        let onsets = beep_onsets(&out, sr);
        assert_eq!(onsets.len(), 4, "onsets={onsets:?}");
        for (i, t) in onsets.iter().enumerate() {
            let exp = i as f64 * 2.0;
            assert!((t - exp).abs() < 0.005, "clip {i} onset {t} expected {exp}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cdefgab_fixture() -> Option<PathBuf> {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()?
            .parent()?
            .parent()?
            .join("sync_cdefgab_test");
        p.is_dir().then_some(p)
    }

    fn rgb_dist(a: [u8; 3], b: [u8; 3]) -> i32 {
        let dr = a[0] as i32 - b[0] as i32;
        let dg = a[1] as i32 - b[1] as i32;
        let db = a[2] as i32 - b[2] as i32;
        dr * dr + dg * dg + db * db
    }

    fn goertzel_power(samples: &[i16], sr: f64, freq: f64) -> f64 {
        let n = samples.len() as f64;
        if n < 16.0 {
            return 0.0;
        }
        let k = (n * freq / sr).round();
        let w = 2.0 * std::f64::consts::PI * k / n;
        let coeff = 2.0 * w.cos();
        let mut s1 = 0.0;
        let mut s2 = 0.0;
        for x in samples {
            let s0 = f64::from(*x) + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        s1 * s1 + s2 * s2 - coeff * s1 * s2
    }

    fn run_ff(args: &[&str]) -> bool {
        let mut cmd = std::process::Command::new(ffmpeg_path());
        cmd.args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.status().map(|s| s.success()).unwrap_or(false)
    }

    #[test]
    fn cdefgab_fixture_export_stays_aligned() {
        if !ffmpeg_available() {
            eprintln!("skip: ffmpeg missing");
            return;
        }
        let Some(root) = cdefgab_fixture() else {
            eprintln!("skip: sync_cdefgab_test fixture missing");
            return;
        };
        let notes = ["C", "D", "E", "F", "G", "A", "B"];
        let hz = [261.626, 293.665, 329.628, 349.228, 392.0, 440.0, 493.883];
        let colors: [[u8; 3]; 7] = [
            [229, 57, 53],
            [251, 140, 0],
            [253, 216, 53],
            [67, 160, 71],
            [30, 136, 229],
            [142, 36, 170],
            [216, 27, 96],
        ];
        let dur = 4.017052;
        let mut pool = Vec::new();
        let mut tl = Timeline::new();
        for (i, n) in notes.iter().enumerate() {
            let png = root.join("pages").join(format!("{n}.png"));
            let m4a = root.join("audio").join(format!("{n}.m4a"));
            assert!(png.is_file(), "missing {}", png.display());
            assert!(m4a.is_file(), "missing {}", m4a.display());
            pool.push(MaterialItem {
                group_id: (*n).into(),
                label: (*n).into(),
                cache_path: png,
                width: 1280,
                height: 720,
            });
            let start = i as f64 * dur;
            tl.video_clips.push(clip(n, start, start + dur));
            tl.audio_clips.push(audio_clip(m4a, dur, 0.0));
        }
        let out = root.join("CDEFGAB.mp4");
        let opts = ExportOptions {
            container: Container::Mp4,
            codec: VideoCodec::Avc,
            width: 1280,
            height: 720,
            fps: 30,
            crf: 18,
            out_path: out.clone(),
            fade_bg_rgb: [255, 255, 255],
        };
        let rx = export_async(tl, pool, opts);
        loop {
            match rx.recv_blocking() {
                Ok(ExportMsg::Progress(s)) => eprintln!("  {s}"),
                Ok(ExportMsg::Done(Ok(p))) => {
                    eprintln!("exported {}", p.display());
                    break;
                }
                Ok(ExportMsg::Done(Err(e))) => panic!("export failed: {e}"),
                Err(_) => panic!("export channel closed"),
            }
        }
        assert!(out.is_file());

        let wav = root.join("CDEFGAB.wav");
        assert!(
            run_ff(&[
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                out.to_str().unwrap(),
                "-vn",
                "-ac",
                "1",
                "-ar",
                "44100",
                "-c:a",
                "pcm_s16le",
                wav.to_str().unwrap(),
            ]),
            "extract wav"
        );
        let mut reader = hound::WavReader::open(&wav).unwrap();
        let sr = reader.spec().sample_rate as f64;
        let pcm: Vec<i16> = reader.samples::<i16>().map(|s| s.unwrap()).collect();

        for (i, n) in notes.iter().enumerate() {
            let mid = i as f64 * dur + dur * 0.5;
            let frame = root.join(format!("frame_{n}.png"));
            assert!(
                run_ff(&[
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-i",
                    out.to_str().unwrap(),
                    "-ss",
                    &format!("{mid:.6}"),
                    "-frames:v",
                    "1",
                    frame.to_str().unwrap(),
                ]),
                "extract frame {n}"
            );
            let img = image::open(&frame).unwrap().to_rgb8();
            let px = img.get_pixel(640, 36).0;
            let mut best = 0usize;
            let mut best_d = i32::MAX;
            for (j, c) in colors.iter().enumerate() {
                let d = rgb_dist(px, *c);
                if d < best_d {
                    best_d = d;
                    best = j;
                }
            }
            assert_eq!(
                notes[best], *n,
                "t={mid:.3}s frame color {:?} closest to {} want {n}",
                px, notes[best]
            );

            let a0 = ((mid - 0.4) * sr).max(0.0) as usize;
            let a1 = ((mid + 0.4) * sr) as usize;
            let slice = &pcm[a0.min(pcm.len())..a1.min(pcm.len())];
            let mut best_f = 0usize;
            let mut best_p = f64::NEG_INFINITY;
            for (j, f) in hz.iter().enumerate() {
                let p = goertzel_power(slice, sr, *f);
                if p > best_p {
                    best_p = p;
                    best_f = j;
                }
            }
            assert_eq!(
                notes[best_f], *n,
                "t={mid:.3}s audio peak {} want {n}",
                notes[best_f]
            );
        }

        for i in 1..notes.len() {
            let cut = i as f64 * dur;
            let after = cut + 0.2;
            let a0 = (after * sr) as usize;
            let a1 = ((after + 0.5) * sr) as usize;
            let slice = &pcm[a0.min(pcm.len())..a1.min(pcm.len())];
            let mut best_f = 0usize;
            let mut best_p = f64::NEG_INFINITY;
            for (j, f) in hz.iter().enumerate() {
                let p = goertzel_power(slice, sr, *f);
                if p > best_p {
                    best_p = p;
                    best_f = j;
                }
            }
            assert_eq!(
                notes[best_f], notes[i],
                "cut {:.3}s +0.2s audio is {} want {} (later clips drifted)",
                cut, notes[best_f], notes[i]
            );
        }
    }

    fn note_glyph(letter: u8) -> [u8; 7] {
        match letter {
            b'C' => [
                0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110,
            ],
            b'D' => [
                0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110,
            ],
            b'E' => [
                0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111,
            ],
            _ => [0; 7],
        }
    }

    fn draw_note_page(path: &Path, letter: u8, rgb: [u8; 3]) {
        let (w, h) = (160u32, 90u32);
        let mut img =
            image::RgbaImage::from_pixel(w, h, image::Rgba([rgb[0], rgb[1], rgb[2], 255]));
        let glyph = note_glyph(letter);
        let scale = 8u32;
        let ox = (w - 5 * scale) / 2;
        let oy = (h - 7 * scale) / 2;
        for y in 0..7u32 {
            for x in 0..5u32 {
                if glyph[y as usize] & (1 << (4 - x)) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        img.put_pixel(
                            ox + x * scale + dx,
                            oy + y * scale + dy,
                            image::Rgba([0, 0, 0, 255]),
                        );
                    }
                }
            }
        }
        img.save(path).unwrap();
    }

    fn write_edge_beep_wav(path: &Path, sr: u32, duration: f64, freq: f64) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: sr,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut w = hound::WavWriter::create(path, spec).unwrap();
        let n = (duration * sr as f64).round() as u32;
        let beep_n = (0.08 * sr as f64).round() as u32;
        let end_beep = n.saturating_sub((0.38 * sr as f64).round() as u32);
        let end_beep_stop = n.saturating_sub((0.30 * sr as f64).round() as u32);
        for i in 0..n {
            let on = i < beep_n || (i >= end_beep && i < end_beep_stop);
            let s = if on {
                ((i as f64 * freq * 2.0 * std::f64::consts::PI / sr as f64).sin() * 20000.0) as i16
            } else {
                0
            };
            w.write_sample(s).unwrap();
        }
        w.finalize().unwrap();
    }

    /// 非整数秒的 flac: 开头和结尾各一声. 时长若被收成整数秒, 尾音会被裁掉,
    /// 下一段的开头音也会提前. 画面用音名字母, 核对翻页没有相对音频再偏一截.
    #[test]
    fn fractional_flac_tails_stay_with_the_page() {
        if !ffmpeg_available() {
            eprintln!("skip: ffmpeg missing");
            return;
        }
        let dir = std::env::temp_dir().join(format!("sv_frac_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let sr = 44100u32;
        let notes: [(&str, u8, f64, f64, [u8; 3]); 3] = [
            ("C", b'C', 261.626, 3.8, [229, 57, 53]),
            ("D", b'D', 293.665, 2.7, [251, 140, 0]),
            ("E", b'E', 329.628, 4.8, [253, 216, 53]),
        ];
        let mut pool = Vec::new();
        let mut tl = Timeline::new();
        let mut cursor = 0.0;
        let mut expect_onsets = Vec::new();
        let mut boundaries = Vec::new();
        for (name, letter, freq, dur, rgb) in notes {
            let wav = dir.join(format!("{name}.wav"));
            let flac = dir.join(format!("{name}.flac"));
            let png = dir.join(format!("{name}.png"));
            write_edge_beep_wav(&wav, sr, dur, freq);
            assert!(
                run_ff(&[
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-i",
                    wav.to_str().unwrap(),
                    "-c:a",
                    "flac",
                    flac.to_str().unwrap(),
                ]),
                "encode {name}.flac"
            );
            let probed = crate::audio::probe_duration(&flac).unwrap();
            assert!(
                (probed - dur).abs() < 0.002,
                "{name} probed {probed}, want {dur}"
            );
            draw_note_page(&png, letter, rgb);
            pool.push(MaterialItem {
                group_id: name.into(),
                label: name.into(),
                cache_path: png,
                width: 160,
                height: 90,
            });
            tl.video_clips.push(clip(name, cursor, cursor + probed));
            tl.audio_clips.push(audio_clip(flac, probed, 0.0));
            expect_onsets.push(cursor);
            expect_onsets.push(cursor + dur - 0.38);
            cursor += probed;
            boundaries.push(cursor);
        }

        let out = dir.join("CDE.mkv");
        let opts = ExportOptions {
            container: Container::Mkv,
            codec: VideoCodec::Avc,
            width: 160,
            height: 90,
            fps: 30,
            crf: 23,
            out_path: out.clone(),
            fade_bg_rgb: [255, 255, 255],
        };
        let rx = export_async(tl, pool, opts);
        loop {
            match rx.recv_blocking() {
                Ok(ExportMsg::Progress(_)) => {}
                Ok(ExportMsg::Done(Ok(_))) => break,
                Ok(ExportMsg::Done(Err(e))) => panic!("export failed: {e}"),
                Err(_) => panic!("export channel closed"),
            }
        }

        let wav = dir.join("CDE.wav");
        assert!(
            run_ff(&[
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-i",
                out.to_str().unwrap(),
                "-vn",
                "-ac",
                "1",
                "-ar",
                "44100",
                "-c:a",
                "pcm_s16le",
                wav.to_str().unwrap(),
            ]),
            "extract wav"
        );
        let onsets = beep_onsets(&wav, sr);
        assert_eq!(
            onsets.len(),
            expect_onsets.len(),
            "onsets={onsets:?} want={expect_onsets:?}"
        );
        for (got, exp) in onsets.iter().zip(expect_onsets.iter()) {
            assert!((got - exp).abs() < 0.03, "onset {got} expected {exp}");
        }

        let page = [notes[0].4, notes[1].4, notes[2].4];
        let checks = [
            (boundaries[0] - 0.05, 0usize),
            (boundaries[0] + 0.05, 1usize),
            (boundaries[1] - 0.05, 1usize),
            (boundaries[1] + 0.05, 2usize),
        ];
        for (i, (t, want)) in checks.iter().enumerate() {
            let frame = dir.join(format!("f{i}.png"));
            let ts = format!("{t:.6}");
            assert!(
                run_ff(&[
                    "-y",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-i",
                    out.to_str().unwrap(),
                    "-ss",
                    &ts,
                    "-frames:v",
                    "1",
                    frame.to_str().unwrap(),
                ]),
                "frame at {t}"
            );
            let img = image::open(&frame).unwrap().to_rgb8();
            let px = img.get_pixel(2, 2).0;
            let mut best = 0usize;
            let mut best_d = i32::MAX;
            for (j, c) in page.iter().enumerate() {
                let d = rgb_dist(px, *c);
                if d < best_d {
                    best_d = d;
                    best = j;
                }
            }
            assert_eq!(best, *want, "t={t:.3} corner {px:?} closest to page {best}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
