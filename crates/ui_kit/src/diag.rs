//! 诊断开关. 默认全部关闭, 行为和以前一样.
//!
//! `SCORE_SYNC_TRACE_PAINT=1` 把贴图绘制失败写到系统临时目录的 `score_sync_paint.log`.
//! `SCORE_SYNC_NO_LOD=1` 不再按视口重裁原图.
//! `SCORE_SYNC_NO_ATLAS_DROP=1` 不从 GPU 图集摘掉旧贴图 (用来区分图集回收问题).
//! `SCORE_SYNC_TILE_MODE=packed` 把一个组合的分块缩略图拼成一张纹理再画.

use std::io::Write;
use std::sync::{Arc, OnceLock};

use gpui::{Bounds, Corners, Pixels, RenderImage, ScrollDelta, TransformationMatrix, Window};

fn env_is(name: &str, want: &str) -> bool {
    std::env::var_os(name).is_some_and(|value| value == want)
}

pub fn trace_paint_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_is("SCORE_SYNC_TRACE_PAINT", "1"))
}

pub fn no_view_lod() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_is("SCORE_SYNC_NO_LOD", "1"))
}

pub fn skip_atlas_drop() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_is("SCORE_SYNC_NO_ATLAS_DROP", "1"))
}

pub fn tile_mode_packed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_is("SCORE_SYNC_TILE_MODE", "packed"))
}

pub fn trace_paint(line: &str) {
    if !trace_paint_enabled() {
        return;
    }
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let path = std::env::temp_dir().join("score_sync_paint.log");
    let text = format!("{millis} {line}\n");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(text.as_bytes());
    }
}

pub fn paint_image_logged(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    image_bounds: Bounds<Pixels>,
    corner_radii: Corners<Pixels>,
    image: Arc<RenderImage>,
    frame_index: usize,
    grayscale: bool,
) {
    if let Err(err) = window.paint_image(
        bounds,
        image_bounds,
        corner_radii,
        image,
        frame_index,
        grayscale,
    ) {
        trace_paint(&format!("paint_image: {err:#}"));
    }
}

pub fn paint_image_transformed_logged(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    image_bounds: Bounds<Pixels>,
    corner_radii: Corners<Pixels>,
    image: Arc<RenderImage>,
    frame_index: usize,
    grayscale: bool,
    transformation: TransformationMatrix,
) {
    if let Err(err) = window.paint_image_transformed(
        bounds,
        image_bounds,
        corner_radii,
        image,
        frame_index,
        grayscale,
        transformation,
    ) {
        trace_paint(&format!("paint_image_transformed: {err:#}"));
    }
}

pub fn drop_gpu_image(window: &mut Window, image: Arc<RenderImage>) {
    if skip_atlas_drop() {
        // 图集回收会在 Arc 计数归零时摘掉纹理. 诊断时留着, 看空白是不是回收造成的.
        std::mem::forget(image);
        return;
    }
    if let Err(err) = window.drop_image(image) {
        trace_paint(&format!("drop_image: {err:#}"));
    }
}

/// 滚轮一格仍是 1.15 倍. 触控板的像素位移按距离连续缩放, 避免一滑就到头.
pub fn scroll_zoom_factor(delta: ScrollDelta) -> f32 {
    match delta {
        ScrollDelta::Pixels(p) => {
            let y = f32::from(p.y);
            let x = f32::from(p.x);
            let d = if y.abs() >= x.abs() { y } else { x };
            scroll_zoom_factor_axis(d)
        }
        ScrollDelta::Lines(p) => {
            let d = if p.y.abs() >= p.x.abs() { p.y } else { p.x };
            if d > 0.0 {
                1.15
            } else if d < 0.0 {
                1.0 / 1.15
            } else {
                1.0
            }
        }
    }
}

pub fn scroll_zoom_factor_axis(delta: f32) -> f32 {
    if delta.abs() < 0.01 {
        return 1.0;
    }
    // 大约 40 逻辑像素相当于原来的一格 (1.15).
    (delta * 0.0035).exp().clamp(0.5, 2.0)
}

/// 捏合的 delta 已经是比例, 0.1 表示放大 10%.
pub fn pinch_zoom_factor(delta: f32) -> f32 {
    (1.0 + delta).clamp(0.5, 2.0)
}
