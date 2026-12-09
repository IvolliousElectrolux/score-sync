//! 页图窗口、蒙版/视频同步、面板切换.

use std::path::Path;

use super::ScoreSyncApp;
use super::*;

/// `sync_video_pool` 每个分片在主线程收集好、交给后台线程处理的一条素材.
/// `job` 为 `None` 表示该组合当前没有可用成员片段
/// (`prepare_group_render_job` 判定为空); 后台若渲染失败会尝试沿用已有缓存.
struct VideoPoolRebuildEntry {
    gid: String,
    label: String,
    cache_path: PathBuf,
    job: Option<crate::model::GroupRenderJob>,
    /// 这次渲染对应的内容指纹. None 表示当时没算出指纹, 只记宽高.
    fp: Option<u64>,
    /// 不含组 id / 区域 id / 路径的像素指纹. 和 `fp` 一起写入索引.
    pixel: Option<u64>,
}

#[derive(Clone)]
struct PoolSnap {
    gid: String,
    label: String,
    cache_path: PathBuf,
    mem_fp: Option<u64>,
    pixel_fp: Option<u64>,
    files: Vec<PathBuf>,
    /// 这一组的内容变过, 对不上已有指纹时要重画. 没标的组只允许改索引.
    force: bool,
}

struct PoolScan {
    cached: Vec<MaterialItem>,
    rebuild: Vec<String>,
    fps: HashMap<String, u64>,
    pixels: HashMap<String, u64>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, PartialEq, Eq)]
struct PoolIndexEntry {
    w: u32,
    h: u32,
    #[serde(default)]
    fp: Option<u64>,
    /// 像素没变时用来认出「只是身份或文件时间变了」.
    #[serde(default)]
    pixel: Option<u64>,
}

#[derive(serde::Serialize, serde::Deserialize, Default, Clone)]
struct PoolIndexFile {
    groups: HashMap<String, PoolIndexEntry>,
}

/// 同一批任务共用一张超高清底色时, 先裁到最大谱面宽对应的一页, 再让各组合
/// 在页图上二次居中裁. 避免每个组合都对两三万像素宽的扫描图做跨行拷贝.
fn precrop_pool_bg_pages(entries: &mut [VideoPoolRebuildEntry]) {
    let mut max_sw = 0u32;
    let mut sample: Option<(Arc<image::RgbImage>, u32, u32)> = None;
    for e in entries.iter() {
        let Some(job) = e.job.as_ref() else {
            continue;
        };
        max_sw = max_sw.max(job.sheet_w());
        if sample.is_none() {
            if let (Some(img), Some((aw, ah))) = (job.bg_full_image(), job.bg_aspect()) {
                sample = Some((img, aw, ah));
            }
        }
    }
    let Some((full, aw, ah)) = sample else {
        return;
    };
    if max_sw == 0 {
        return;
    }
    let (pw, ph) = apply_bg::process::page_size(max_sw, aw, ah);
    if full.width() <= pw.saturating_add(8) && full.height() <= ph.saturating_add(8) {
        return;
    }
    let page = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply_bg::process::crop_bg_to_page(&full, aw, ah, max_sw)
    })) {
        Ok(page) => page,
        Err(_) => {
            crate::trace::log("video_pool: 底色预裁 panic, 各组合自行裁");
            return;
        }
    };
    let Some(page) = page else {
        return;
    };
    crate::trace::log(&format!(
        "video_pool: 底色 {}x{} → 页 {}x{} (sheet_w={max_sw})",
        full.width(),
        full.height(),
        page.width(),
        page.height()
    ));
    let page = Arc::new(page);
    for e in entries.iter_mut() {
        if let Some(job) = e.job.as_mut() {
            job.attach_cropped_bg(page.clone());
        }
    }
}

fn rgb_to_opaque_rgba(rgb: &image::RgbImage) -> image::RgbaImage {
    let mut out = image::RgbaImage::new(rgb.width(), rgb.height());
    for (d, s) in out.pixels_mut().zip(rgb.pixels()) {
        *d = image::Rgba([s[0], s[1], s[2], 255]);
    }
    out
}

struct PageWindowJob {
    idx: usize,
    path: PathBuf,
    need_detect: bool,
    vector: Option<crate::vector_page::VectorSource>,
}

/// 蒙版/底色预览后台任务的一条成员: 已在内存的页图只带 `Arc` (不拷像素),
/// 未加载的只带磁盘路径, 解码和裁切都在工作线程做.
struct MaskPreviewMemberSnap {
    rid: String,
    page_idx: usize,
    img_w: u32,
    img_h: u32,
    y0: u32,
    height: u32,
    image: Option<Arc<image::RgbImage>>,
    disk_path: PathBuf,
    override_path: Option<PathBuf>,
    vector_scene: Option<PathBuf>,
    vector: Option<crate::vector_page::VectorSource>,
    anchor: Option<i32>,
}

struct MaskPreviewBuilt {
    loaded_pages: Vec<(usize, u32, u32, Arc<image::RgbImage>)>,
    piece_sizes: Vec<(String, u32, u32)>,
    piece_ys: HashMap<String, Option<i32>>,
    tiles: Vec<mask_tool::gui::BlockTile>,
    bg_tile: Option<mask_tool::gui::BlockBgTile>,
    canvas_w: u32,
    canvas_h: u32,
    hoff: i64,
    voff: i64,
}

fn collect_mask_preview_members(
    doc: &crate::model::DocState,
    gid: &str,
) -> Vec<MaskPreviewMemberSnap> {
    let Some(g) = doc.groups.iter().find(|g| g.id == gid) else {
        return Vec::new();
    };
    g.region_ids
        .iter()
        .filter_map(|rid| {
            let (pi, r) = doc.find_region(rid)?;
            let page = doc.pages.get(pi)?;
            let y0 = r.y0.max(0) as u32;
            let y1 = (r.y1 as u32).min(page.height().saturating_sub(1));
            if y1 < y0 {
                return None;
            }
            let vector_edit = page.is_vector()
                && doc.region_edit_applies(rid)
                && doc.region_edit_kind(rid) == crate::model::EditKind::Vector;
            let edit_size = if vector_edit {
                doc.region_edit_size(rid)
            } else {
                None
            };
            let override_path = if doc.region_edit_applies(rid) && !vector_edit {
                Some(crate::model::DocState::region_edit_dir(rid).join("flat.png"))
            } else {
                None
            };
            let (img_w, height) = if let Some((ew, eh)) = edit_size {
                (ew.max(1), eh.max(1))
            } else {
                (page.width().max(1), y1 - y0 + 1)
            };
            Some(MaskPreviewMemberSnap {
                rid: rid.clone(),
                page_idx: pi,
                img_w,
                img_h: page.height().max(1),
                y0,
                height,
                image: page.image.clone(),
                disk_path: page.disk_path.clone(),
                override_path,
                vector_scene: if vector_edit {
                    Some(crate::model::DocState::region_edit_dir(rid))
                } else {
                    None
                },
                vector: page.vector.clone(),
                anchor: doc.region_staff_anchors.get(rid).copied().flatten(),
            })
        })
        .collect()
}

/// 磁盘解码 + 条带裁切 + 分块/底色缩略图贴图, 全部在后台线程跑.
/// 预览不再把底色烧进整张拼合图: 画布用三层 GPU 贴图 (底色 / 组合 /
/// 画迹), 逻辑尺寸只来自 `preview_frame`. 终稿拼合仍走 `GroupRenderJob`.
fn build_mask_preview(
    members: Vec<MaskPreviewMemberSnap>,
    ink_threshold: i32,
    layout: Vec<mask_tool::layout::BlockAdjust>,
    bg_enabled: bool,
    bg_image: Option<Arc<image::RgbImage>>,
    bg_solid: Option<[u8; 3]>,
    bg_src_w: u32,
    bg_src_h: u32,
    bg_aspect_w: u32,
    bg_aspect_h: u32,
    voff_shift: i64,
    compute_bg_tile: bool,
    display_max_side: u32,
    spread: bool,
) -> Result<MaskPreviewBuilt, String> {
    let mut loaded_pages = Vec::new();
    let mut pieces: Vec<(String, image::RgbImage, Option<mask_tool::gui::PieceDisk>)> = Vec::new();
    let mut orig_sizes: Vec<(u32, u32)> = Vec::new();
    let mut vector_rgba: Vec<Option<image::RgbaImage>> = Vec::new();
    let mut vector_anchor: Vec<Option<Option<i32>>> = Vec::new();
    for m in members {
        if let Some(dir) = m.vector_scene.clone() {
            let scene = vector_edit::VecDocument::load_from_dir(&dir)
                .map_err(|e| format!("读取矢量修图失败: {e}"))?;
            let cw = scene.canvas_w.max(1.0);
            let ch = scene.canvas_h.max(1.0);
            let logical_w = m.img_w.max(1);
            let logical_h = m.height.max(1);
            let px = crate::vector_page::export_px_per_pt(cw).min(4.0);
            let mut tex_w = (cw * px).round().max(1.0) as u32;
            let mut tex_h = (ch * px).round().max(1.0) as u32;
            let side = tex_w.max(tex_h);
            if side > 1400 {
                let s = 1400.0 / side as f32;
                tex_w = (tex_w as f32 * s).round().max(1.0) as u32;
                tex_h = (tex_h as f32 * s).round().max(1.0) as u32;
            }
            let rgba = vector_edit::rasterize_rgba_size(&scene, tex_w, tex_h)
                .map_err(|e| format!("光栅矢量修图失败: {e}"))?;
            let pad = crate::vector_page::polarity_pad(&rgba);
            let rgb = crate::vector_page::flatten_rgba(&rgba, pad);
            let keep_alpha = bg_enabled;
            let scene_zoom = scene.clone();
            let raster: mask_tool::gui::PieceRaster =
                std::sync::Arc::new(move |x, y, w, h, tw, th| {
                    let lw = logical_w as f32;
                    let lh = logical_h as f32;
                    let x_pt = x as f32 / lw * scene_zoom.canvas_w;
                    let y_pt = y as f32 / lh * scene_zoom.canvas_h;
                    let w_pt = (w as f32 / lw * scene_zoom.canvas_w).max(0.5);
                    let h_pt = (h as f32 / lh * scene_zoom.canvas_h).max(0.5);
                    let rgba =
                        vector_edit::rasterize_rect(&scene_zoom, x_pt, y_pt, w_pt, h_pt, tw, th)
                            .ok()?;
                    if keep_alpha {
                        Some(rgba)
                    } else {
                        let pad = crate::vector_page::polarity_pad(&rgba);
                        Some(rgb_to_opaque_rgba(&crate::vector_page::flatten_rgba(
                            &rgba, pad,
                        )))
                    }
                });
            orig_sizes.push((logical_w, logical_h));
            vector_rgba.push(if keep_alpha { Some(rgba) } else { None });
            vector_anchor.push(Some(m.anchor));
            pieces.push((
                m.rid,
                rgb,
                Some(mask_tool::gui::PieceDisk {
                    path: m.disk_path.clone(),
                    flat: true,
                    page_w: logical_w,
                    page_h: logical_h,
                    band_y: 0,
                    band_h: logical_h,
                    raster: Some(raster),
                }),
            ));
            continue;
        }
        if let Some(src) = m.vector.clone() {
            if m.override_path.is_none() {
                let logical_w = m.img_w.max(1);
                let logical_h = m.height.max(1);
                let px = crate::vector_page::export_px_per_pt(src.w_pt).min(4.0);
                let mut tex_w = (src.w_pt * px).round().max(1.0) as u32;
                let mut tex_h = (logical_h as f32 * px).round().max(1.0) as u32;
                let side = tex_w.max(tex_h);
                if side > 1400 {
                    let s = 1400.0 / side as f32;
                    tex_w = (tex_w as f32 * s).round().max(1.0) as u32;
                    tex_h = (tex_h as f32 * s).round().max(1.0) as u32;
                }
                let rgba = crate::pdf::render_vector_rect_rgba(
                    &src.pdf_path,
                    src.page_index,
                    0.0,
                    m.y0 as f32,
                    src.w_pt,
                    logical_h as f32,
                    tex_w,
                    tex_h,
                )?;
                let pad = crate::vector_page::polarity_pad(&rgba);
                let rgb = crate::vector_page::flatten_rgba(&rgba, pad);
                let y0_pt = m.y0 as f32;
                let page_w = src.w_pt;
                let band_h = logical_h as f32;
                let pdf_path = src.pdf_path.clone();
                let page_index = src.page_index;
                let keep_alpha = bg_enabled;
                let raster: mask_tool::gui::PieceRaster =
                    std::sync::Arc::new(move |x, y, w, h, tw, th| {
                        let lw = logical_w as f32;
                        let lh = logical_h as f32;
                        let x_pt = x as f32 / lw * page_w;
                        let w_pt = (w as f32 / lw * page_w).max(0.5);
                        let y_pt = y0_pt + y as f32 / lh * band_h;
                        let h_pt = (h as f32 / lh * band_h).max(0.5);
                        let rgba = crate::pdf::render_vector_rect_rgba(
                            &pdf_path, page_index, x_pt, y_pt, w_pt, h_pt, tw, th,
                        )
                        .ok()?;
                        if keep_alpha {
                            Some(rgba)
                        } else {
                            let pad = crate::vector_page::polarity_pad(&rgba);
                            Some(rgb_to_opaque_rgba(&crate::vector_page::flatten_rgba(
                                &rgba, pad,
                            )))
                        }
                    });
                orig_sizes.push((logical_w, logical_h));
                vector_rgba.push(if keep_alpha { Some(rgba) } else { None });
                vector_anchor.push(Some(m.anchor));
                pieces.push((
                    m.rid,
                    rgb,
                    Some(mask_tool::gui::PieceDisk {
                        path: m.disk_path.clone(),
                        flat: true,
                        page_w: logical_w,
                        page_h: logical_h,
                        band_y: 0,
                        band_h: logical_h,
                        raster: Some(raster),
                    }),
                ));
                continue;
            }
        }
        if let Some(path) = m.override_path.as_ref().filter(|p| p.is_file()) {
            let rgb = crate::page_cache::load_rgb(path)?;
            let (w, h) = rgb.dimensions();
            let w = w.max(1);
            let h = h.max(1);
            orig_sizes.push((w, h));
            pieces.push((
                m.rid,
                rgb,
                Some(mask_tool::gui::PieceDisk {
                    path: path.clone(),
                    flat: true,
                    page_w: w,
                    page_h: h,
                    band_y: 0,
                    band_h: h,
                    raster: None,
                }),
            ));
            vector_rgba.push(None);
            vector_anchor.push(None);
            continue;
        }
        orig_sizes.push((m.img_w, m.height));
        vector_rgba.push(None);
        vector_anchor.push(None);
        let img = if let Some(existing) = m.image {
            existing
        } else {
            let (ow, oh, rgb) =
                crate::page_cache::load_rgb_display(&m.disk_path, display_max_side)?;
            let a = Arc::new(rgb);
            loaded_pages.push((m.page_idx, ow, oh, a.clone()));
            a
        };
        let (py0, ph) = crate::page_cache::map_band_to_proxy(
            m.y0,
            m.height,
            m.img_h.max(1),
            img.height().max(1),
        );
        let piece = crate::model::crop_band_fast(&img, py0, ph);
        pieces.push((
            m.rid,
            piece,
            Some(mask_tool::gui::PieceDisk {
                path: m.disk_path.clone(),
                flat: false,
                page_w: m.img_w.max(1),
                page_h: m.img_h.max(1),
                band_y: m.y0,
                band_h: m.height.max(1),
                raster: None,
            }),
        ));
    }
    if pieces.is_empty() {
        return Err("无法拼合该组合".into());
    }
    let mut stats = HashMap::new();
    for ((rid, img, _), rgba) in pieces.iter().zip(vector_rgba.iter()) {
        let st = if rgba.is_some() {
            mask_tool::layout::PieceStats::default()
        } else {
            mask_tool::layout::compute_piece_stats(img, ink_threshold)
        };
        stats.insert(rid.clone(), st);
    }
    let heights: Vec<(String, u32)> = pieces
        .iter()
        .zip(orig_sizes.iter())
        .map(|((rid, _, _), &(_, orig_h))| (rid.clone(), orig_h))
        .collect();
    let (sheet_w, sheet_h) = if spread {
        let sizes: Vec<(String, u32, u32)> = pieces
            .iter()
            .zip(orig_sizes.iter())
            .map(|((rid, _, _), &(w, h))| (rid.clone(), w.max(1), h.max(1)))
            .collect();
        let (_, w, h) = mask_tool::layout::spread_layout(&sizes, &layout);
        (w, h)
    } else {
        let sheet_w = orig_sizes.iter().map(|(w, _)| *w).max().unwrap_or(1);
        let sheet_h = mask_tool::layout::sheet_height(&heights, &layout);
        (sheet_w, sheet_h)
    };
    let (canvas_w, canvas_h, hoff, voff) = if bg_enabled && bg_src_w > 0 && bg_src_h > 0 {
        let frame = apply_bg::process::preview_frame(
            sheet_w,
            sheet_h,
            bg_src_w,
            bg_src_h,
            bg_aspect_w,
            bg_aspect_h,
            voff_shift,
        );
        (frame.canvas_w, frame.canvas_h, frame.hoff, frame.voff)
    } else {
        (sheet_w.max(1), sheet_h.max(1), 0, 0)
    };
    let piece_ys: HashMap<String, Option<i32>> = pieces
        .iter()
        .zip(orig_sizes.iter())
        .zip(vector_anchor.iter())
        .map(|(((rid, img, _), &(_, orig_h)), stored)| {
            if let Some(a) = stored {
                return (rid.clone(), *a);
            }
            let y1 = img.height().saturating_sub(1) as i32;
            let a = mask_tool::staff::band_staff_anchor(img, 0, y1, ink_threshold);
            let a = a.map(|v| {
                let ph = img.height().max(1);
                if ph == orig_h {
                    v
                } else {
                    (v as i64 * orig_h as i64 / ph as i64) as i32
                }
            });
            (rid.clone(), a)
        })
        .collect();
    let tiles: Vec<mask_tool::gui::BlockTile> = pieces
        .iter()
        .zip(orig_sizes.iter())
        .zip(vector_rgba.iter())
        .map(|(((rid, img, source), &(orig_w, orig_h)), rgba)| {
            let st = stats.get(rid).copied().unwrap_or_default();
            if let Some(rgba) = rgba {
                let pad = crate::vector_page::polarity_pad(rgba);
                mask_tool::gui::BlockTile::from_rgba_piece(
                    rid.clone(),
                    rgba,
                    orig_w,
                    orig_h,
                    st,
                    source.clone(),
                    true,
                    pad,
                )
            } else {
                mask_tool::gui::BlockTile::from_piece_sized(
                    rid.clone(),
                    img,
                    orig_w,
                    orig_h,
                    st,
                    source.clone(),
                )
            }
        })
        .collect();
    let bg_tile = if compute_bg_tile {
        if let Some(color) = bg_solid {
            mask_tool::gui::BlockBgTile::from_solid(
                color,
                bg_aspect_w,
                bg_aspect_h,
                sheet_w,
                bg_src_w,
                bg_src_h,
            )
        } else {
            bg_image.and_then(|img| {
                mask_tool::gui::BlockBgTile::from_full(&img, bg_aspect_w, bg_aspect_h, sheet_w)
            })
        }
    } else {
        None
    };
    let piece_sizes: Vec<(String, u32, u32)> = pieces
        .iter()
        .zip(orig_sizes.iter())
        .map(|((rid, _, _), &(orig_w, orig_h))| (rid.clone(), orig_w, orig_h))
        .collect();
    drop(pieces);
    Ok(MaskPreviewBuilt {
        loaded_pages,
        piece_sizes,
        piece_ys,
        tiles,
        bg_tile,
        canvas_w,
        canvas_h,
        hoff,
        voff,
    })
}

impl ScoreSyncApp {
    /// 命中 `bg_tile_cache` (`bg_gen` / 纵横比 / 谱面宽都未变, 即目标页
    /// 裁切没换) 时直接复用, 免掉一次 `BlockBgTile::from_full` 里对裁切
    /// 画布的缩放.
    fn cached_bg_tile(
        &self,
        gen: u64,
        aspect_w: u32,
        aspect_h: u32,
        sheet_w: u32,
    ) -> Option<mask_tool::gui::BlockBgTile> {
        let (g, sw, tile) = self.bg_tile_cache.as_ref()?;
        if *g != gen || *sw != sheet_w || tile.aspect_w != aspect_w || tile.aspect_h != aspect_h {
            return None;
        }
        Some(tile.clone())
    }

    fn sync_mask_preview_offsets(&mut self) {
        if let Some(gid) = self.mask_target.as_ref() {
            if let Some(f) = self.doc.group_preview_frame(gid) {
                self.mask_preview_hoff = f.hoff;
                self.mask_preview_voff = f.voff;
                return;
            }
        }
        self.mask_preview_hoff = 0;
        self.mask_preview_voff = 0;
    }

    /// 只换底色层, 不 `clear_view` / 不重解码谱面. 纯色在界面线程即时完成;
    /// 图片底色缩略图仍丢到后台.
    ///
    /// 矢量块在有底色时保留 alpha, 取消后要按墨色垫成不透明图. 只摘掉底色层
    /// 会把透明处露在白底上 (白墨几乎看不见). 这种组合整页重光栅.
    pub(super) fn refresh_bg_preview_layer(&mut self, cx: &mut Context<Self>) {
        if !self.uses_mask_canvas() {
            return;
        }
        if self.preview_group_has_vector() {
            self.bg_tile_cache = None;
            if !self.doc.bg_enabled {
                self.mask_tool.update(cx, |m, cx| {
                    m.apply_host_bg_tile(None, 0, false);
                    cx.notify();
                });
            }
            self.refresh_vector_mask_preview(cx);
            return;
        }
        let loading = self.mask_tool.read(cx).is_canvas_loading();
        let has_tiles = self.mask_tool.read(cx).has_block_tiles();
        if loading || !has_tiles || self.mask_target.is_none() {
            self.sync_mask_image(cx);
            return;
        }
        let Some(gid) = self.mask_target.clone() else {
            self.sync_mask_image(cx);
            return;
        };
        let heights = self.doc.group_member_heights(&gid);
        let layout = self.doc.get_block_layout(&gid).to_vec();
        let intended = self.intended_voff_target(&gid, &heights, &layout);
        let bg_applied = self.doc.bg_enabled;
        if !bg_applied {
            self.bg_tile_cache = None;
            self.mask_tool.update(cx, |m, cx| {
                m.apply_host_bg_tile(None, intended, false);
                cx.notify();
            });
            self.sync_mask_preview_offsets();
            return;
        }
        let sheet_w = self.doc.group_sheet_width(&gid);
        let aw = self.doc.bg_aspect_w;
        let ah = self.doc.bg_aspect_h;
        let gen = self.doc.bg_gen;
        if let Some(color) = self.doc.bg_solid {
            let (src_w, src_h) = self.doc.bg_src_size().unwrap_or((sheet_w.max(1), 1));
            if let Some(tile) =
                mask_tool::gui::BlockBgTile::from_solid(color, aw, ah, sheet_w, src_w, src_h)
            {
                self.bg_tile_cache = Some((gen, sheet_w, tile.clone()));
                self.mask_tool.update(cx, |m, cx| {
                    m.apply_host_bg_tile(Some(tile), intended, true);
                    cx.notify();
                });
                self.sync_mask_preview_offsets();
                return;
            }
        }
        if let Some(cached) = self.cached_bg_tile(gen, aw, ah, sheet_w) {
            self.mask_tool.update(cx, |m, cx| {
                m.apply_host_bg_tile(Some(cached), intended, true);
                cx.notify();
            });
            self.sync_mask_preview_offsets();
            return;
        }
        let Some(img) = self.doc.bg_image.clone() else {
            self.bg_tile_cache = None;
            self.mask_tool.update(cx, |m, cx| {
                m.apply_host_bg_tile(None, intended, false);
                cx.notify();
            });
            self.sync_mask_preview_offsets();
            return;
        };
        self.mask_sync_gen = self.mask_sync_gen.wrapping_add(1);
        let mask_gen = self.mask_sync_gen;
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let tile = mask_tool::gui::BlockBgTile::from_full(&img, aw, ah, sheet_w);
            let _ = tx.send_blocking(tile);
        });
        cx.spawn(async move |this, cx| {
            let Ok(tile) = rx.recv().await else {
                return;
            };
            this.update(cx, |view, cx| {
                if view.mask_sync_gen != mask_gen {
                    return;
                }
                if let Some(t) = tile.clone() {
                    view.bg_tile_cache = Some((gen, sheet_w, t));
                }
                let heights = view.doc.group_member_heights(&gid);
                let layout = view.doc.get_block_layout(&gid).to_vec();
                let intended = view.intended_voff_target(&gid, &heights, &layout);
                view.mask_tool.update(cx, |m, cx| {
                    m.apply_host_bg_tile(tile, intended, true);
                    cx.notify();
                });
                view.sync_mask_preview_offsets();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 当前预览组合里有矢量页. 底色开关会改这些块是透明叠底还是垫色.
    fn preview_group_has_vector(&self) -> bool {
        let Some(gid) = self.mask_target.as_ref() else {
            return false;
        };
        let Some(g) = self.doc.groups.iter().find(|g| &g.id == gid) else {
            return false;
        };
        g.region_ids.iter().any(|rid| {
            self.doc
                .find_region(rid)
                .and_then(|(pi, _)| self.doc.pages.get(pi))
                .is_some_and(|p| p.vector.is_some())
        })
    }

    /// 底色开关后重光栅矢量预览, 不 `clear_view`, 免得闪一下空画布.
    fn refresh_vector_mask_preview(&mut self, cx: &mut Context<Self>) {
        let Some(gid) = self.mask_target.clone() else {
            self.sync_mask_image(cx);
            return;
        };
        let label = self
            .doc
            .groups
            .iter()
            .position(|g| g.id == gid)
            .map(|i| self.doc.group_crop_label(i))
            .unwrap_or_else(|| "组合".into());
        self.mask_sync_gen = self.mask_sync_gen.wrapping_add(1);
        let gen = self.mask_sync_gen;
        self.spawn_mask_preview(gen, gid, label, true, cx);
    }

    pub(super) fn retire_current_render_image(&mut self) {
        let a = self.render_image.take();
        let b = self.fit_render_image.take();
        match (a, b) {
            (Some(a), Some(b)) if Arc::ptr_eq(&a, &b) => self.gpu_drop.push(a),
            (Some(a), Some(b)) => {
                self.gpu_drop.push(a);
                self.gpu_drop.push(b);
            }
            (Some(a), None) => self.gpu_drop.push(a),
            (None, Some(b)) => self.gpu_drop.push(b),
            (None, None) => {}
        }
        self.view_lod = None;
        self.lod_is_fit = true;
        self.lod_full = None;
        self.lod_pending = None;
        self.lod_gen = self.lod_gen.wrapping_add(1);
    }

    pub(super) fn flush_gpu_drops(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        const PER_FRAME: usize = 2;
        let mut pending = std::mem::take(&mut self.gpu_drop);
        pending.extend(self.mask_tool.update(cx, |m, _| m.take_gpu_drops()));
        pending.extend(self.photo_edit.update(cx, |p, _| p.take_gpu_drops()));
        let n = pending.len().min(PER_FRAME);
        for img in pending.drain(..n) {
            ui_kit::drop_gpu_image(window, img);
        }
        let more = !pending.is_empty();
        self.gpu_drop = pending;
        if more {
            cx.notify();
        }
    }

    /// 把当前页像素换成可显示的 GPU 贴图. `mask_tool::gui::rgb_to_render_image`
    /// 对高清页 (如 4500×6000 扫描页) 自己就要上百毫秒 (缩放到贴图上限
    /// + 逐像素 RGB→BGRA), 绝不能在界面线程同步做——那样切页/撤重/新建
    /// 分块等几乎任何触发它的操作都会卡一下 (高清多页工程尤其明显).
    /// 转换挪到后台线程, 界面线程只在结果送回来时换一次贴图指针;
    /// `render_gen` 保证连续切页时旧结果不会晚到覆盖新页面.
    pub(super) fn refresh_render(&mut self, cx: &mut Context<Self>) {
        let idx = self.doc.current_page_index;
        let Some(page) = self.doc.pages.get(idx) else {
            self.retire_current_render_image();
            self.img_w = 0;
            self.img_h = 0;
            cx.notify();
            return;
        };
        let logical = page.vector.as_ref().map(|s| s.logical_size());
        let (w, h) = logical.unwrap_or((page.width(), page.height()));
        let img = page.image.clone();
        if let Some((lw, lh)) = logical {
            if let Some(page) = self.doc.pages.get_mut(idx) {
                page.img_w = lw;
                page.img_h = lh;
            }
        }
        let Some(img) = img else {
            // 占位: 尺寸已知但像素未到, 触发异步窗口加载
            self.retire_current_render_image();
            self.img_w = w;
            self.img_h = h;
            self.request_page_window(cx);
            cx.notify();
            return;
        };
        // 先卸旧贴图 + 落定新尺寸 (区域叠加线等元数据立刻跟手), 图像素本身
        // 走"加载中"占位直到后台转换完成, 避免新旧页尺寸/像素暂时对不上.
        self.retire_current_render_image();
        self.img_w = w;
        self.img_h = h;
        self.user_zoomed = false;
        self.zoom = 1.0;
        self.pan = point(0.0, 0.0);
        self.render_gen = self.render_gen.wrapping_add(1);
        let gen = self.render_gen;
        let (tx, rx) = async_channel::bounded::<Arc<RenderImage>>(1);
        let max_side = self.doc.display_max_side();
        std::thread::spawn(move || {
            let tex = mask_tool::gui::rgb_to_render_image_capped(&img, max_side);
            let _ = tx.send_blocking(tex);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(tex) = rx.recv().await {
                this.update(cx, |view, cx| {
                    if view.render_gen != gen {
                        return; // 又切走了, 这份贴图已经过期
                    }
                    view.fit_render_image = Some(tex.clone());
                    view.render_image = Some(tex);
                    view.lod_is_fit = true;
                    view.view_lod = Some(super::canvas::ViewLod {
                        x: 0,
                        y: 0,
                        w: w.max(1),
                        h: h.max(1),
                        tex_w: w.max(1),
                        tex_h: h.max(1),
                    });
                    view.sync_view_lod(cx);
                    view.sync_mask_image(cx);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    fn restore_fit_lod(&mut self) {
        if self.lod_pending.is_some() {
            self.lod_gen = self.lod_gen.wrapping_add(1);
            self.lod_pending = None;
        }
        if self.lod_is_fit {
            self.lod_full = None;
            return;
        }
        if let Some(img) = self.render_image.take() {
            if self
                .fit_render_image
                .as_ref()
                .map(|f| !Arc::ptr_eq(f, &img))
                .unwrap_or(true)
            {
                self.gpu_drop.push(img);
            }
        }
        self.render_image = self.fit_render_image.clone();
        self.lod_is_fit = true;
        self.lod_full = None;
        if self.img_w > 0 && self.img_h > 0 {
            self.view_lod = Some(super::canvas::ViewLod {
                x: 0,
                y: 0,
                w: self.img_w,
                h: self.img_h,
                tex_w: self.img_w,
                tex_h: self.img_h,
            });
        }
    }

    /// 视口内贴图对齐窗口像素: 预览代理够用就用整页; 放大超过代理密度则
    /// 从原图裁一块 ≈ 窗口大小的图 (不超过原图 1:1).
    pub(super) fn sync_view_lod(&mut self, cx: &mut Context<Self>) {
        if ui_kit::no_view_lod() {
            self.restore_fit_lod();
            return;
        }
        if self.side_tool == SideTool::Mask || self.side_tool == SideTool::Video {
            return;
        }
        let device_scale = if self.device_scale.is_finite() && self.device_scale > 0.05 {
            self.device_scale
        } else {
            1.0
        };
        let vw = f32::from(self.view_bounds.size.width);
        let vh = f32::from(self.view_bounds.size.height);
        if vw < 8.0 || vh < 8.0 || self.img_w == 0 || self.img_h == 0 {
            return;
        }
        let Some(page) = self.doc.current_page() else {
            return;
        };
        if page.is_vector() {
            self.sync_vector_view_lod(cx);
            return;
        }
        let Some(proxy) = page.image.clone() else {
            return;
        };
        let orig_w = page.width().max(1);
        let orig_h = page.height().max(1);
        let disk = page.disk_path.clone();
        let is_full = page.is_full_res();
        let xform = self.xform();
        let proxy_scale = (proxy.width() as f32 / orig_w as f32)
            .max(proxy.height() as f32 / orig_h as f32)
            .max(0.0001);
        if xform.scale * device_scale <= proxy_scale * 1.02 {
            self.restore_fit_lod();
            return;
        }
        let vis = super::canvas::ViewLod::compute(&xform, vw, vh, orig_w, orig_h, 0.0, device_scale);
        if let Some(cur) = self.view_lod {
            if !self.lod_is_fit && cur.covers(&vis) && self.render_image.is_some() {
                return;
            }
        }
        if let Some(pending) = self.lod_pending {
            if pending.covers(&vis) {
                return;
            }
        }
        let need =
            super::canvas::ViewLod::compute(&xform, vw, vh, orig_w, orig_h, 0.22, device_scale);
        self.lod_gen = self.lod_gen.wrapping_add(1);
        let gen = self.lod_gen;
        self.lod_pending = Some(need);
        let cached = self.lod_full.clone();
        let src_full = if is_full { Some(proxy) } else { cached };
        let (tx, rx) = async_channel::bounded::<(
            super::canvas::ViewLod,
            Arc<gpui::RenderImage>,
            Option<Arc<image::RgbImage>>,
        )>(1);
        std::thread::spawn(move || {
            let loaded = if src_full.is_none() {
                crate::page_cache::load_rgb(&disk).ok().map(Arc::new)
            } else {
                None
            };
            let Some(src) = src_full.or(loaded) else {
                return;
            };
            let crop = crate::page_cache::crop_rect_fast(&src, need.x, need.y, need.w, need.h);
            let rgb = crate::page_cache::scale_rgb(&crop, need.tex_w, need.tex_h);
            drop(crop);
            let keep_full = if is_full { None } else { Some(src) };
            let tex = mask_tool::gui::rgb_to_render_image_capped(&rgb, need.tex_w.max(need.tex_h));
            let _ = tx.send_blocking((need, tex, keep_full));
        });
        cx.spawn(async move |this, cx| {
            if let Ok((lod, tex, full)) = rx.recv().await {
                this.update(cx, |view, cx| {
                    if view.lod_gen != gen {
                        return;
                    }
                    if let Some(old) = view.render_image.take() {
                        if view
                            .fit_render_image
                            .as_ref()
                            .map(|f| !Arc::ptr_eq(f, &old))
                            .unwrap_or(true)
                        {
                            view.gpu_drop.push(old);
                        }
                    }
                    view.render_image = Some(tex);
                    view.view_lod = Some(lod);
                    view.lod_is_fit = false;
                    view.lod_pending = None;
                    if let Some(full) = full {
                        view.lod_full = Some(full);
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// 矢量页放大后按视口 point 矩形重新光栅, 不裁预览位图.
    fn sync_vector_view_lod(&mut self, cx: &mut Context<Self>) {
        let device_scale = if self.device_scale.is_finite() && self.device_scale > 0.05 {
            self.device_scale
        } else {
            1.0
        };
        let vw = f32::from(self.view_bounds.size.width);
        let vh = f32::from(self.view_bounds.size.height);
        let Some(page) = self.doc.current_page() else {
            return;
        };
        let Some(source) = page.vector.clone() else {
            return;
        };
        let Some(proxy) = page.image.clone() else {
            return;
        };
        let orig_w = page.width().max(1);
        let orig_h = page.height().max(1);
        let xform = self.xform();
        let proxy_scale = (proxy.width() as f32 / orig_w as f32)
            .max(proxy.height() as f32 / orig_h as f32)
            .max(0.0001);
        if xform.scale * device_scale <= proxy_scale * 1.02 {
            self.restore_fit_lod();
            return;
        }
        let vis =
            super::canvas::ViewLod::compute_sharp(&xform, vw, vh, orig_w, orig_h, 0.0, device_scale);
        if let Some(cur) = self.view_lod {
            if !self.lod_is_fit && cur.covers(&vis) && self.render_image.is_some() {
                return;
            }
        }
        if let Some(pending) = self.lod_pending {
            if pending.covers(&vis) {
                return;
            }
        }
        let need = super::canvas::ViewLod::compute_sharp(
            &xform, vw, vh, orig_w, orig_h, 0.22, device_scale,
        );
        self.lod_gen = self.lod_gen.wrapping_add(1);
        let gen = self.lod_gen;
        self.lod_pending = Some(need);
        let (tx, rx) =
            async_channel::bounded::<(super::canvas::ViewLod, Arc<gpui::RenderImage>)>(1);
        std::thread::spawn(move || {
            let Ok(rgb) = crate::pdf::render_vector_rect_rgb(
                &source.pdf_path,
                source.page_index,
                need.x as f32,
                need.y as f32,
                need.w as f32,
                need.h as f32,
                need.tex_w,
                need.tex_h,
            ) else {
                return;
            };
            let tex = mask_tool::gui::rgb_to_render_image_capped(&rgb, need.tex_w.max(need.tex_h));
            let _ = tx.send_blocking((need, tex));
        });
        cx.spawn(async move |this, cx| {
            if let Ok((lod, tex)) = rx.recv().await {
                this.update(cx, |view, cx| {
                    if view.lod_gen != gen {
                        return;
                    }
                    if let Some(old) = view.render_image.take() {
                        if view
                            .fit_render_image
                            .as_ref()
                            .map(|f| !Arc::ptr_eq(f, &old))
                            .unwrap_or(true)
                        {
                            view.gpu_drop.push(old);
                        }
                    }
                    view.render_image = Some(tex);
                    view.view_lod = Some(lod);
                    view.lod_is_fit = false;
                    view.lod_pending = None;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// 异步加载当前页附近窗口并释放窗外页图.
    pub(super) fn request_page_window(&mut self, cx: &mut Context<Self>) {
        self.page_load_gen = self.page_load_gen.wrapping_add(1);
        let gen = self.page_load_gen;
        let center = self.doc.current_page_index;
        let radius = self.doc.memory_window_radius();
        let n = self.doc.pages.len();
        if n == 0 {
            return;
        }
        let lo = center.saturating_sub(radius);
        let hi = (center + radius).min(n - 1);
        let mut jobs: Vec<PageWindowJob> = Vec::new();
        for i in lo..=hi {
            if self.doc.pages[i].is_vector() && self.doc.pages[i].regions.is_empty() {
                self.doc.detect_vector_page(i, true);
            } else if self.doc.pages[i].regions.is_empty() {
                if self.doc.load_detect_sidecar(i) {
                    self.doc.ensure_page_groups(i);
                }
            }
            if self.doc.pages[i].image.is_none() {
                jobs.push(PageWindowJob {
                    idx: i,
                    path: self.doc.pages[i].disk_path.clone(),
                    need_detect: self.doc.pages[i].regions.is_empty()
                        && !self.doc.pages[i].is_vector(),
                    vector: self.doc.pages[i].vector.clone(),
                });
            }
        }
        // 窗外立刻卸掉
        for i in 0..n {
            if i < lo || i > hi {
                self.doc.unload_page_image(i);
            }
        }
        if jobs.is_empty() {
            // 当前页已在内存则刷新贴图
            if self
                .doc
                .pages
                .get(center)
                .and_then(|p| p.image.as_ref())
                .is_some()
            {
                if self.pending_redetect {
                    self.flush_pending_redetect(cx);
                    return;
                }
                if self.render_image.is_none() {
                    self.refresh_render(cx);
                }
            }
            return;
        }
        let ink = self.doc.ink_threshold;
        let margin = self.doc.margin;
        let pack_lines = self.doc.staff_pack_lines;
        let pack_mode = self.doc.staff_pack_mode;
        let max_side = self.doc.display_max_side();
        let (tx, rx) = async_channel::unbounded::<(
            usize,
            Result<(u32, u32, image::RgbImage), String>,
            Option<crate::detect_cache::PageDetectFile>,
        )>();
        std::thread::spawn(move || {
            for job in jobs {
                let PageWindowJob {
                    idx,
                    path,
                    need_detect,
                    vector,
                } = job;
                if let Some(src) = vector.as_ref().filter(|_| !path.is_file()) {
                    let cap = max_side.max(64) as f32;
                    let scale = (cap / src.w_pt).min(cap / src.h_pt).clamp(0.05, 8.0);
                    let tw = (src.w_pt * scale).round().max(1.0) as u32;
                    let th = (src.h_pt * scale).round().max(1.0) as u32;
                    let display = crate::pdf::render_vector_rect_rgb(
                        &src.pdf_path,
                        src.page_index,
                        0.0,
                        0.0,
                        src.w_pt,
                        src.h_pt,
                        tw,
                        th,
                    )
                    .map(|img| (img.width(), img.height(), img));
                    let _ = tx.send_blocking((idx, display, None));
                    continue;
                }
                if need_detect {
                    let r = crate::page_cache::load_rgb(&path);
                    let detect = match &r {
                        Ok(img) => Some(crate::detect_cache::load_or_detect(
                            img, &path, ink, margin, pack_lines, pack_mode,
                        )),
                        Err(_) => crate::detect_cache::load(&path),
                    };
                    let display = r.map(|full| {
                        let (w, h) = full.dimensions();
                        (
                            w,
                            h,
                            crate::page_cache::shrink_rgb_max_owned(full, max_side),
                        )
                    });
                    let _ = tx.send_blocking((idx, display, detect));
                } else {
                    let display = crate::page_cache::load_rgb_display(&path, max_side);
                    let _ = tx.send_blocking((idx, display, None));
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Ok((idx, result, detect)) = rx.recv().await {
                this.update(cx, |view, cx| {
                    if view.page_load_gen != gen {
                        return;
                    }
                    if let Some(file) = detect {
                        if view
                            .doc
                            .pages
                            .get(idx)
                            .map(|p| p.regions.is_empty())
                            .unwrap_or(false)
                        {
                            view.doc.apply_detect_file(idx, &file);
                            view.doc.ensure_page_groups(idx);
                        }
                    }
                    if let Ok((w, h, img)) = result {
                        if let Some(page) = view.doc.pages.get_mut(idx) {
                            if !page.is_vector() {
                                page.img_w = w;
                                page.img_h = h;
                            }
                            page.image = Some(Arc::new(img));
                        }
                        view.doc.seed_region_anchors_for_page(idx);
                    }
                    if idx == view.doc.current_page_index {
                        if view.pending_redetect
                            && view
                                .doc
                                .pages
                                .get(idx)
                                .and_then(|p| p.image.as_ref())
                                .is_some()
                        {
                            view.flush_pending_redetect(cx);
                        } else {
                            view.refresh_render(cx);
                        }
                    } else {
                        cx.notify();
                    }
                })
                .ok();
            }
        })
        .detach();
    }

    /// 后台把各页 sidecar 灌进 regions, 再补齐全部输出组合.
    /// 页图像素仍只留当前 ±4; 列表/蒙版页签用的是组合数据, 不解码整本图.
    /// `detect_missing`: PDF 导入后若某页没有 sidecar, 再后台识别该页.
    pub(super) fn start_hydrate_all(&mut self, detect_missing: bool, cx: &mut Context<Self>) {
        self.hydrate_gen = self.hydrate_gen.wrapping_add(1);
        let gen = self.hydrate_gen;
        for i in 0..self.doc.pages.len() {
            if self.doc.pages[i].is_vector() && self.doc.pages[i].regions.is_empty() {
                self.doc.detect_vector_page(i, true);
            }
        }
        let jobs: Vec<(usize, PathBuf)> = self
            .doc
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.regions.is_empty() && !p.is_vector())
            .map(|(i, p)| (i, p.disk_path.clone()))
            .collect();
        if jobs.is_empty() {
            self.doc.ensure_all_page_groups();
            self.start_seed_align_anchors(cx);
            self.request_page_window(cx);
            cx.notify();
            return;
        }
        let n_jobs = jobs.len();
        self.status = format!("正在载入全部分块结果 ({n_jobs} 页)…").into();
        self.hint = self.status.clone();
        cx.notify();
        let (tx, rx) =
            async_channel::unbounded::<(usize, Option<crate::detect_cache::PageDetectFile>)>();
        std::thread::spawn(move || {
            for (idx, path) in jobs {
                let file = crate::detect_cache::load(&path);
                let _ = tx.send_blocking((idx, file));
            }
        });
        cx.spawn(async move |this, cx| {
            let mut done = 0usize;
            while let Ok((idx, file)) = rx.recv().await {
                done += 1;
                let d = done;
                this.update(cx, |view, cx| {
                    if view.hydrate_gen != gen {
                        return;
                    }
                    if let Some(file) = file {
                        if view
                            .doc
                            .pages
                            .get(idx)
                            .map(|p| p.regions.is_empty())
                            .unwrap_or(false)
                        {
                            view.doc.apply_detect_file(idx, &file);
                            view.doc.ensure_page_groups(idx);
                        }
                    }
                    if d == n_jobs || d % 16 == 0 {
                        view.status = format!("正在载入全部分块结果 {d}/{n_jobs}…").into();
                        view.hint = view.status.clone();
                        cx.notify();
                    }
                })
                .ok();
                if d % 16 == 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(4))
                        .await;
                }
            }
            this.update(cx, |view, cx| {
                if view.hydrate_gen != gen {
                    return;
                }
                view.doc.ensure_all_page_groups();
                let n = view.doc.pages.len();
                let g = view.doc.groups.len();
                view.status = format!("已载入 {n} 页, {g} 个输出组合.").into();
                view.hint = view.status.clone();
                view.request_page_window(cx);
                if detect_missing {
                    view.start_detect_missing_pages(cx);
                } else {
                    view.start_seed_align_anchors(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 仍无 regions 的页在后台识别 (只补组合, 不重置已有合并/调序).
    pub(super) fn start_detect_missing_pages(&mut self, cx: &mut Context<Self>) {
        for i in 0..self.doc.pages.len() {
            if self.doc.pages[i].is_vector() && self.doc.pages[i].regions.is_empty() {
                self.doc.detect_vector_page(i, true);
            }
        }
        let jobs: Vec<(usize, PathBuf)> = self
            .doc
            .pages
            .iter()
            .enumerate()
            .filter(|(_, p)| p.regions.is_empty() && !p.is_vector())
            .map(|(i, p)| (i, p.disk_path.clone()))
            .collect();
        if jobs.is_empty() {
            return;
        }
        let n = jobs.len();
        let ink = self.doc.ink_threshold;
        let margin = self.doc.margin;
        let pack_lines = self.doc.staff_pack_lines;
        let pack_mode = self.doc.staff_pack_mode;
        let gen = self.hydrate_gen;
        self.status = format!("部分页无缓存, 正在后台识别 ({n} 页)…").into();
        self.hint = self.status.clone();
        cx.notify();
        let (tx, rx) = async_channel::unbounded::<(usize, crate::detect_cache::PageDetectFile)>();
        std::thread::spawn(move || {
            for (idx, path) in jobs {
                match crate::page_cache::load_rgb(&path) {
                    Ok(img) => {
                        let file = crate::detect_cache::detect_and_save(
                            &img, &path, ink, margin, pack_lines, pack_mode,
                        );
                        let _ = tx.send_blocking((idx, file));
                    }
                    Err(e) => {
                        crate::trace::log(&format!("hydrate 读页 {} 失败: {e}", idx + 1));
                    }
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let mut done = 0usize;
            while let Ok((idx, file)) = rx.recv().await {
                done += 1;
                let d = done;
                this.update(cx, |view, cx| {
                    if view.hydrate_gen != gen {
                        return;
                    }
                    if view
                        .doc
                        .pages
                        .get(idx)
                        .map(|p| p.regions.is_empty())
                        .unwrap_or(false)
                    {
                        view.doc.apply_detect_file(idx, &file);
                        view.doc.ensure_page_groups(idx);
                    }
                    if d == n || d % 8 == 0 {
                        view.status = format!("后台识别进度 {d}/{n}…").into();
                        view.hint = view.status.clone();
                        cx.notify();
                    }
                })
                .ok();
                if d % 8 == 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(8))
                        .await;
                }
            }
            this.update(cx, |view, cx| {
                if view.hydrate_gen != gen {
                    return;
                }
                view.doc.ensure_all_page_groups();
                view.doc.retain_memory_window();
                let n_pages = view.doc.pages.len();
                let g = view.doc.groups.len();
                view.status = format!("已载入 {n_pages} 页, {g} 个输出组合.").into();
                view.hint = view.status.clone();
                view.after_doc_change(cx);
                view.start_seed_align_anchors(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// 保存或打开工程时驱动标题栏拖尾转圈.
    pub(super) fn start_busy_spinner(&mut self, cx: &mut Context<Self>) {
        if self.busy_spin {
            return;
        }
        self.busy_spin = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(33))
                .await;
            let cont = this
                .update(cx, |view, cx| {
                    if !view.saving && !view.opening {
                        view.busy_spin = false;
                        return false;
                    }
                    view.save_spin_phase = (view.save_spin_phase + 0.08) % 1.0;
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !cont {
                break;
            }
        })
        .detach();
    }

    /// 落盘蒙版/同步视频时间轴后, 判定是否仍有未保存改动.
    pub(super) fn refresh_dirty_from_panels(&mut self, cx: &mut Context<Self>) {
        if self.side_tool == SideTool::Mask {
            self.flush_mask_to_doc(cx);
        }
        let video_snap = self.score_video.read(cx).timeline_snapshot();
        let saved = &self.doc.video_state;
        if video_snap.video_clips != saved.video_clips
            || video_snap.fades != saved.fades
            || video_snap.audio_clips != saved.audio_clips
        {
            self.dirty = true;
        }
    }

    pub(super) fn mark_video_pool_dirty_all(&mut self) {
        self.video_pool_all_dirty = true;
        self.video_pool_dirty.clear();
        self.video_pool_needs_diff = false;
        self.mark_dirty();
    }

    pub(super) fn mark_video_pool_dirty_group(&mut self, gid: &str) {
        if !self.video_pool_all_dirty {
            self.video_pool_dirty.insert(gid.to_string());
        }
        if let Some((fp, _, _)) = self.doc.group_render_fingerprint(gid) {
            self.video_pool_sig.insert(gid.to_string(), fp);
        }
        self.mark_dirty();
    }

    /// 打开工程时记下每组现在的指纹. 之后的改动只和这份基线比.
    pub(super) fn seed_video_pool_sig(&mut self) {
        let started = Instant::now();
        self.video_pool_sig.clear();
        for group in &self.doc.groups {
            if let Some((fp, _, _)) = self.doc.group_render_fingerprint(&group.id) {
                self.video_pool_sig.insert(group.id.clone(), fp);
            }
        }
        self.video_pool_sig_ready = true;
        self.video_pool_needs_diff = false;
        crate::trace::log(&format!(
            "video_pool: 建立指纹基线 {} 组 {}ms",
            self.video_pool_sig.len(),
            started.elapsed().as_millis()
        ));
    }

    pub(super) fn pool_cache_dir(&self) -> PathBuf {
        if let Some(ref p) = self.project_path {
            crate::page_cache::project_cache_dir(p)
        } else {
            crate::page_cache::session_dir().join("pool_cache")
        }
    }

    /// 切蒙版目标 (含侧栏面板首次切入). 磁盘解码、条带裁切、分块/底色
    /// 缩略图贴图全部在后台线程; 界面线程只先挂「加载中」占位.
    /// 预览分三层画, 不在这里烧底色. `mask_sync_gen` 保证连续切换时旧
    /// 结果不会晚到覆盖新目标.
    pub(super) fn sync_mask_image(&mut self, cx: &mut Context<Self>) {
        if !self.uses_mask_canvas() {
            return;
        }
        self.mask_sync_gen = self.mask_sync_gen.wrapping_add(1);
        let gen = self.mask_sync_gen;
        if self.side_tool == SideTool::Mask {
            self.flush_mask_to_doc(cx);
        }
        let side_w = self.side_width;
        let target = self.resolve_mask_target();
        self.mask_target = target.clone();
        self.ensure_mask_active_block();
        let Some(gid) = target else {
            self.mask_tool.update(cx, |m, cx| {
                m.set_embed_side_width(side_w);
                m.clear_view("请先有可编辑的组合", cx);
            });
            return;
        };
        let label = self
            .doc
            .groups
            .iter()
            .position(|g| g.id == gid)
            .map(|i| self.doc.group_crop_label(i))
            .unwrap_or_else(|| "组合".into());
        self.mask_tool.update(cx, |m, cx| {
            m.set_embed_side_width(side_w);
            m.begin_preview_load(format!("正在生成「{label}」预览…"), cx);
        });
        self.spawn_mask_preview(gen, gid, label, false, cx);
    }

    /// 对齐/全局撤重后刷新当前蒙版预览, 不 `invalidate_session`, 以免冲掉撤重栈.
    ///
    /// 与 `sync_mask_image` 同一套后台生成套路 (谱表锚点扫描 + 各分块/
    /// 底色缩略图贴图全部挪到后台线程), 复用同一个 `mask_sync_gen`
    /// 代次判重, 避免全局对齐/撤重这类批量操作后卡在界面线程上.
    pub(super) fn refresh_mask_preview_keep_history(&mut self, cx: &mut Context<Self>) {
        if self.side_tool != SideTool::Mask {
            return;
        }
        let Some(gid) = self.mask_target.clone() else {
            return;
        };
        let label = self
            .doc
            .groups
            .iter()
            .position(|g| g.id == gid)
            .map(|i| self.doc.group_crop_label(i))
            .unwrap_or_else(|| "组合".into());
        self.mask_sync_gen = self.mask_sync_gen.wrapping_add(1);
        let gen = self.mask_sync_gen;
        self.spawn_mask_preview(gen, gid, label, true, cx);
    }

    /// 收集廉价快照后把解码/裁切/缩略图贴图全部丢到后台.
    /// `keep_history`: 对齐/撤重后刷新, 不 `clear_view`, 用
    /// `replace_layered_preview` 保住撤重栈.
    fn spawn_mask_preview(
        &mut self,
        gen: u64,
        gid: String,
        label: String,
        keep_history: bool,
        cx: &mut Context<Self>,
    ) {
        let side_w = self.side_width;
        let members = collect_mask_preview_members(&self.doc, &gid);
        if members.is_empty() {
            if !keep_history {
                self.mask_tool.update(cx, |m, cx| {
                    m.set_embed_side_width(side_w);
                    m.clear_view("无法拼合该组合", cx);
                });
            }
            return;
        }
        let ink_threshold = self.doc.ink_threshold;
        let block_layout = self.doc.get_block_layout(&gid).to_vec();
        self.last_synced_block_layout = block_layout.clone();
        let heights_meta = self.doc.group_member_heights(&gid);
        let intended = self.intended_voff_target(&gid, &heights_meta, &block_layout);
        self.last_synced_voff_target = intended;
        let mask_prefs = self.doc.mask_prefs.clone();
        let guides = self.doc.get_group_guides(&gid);
        let bg_applied = self.doc.bg_enabled;
        let bg_gen = self.doc.bg_gen;
        let bg_aspect_w = self.doc.bg_aspect_w;
        let bg_aspect_h = self.doc.bg_aspect_h;
        let sheet_w = self.doc.group_sheet_width(&gid);
        let cached_bg_tile = if self.doc.bg_enabled {
            self.cached_bg_tile(bg_gen, bg_aspect_w, bg_aspect_h, sheet_w)
        } else {
            None
        };
        let (bg_src_w, bg_src_h) = if let Some(t) = cached_bg_tile.as_ref() {
            (t.src_width, t.src_height)
        } else {
            self.doc.bg_src_size().unwrap_or((0, 0))
        };
        let bg_solid = self.doc.bg_solid;
        let compute_bg_tile = bg_applied
            && cached_bg_tile.is_none()
            && (self.doc.bg_image.is_some() || bg_solid.is_some());
        let bg_image = if compute_bg_tile && bg_solid.is_none() {
            self.doc.bg_image.clone()
        } else {
            None
        };
        let voff_shift = self.doc.get_group_voff_shift(&gid);
        let doc_masks = self.doc.get_group_masks(&gid).to_vec();
        let display_max_side = self.doc.display_max_side();
        let spread = self.doc.is_spread();
        let spread_ui = spread;
        let piece_widths: Vec<(String, u32)> = self
            .doc
            .group_member_sizes(&gid)
            .into_iter()
            .map(|(id, w, _)| (id, w))
            .collect();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let result = build_mask_preview(
                members,
                ink_threshold,
                block_layout.clone(),
                bg_applied,
                bg_image,
                bg_solid,
                bg_src_w,
                bg_src_h,
                bg_aspect_w,
                bg_aspect_h,
                voff_shift,
                compute_bg_tile,
                display_max_side,
                spread,
            );
            let _ = tx.send_blocking((result, block_layout));
        });
        cx.spawn(async move |this, cx| {
            let Ok((result, block_layout)) = rx.recv().await else {
                return;
            };
            this.update(cx, |view, cx| {
                if view.mask_sync_gen != gen {
                    return;
                }
                let built = match result {
                    Ok(b) => b,
                    Err(e) => {
                        if !keep_history {
                            view.mask_tool.update(cx, |m, cx| {
                                m.set_embed_side_width(side_w);
                                m.clear_view(e, cx);
                            });
                        }
                        return;
                    }
                };
                for (idx, orig_w, orig_h, img) in built.loaded_pages {
                    if let Some(page) = view.doc.pages.get_mut(idx) {
                        if let Some(src) = page.vector.as_ref() {
                            let (lw, lh) = src.logical_size();
                            page.img_w = lw;
                            page.img_h = lh;
                        } else {
                            page.img_w = orig_w;
                            page.img_h = orig_h;
                        }
                        if page.image.is_none() {
                            page.image = Some(img);
                        }
                    }
                    view.doc.seed_region_anchors_for_page(idx);
                }
                let heights: Vec<(String, u32)> = built
                    .piece_sizes
                    .iter()
                    .map(|(rid, _, h)| (rid.clone(), *h))
                    .collect();
                view.block_piece_sizes = built.piece_sizes;
                view.mask_preview_hoff = built.hoff;
                view.mask_preview_voff = built.voff;
                if let Some(t) = built.bg_tile.clone() {
                    let sw = t.width; // 裁切画布宽 == 谱面宽 (按宽定高)
                    view.bg_tile_cache = Some((bg_gen, sw, t));
                }
                let bg_tile = cached_bg_tile.or(built.bg_tile);
                let masks: Vec<MaskRect> = doc_masks
                    .into_iter()
                    .map(|mut m| {
                        m.translate(built.hoff as i32, built.voff as i32);
                        m
                    })
                    .collect();
                view.mask_tool.update(cx, |m, cx| {
                    m.set_embed_side_width(side_w);
                    if keep_history {
                        m.replace_layered_preview(
                            built.canvas_w,
                            built.canvas_h,
                            masks,
                            guides,
                            cx,
                        );
                    } else {
                        m.load_layered_preview(
                            built.canvas_w,
                            built.canvas_h,
                            gid,
                            masks,
                            guides,
                            &label,
                            cx,
                        );
                    }
                    m.apply_color_prefs(mask_prefs);
                    m.set_spread(spread_ui, piece_widths);
                    m.set_block_geometry(heights, block_layout, built.hoff, built.voff);
                    m.set_voff_target(intended);
                    m.set_piece_staff_ys(built.piece_ys);
                    m.set_block_tiles(built.tiles, bg_tile);
                    m.set_bg_applied(bg_applied);
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 精确算出「组合分块」当前布局应该写入的 `DocState::group_voff_shift`,
    /// 使得 `apply_bg::process::natural_voff(拼合图高度) + group_voff_shift
    /// == voff_target` (`MaskToolApp::voff_target` 表达的"目标纵向位置",
    /// 见其字段文档). 不假设这个关系随拼合图高度变化是线性的——拼合图
    /// 高度跨越 `apply_bg::process::frame_size` 按宽/按高定形的切换分界点
    /// 前后并不成立, 这里直接用真实宽高比重算, 保证:
    /// - 拖动结束/撤销/重做后, "未被这次改动波及的块" 的绝对位置在底色
    ///   居中合成后依然精确不变 (无论拼合图高度是否跨越了切换分界点);
    /// - 撤销/重做直接回滚 `voff_target` (随 `UndoSnapshot` 一起, 不额外
    ///   处理), 这里对同一个 `voff_target` 结合*当时*的布局重新精确反算
    ///   出的 `group_voff_shift` 与原来完全一致, 不会残留误差.
    fn resolve_group_voff_shift(
        &self,
        layout: &[mask_tool::layout::BlockAdjust],
        voff_target: i64,
    ) -> i64 {
        if !self.doc.bg_enabled {
            return 0;
        }
        let Some((bw, bh)) = self.doc.bg_src_size() else {
            return 0;
        };
        if self.block_piece_sizes.is_empty() {
            return 0;
        }
        let heights: Vec<(String, u32)> = self
            .block_piece_sizes
            .iter()
            .map(|(rid, _, h)| (rid.clone(), *h))
            .collect();
        let (sw, sh) = if self.doc.is_spread() {
            let sizes: Vec<(String, u32, u32)> = self
                .block_piece_sizes
                .iter()
                .map(|(id, w, h)| (id.clone(), *w, *h))
                .collect();
            let (_, w, h) = mask_tool::layout::spread_layout(&sizes, layout);
            (w, h)
        } else {
            let sw = self
                .block_piece_sizes
                .iter()
                .map(|(_, w, _)| *w)
                .max()
                .unwrap_or(1);
            let sh = mask_tool::layout::sheet_height(&heights, layout);
            (sw, sh)
        };
        let natural = apply_bg::process::natural_voff(
            sw,
            sh,
            bw,
            bh,
            self.doc.bg_aspect_w,
            self.doc.bg_aspect_h,
        );
        voff_target - natural
    }

    /// 文档里存的是 `voff_shift`; 蒙版工具要的是 `voff_target =
    /// natural + shift`. 对齐后不能再用合成预览的显示 voff 当目标,
    /// 否则会把已经折进布局的留白再算一遍, 全局对齐就会整体偏移.
    fn intended_voff_target(
        &self,
        gid: &str,
        heights: &[(String, u32)],
        layout: &[mask_tool::layout::BlockAdjust],
    ) -> i64 {
        if !self.doc.bg_enabled {
            return 0;
        }
        let Some((bw, bh)) = self.doc.bg_src_size() else {
            return 0;
        };
        if heights.is_empty() {
            return 0;
        }
        let sw = self.doc.group_sheet_width(gid);
        let sh = if self.doc.is_spread() {
            self.doc.spread_sheet_size(gid).1
        } else {
            mask_tool::layout::sheet_height(heights, layout)
        };
        let natural = apply_bg::process::natural_voff(
            sw,
            sh,
            bw,
            bh,
            self.doc.bg_aspect_w,
            self.doc.bg_aspect_h,
        );
        natural + self.doc.get_group_voff_shift(gid)
    }

    /// 蒙版拖动分块时 (`MaskToolApp::block_layout` 逐帧变化): 拖动过程中
    /// 只把布局写回文档, 画面由蒙版工具用已缓存的分块 GPU 贴图跟手绘制.
    /// 底色 / 组合 / 画迹始终分三层显示, 松手后不必再拼一张含底色的整图.
    pub(super) fn sync_block_layout_from_mask_tool(
        &mut self,
        mt: &Entity<MaskToolApp>,
        cx: &mut Context<Self>,
    ) {
        if self.side_tool != SideTool::Mask {
            return;
        }
        let Some(gid) = self.mask_target.clone() else {
            return;
        };
        let dragging = mt.read(cx).is_block_dragging();
        let has_tiles = mt.read(cx).has_block_tiles();
        let active = mt.read(cx).selected_block_id().map(|s| s.to_string());
        if active.is_some() && active != self.mask_active_block_id {
            self.mask_active_block_id = active;
            self.scroll_mask_block_list_to_active();
            cx.notify();
        }
        let layout = mt.read(cx).block_layout_clone();
        let voff_target = mt.read(cx).voff_target();
        let (cur_hoff, cur_voff) = mt.read(cx).preview_offsets();
        let drag_ended = self.block_drag_was_active && !dragging;
        self.block_drag_was_active = dragging;
        if layout == self.last_synced_block_layout
            && voff_target == self.last_synced_voff_target
            && !drag_ended
        {
            if dragging {
                self.mask_preview_hoff = cur_hoff;
                self.mask_preview_voff = cur_voff;
            }
            return;
        }
        self.last_synced_block_layout = layout.clone();
        self.last_synced_voff_target = voff_target;
        let voff_shift = self.resolve_group_voff_shift(&layout, voff_target);
        self.doc.set_block_layout(&gid, layout);
        self.doc.set_group_voff_shift(&gid, voff_shift);
        // 先跟蒙版工具当前画布对齐 (拖动中的 live geom, 或撤重刚还原的
        // geom). 预览始终用三层贴图, 不必再拼一张含底色的整图回填.
        self.mask_preview_hoff = cur_hoff;
        self.mask_preview_voff = cur_voff;
        if has_tiles {
            if !dragging {
                mt.update(cx, |m, _| m.release_block_tile_preview());
                self.mark_video_pool_dirty_group(&gid);
            }
            return;
        }
        mt.update(cx, |m, _| m.release_block_tile_preview());
    }

    pub(super) fn resolve_mask_target(&self) -> Option<String> {
        if let Some(ref id) = self.doc.active_group_id {
            if self.doc.groups.iter().any(|g| &g.id == id) {
                return Some(id.clone());
            }
        }
        if let Some(ref id) = self.mask_target {
            if self.doc.groups.iter().any(|g| &g.id == id) {
                return Some(id.clone());
            }
        }
        self.doc.groups.first().map(|g| g.id.clone())
    }

    pub(super) fn flush_mask_to_doc(&mut self, cx: &mut Context<Self>) {
        let Some(gid) = self.mask_target.clone() else {
            return;
        };
        let (masks, prefs, block_layout, voff_target, guides) =
            self.mask_tool.update(cx, |m, _| {
                (
                    m.masks_clone(),
                    m.color_prefs(),
                    m.block_layout_clone(),
                    m.voff_target(),
                    m.guides_clone(),
                )
            });
        let (hoff, voff) = (self.mask_preview_hoff, self.mask_preview_voff);
        let masks: Vec<MaskRect> = masks
            .into_iter()
            .map(|mut m| {
                m.translate(-(hoff as i32), -(voff as i32));
                m
            })
            .collect();
        let voff_shift = self.resolve_group_voff_shift(&block_layout, voff_target);
        // 关窗 / 切页签也会 flush; 内容没变时不能把工程标脏, 否则刚保存完
        // 退出仍会弹出未保存.
        let masks_changed = masks.as_slice() != self.doc.get_group_masks(&gid);
        let guides_changed = guides != self.doc.get_group_guides(&gid);
        let layout_changed =
            block_layout_effectively_differs(&block_layout, self.doc.get_block_layout(&gid));
        let voff_changed = voff_shift != self.doc.get_group_voff_shift(&gid);
        let prefs_changed = prefs != self.doc.mask_prefs.clone().clamp();
        if masks_changed {
            self.doc.set_group_masks(&gid, masks);
        }
        if guides_changed {
            self.doc.set_group_guides(&gid, guides);
        }
        if layout_changed {
            self.doc.set_block_layout(&gid, block_layout.clone());
        }
        if voff_changed {
            self.doc.set_group_voff_shift(&gid, voff_shift);
        }
        if prefs_changed {
            self.doc.mask_prefs = prefs.clone();
            config::remember_mask_prefs(&prefs);
        }
        if masks_changed || layout_changed || voff_changed {
            self.mark_video_pool_dirty_group(&gid);
        } else if guides_changed || prefs_changed {
            self.mark_dirty();
        }
    }

    /// 蒙版侧「导出本页」: 预览是三层贴图, 这里才按终稿拼合 (蒙版 + 底色).
    pub(super) fn export_mask_group_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.flush_mask_to_doc(cx);
        let Some(gid) = self.mask_target.clone() else {
            self.mask_tool.update(cx, |m, cx| {
                m.set_status_text("没有可导出的组合", cx);
            });
            return;
        };
        let job = self.doc.prepare_group_render_job(&gid);
        self.doc.retain_memory_window();
        let Some(job) = job else {
            self.mask_tool.update(cx, |m, cx| {
                m.set_status_text("无法拼合该组合", cx);
            });
            return;
        };
        self.mask_tool.update(cx, |m, cx| {
            m.set_status_text("正在导出…", cx);
        });
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let result = job.render().and_then(|rgb| {
                let format = match path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("jpg") | Some("jpeg") => image::ImageFormat::Jpeg,
                    _ => image::ImageFormat::Png,
                };
                rgb.save_with_format(&path, format)
                    .map_err(|e| format!("保存失败: {e}"))?;
                Ok(path)
            });
            let _ = tx.send_blocking(result);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            this.update(cx, |view, cx| {
                view.mask_tool.update(cx, |m, cx| match result {
                    Ok(p) => m.set_status_text(format!("已保存: {}", p.display()), cx),
                    Err(e) => m.set_status_text(e, cx),
                });
            })
            .ok();
        })
        .detach();
    }

    /// `scroll_other`: 点顶部页签时滚侧栏列表定位; 点侧栏自身则两边都不滚.
    pub(super) fn set_mask_target(
        &mut self,
        group_id: String,
        scroll_other: bool,
        cx: &mut Context<Self>,
    ) {
        let ix = self.doc.groups.iter().position(|g| g.id == group_id);
        if self.mask_target.as_ref() != Some(&group_id) {
            self.flush_mask_to_doc(cx);
            self.doc.active_group_id = Some(group_id);
            self.mask_tool.update(cx, |m, cx| m.clear_view("", cx));
            self.mask_target = None;
            self.sync_mask_image(cx);
            if scroll_other {
                self.scroll_mask_block_list_to_active();
            }
        }
        if let Some(ix) = ix {
            self.reveal_mask_tab_neighbors(ix);
        }
        cx.notify();
    }

    pub(super) fn set_side_tool(
        &mut self,
        tool: SideTool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.photo_open() {
            // 点当前这一栏只退出修图. 点别的栏, 退出后进入那一栏.
            // 蒙版里的修图当前就是蒙版; 底色修图当前是底色, 点蒙版也要切过去.
            let next = if tool == self.side_tool {
                None
            } else {
                Some(tool)
            };
            self.request_leave_photo(next, window, cx);
            return;
        }
        if self.side_tool == tool {
            return;
        }
        let switch_started = Instant::now();
        let switch_from = self.side_tool;
        if self.side_tool == SideTool::Mask {
            self.flush_mask_to_doc(cx);
        }
        if self.side_tool == SideTool::Project {
            self.mask_tool.update(cx, |m, cx| {
                m.set_preview_only(false);
                m.set_host_pick_armed(false, cx);
            });
            self.bg.eyedropper_armed = false;
            self.bg.pick_open = false;
            self.bg.batch_open = false;
        }
        let was_mask_canvas = self.uses_mask_canvas();
        let leaving_crop = self.side_tool == SideTool::Crop && tool != SideTool::Crop;
        let leaving_project = self.side_tool == SideTool::Project && tool != SideTool::Project;
        let leaving_video = self.side_tool == SideTool::Video && tool != SideTool::Video;
        self.side_tool = tool;
        // 离开蒙版/底色时丢掉还在跑的预览线程, 避免和视频池终稿抢 CPU/内存.
        if was_mask_canvas && !self.uses_mask_canvas() {
            self.mask_sync_gen = self.mask_sync_gen.wrapping_add(1);
            self.mask_tool.update(cx, |m, _| m.drop_preview_pixels());
            self.bg_tile_cache = None;
        }
        if leaving_crop {
            if let Some(full) = self.lod_full.take() {
                std::thread::spawn(move || drop(full));
            }
        }
        if leaving_project {
            self.drop_bg_full_pixels(cx);
        }
        if leaving_video {
            self.score_video
                .update(cx, |v, _| v.drop_preview_textures());
        }
        match tool {
            SideTool::Crop => {
                // 回到分块: 定位到当前蒙版组合所在页并选中该组
                self.restore_crop_from_mask_target(cx);
                self.scroll_page_tabs_to_index(self.doc.current_page_index);
                self.focus_handle.focus(window, cx);
                self.status = "分块工具".into();
                self.hint = format!(
                    "拖入/打开图片、PDF 或工程. {}S 保存工程.",
                    apply_bg::primary_mod()
                )
                .into();
            }
            SideTool::Mask => {
                self.mask_tool.update(cx, |m, _| m.set_preview_only(false));
                self.mask_target = None;
                self.mask_tool.update(cx, |m, cx| m.clear_view("", cx));
                self.sync_mask_image(cx);
                self.scroll_mask_lists_to_active();
                let handle = self.mask_tool.read(cx).focus_handle_ref().clone();
                handle.focus(window, cx);
                self.status = "蒙版工具".into();
                self.hint = format!(
                    "蒙版编辑当前组合的拼合图. 标签切换组合; {}A 全选蒙版.",
                    apply_bg::primary_mod()
                )
                .into();
            }
            SideTool::Project => {
                self.mask_tool.update(cx, |m, _| m.set_preview_only(true));
                self.mask_target = None;
                self.mask_tool.update(cx, |m, cx| m.clear_view("", cx));
                self.sync_mask_image(cx);
                self.scroll_mask_lists_to_active();
                self.focus_handle.focus(window, cx);
                self.status = "底色".into();
                self.hint =
                    "左侧预览当前组合, 滚轮切换. 在右侧导入底色图或指定纯色, 然后应用.".into();
            }
            SideTool::Video => {
                self.score_video
                    .read(cx)
                    .focus_handle_ref()
                    .clone()
                    .focus(window, cx);
                self.status = "视频工具".into();
                self.hint =
                    "N 插入下一张组合 | W 刷入下一张 | X 交叠下一张 (有选区则按选区, 否则跟播放头 1 秒) | 空格播放/暂停 | ←→ 快退快进 | I/O 标记淡入淡出."
                        .into();
                self.sync_video_pool(cx);
            }
        }
        if crate::trace::enabled() {
            self.emit_memory("side-tool", false, cx);
        }
        crate::trace::log(&format!(
            "side-tool {switch_from:?} -> {tool:?} {}ms",
            switch_started.elapsed().as_millis()
        ));
        cx.notify();
    }

    /// 把「输出组合」渲染为终稿写入工程旁持久缓存, 再同步给视频素材池 (LRU 热加载).
    ///
    /// 先用磁盘缓存的 PNG 头立刻填池 (预览马上有画面), 再只对脏/缺失的组合
    /// 后台重渲, 每完成一个分片就 `upsert` 进池. 原先要等全部 chunk 结束才
    /// `set_pool`, 任一组合卡住或 `job.render` panic 就会一直黑屏、素材池 0 张.
    pub(super) fn sync_video_pool(&mut self, cx: &mut Context<Self>) {
        self.video_sync_gen = self.video_sync_gen.wrapping_add(1);
        let gen = self.video_sync_gen;
        let group_ids: Vec<String> = self.doc.groups.iter().map(|g| g.id.clone()).collect();
        let (aw, ah) = (self.doc.bg_aspect_w, self.doc.bg_aspect_h);
        let fade_bg = self
            .doc
            .bg_solid
            .unwrap_or_else(|| sample_paper_rgb(self.doc.bg_image.as_deref()));
        self.score_video.update(cx, |v, _| {
            v.set_aspect(aw, ah);
            v.set_fade_bg_rgb(fade_bg);
        });
        if group_ids.is_empty() {
            self.score_video.update(cx, |v, cx| {
                v.set_pool(Vec::new(), cx);
                v.set_pool_status("", cx);
            });
            return;
        }
        let cache_root = self.pool_cache_dir().join("pool");
        let all_dirty = self.video_pool_all_dirty;
        let mut dirty_set = self.video_pool_dirty.clone();
        let hot: Vec<String> = self
            .score_video
            .read(cx)
            .timeline_snapshot()
            .video_clips
            .iter()
            .map(|clip| clip.0.clone())
            .collect();
        let snap_started = Instant::now();
        // 底色这类全局变化要核每一组. 复制/插入/蒙版只把 needs_diff 留下,
        // 这里和打开时的基线比一次, 变过的组才进入 dirty_set.
        let mut computed: HashMap<String, (u64, u64, Vec<PathBuf>)> = HashMap::new();
        if self.video_pool_needs_diff || all_dirty {
            let mut next_sig = HashMap::new();
            for group in &self.doc.groups {
                let Some((mem, pixel, files)) = self.doc.group_render_fingerprint(&group.id) else {
                    continue;
                };
                if self.video_pool_needs_diff && !all_dirty {
                    let changed = if self.video_pool_sig_ready {
                        self.video_pool_sig.get(&group.id).copied() != Some(mem)
                    } else {
                        true
                    };
                    if changed {
                        dirty_set.insert(group.id.clone());
                    }
                }
                next_sig.insert(group.id.clone(), mem);
                computed.insert(group.id.clone(), (mem, pixel, files));
            }
            self.video_pool_sig = next_sig;
            self.video_pool_sig_ready = true;
            self.video_pool_needs_diff = false;
            self.video_pool_dirty = dirty_set.clone();
        } else {
            for gid in &dirty_set {
                let Some((mem, pixel, files)) = self.doc.group_render_fingerprint(gid) else {
                    continue;
                };
                self.video_pool_sig.insert(gid.clone(), mem);
                computed.insert(gid.clone(), (mem, pixel, files));
            }
        }
        let snaps: Vec<PoolSnap> = group_ids
            .iter()
            .enumerate()
            .map(|(idx, gid)| {
                let label = self
                    .doc
                    .groups
                    .get(idx)
                    .map(|g| g.display_name(idx))
                    .unwrap_or_else(|| gid.clone());
                let force = all_dirty || dirty_set.contains(gid);
                let (mem_fp, pixel_fp, files) = computed
                    .remove(gid)
                    .map(|(mem, pixel, files)| (Some(mem), Some(pixel), files))
                    .unwrap_or((None, None, Vec::new()));
                PoolSnap {
                    gid: gid.clone(),
                    label,
                    cache_path: cache_root.join(format!("{gid}.png")),
                    mem_fp,
                    pixel_fp,
                    files,
                    force,
                }
            })
            .collect();
        let refresh_n = snaps.iter().filter(|snap| snap.force).count();
        crate::trace::log(&format!(
            "video_pool: 主线程快照 {} 组, 待核 {} 组, {}ms (all_dirty={all_dirty})",
            snaps.len(),
            refresh_n,
            snap_started.elapsed().as_millis()
        ));
        self.status = "视频工具 (正在读取素材缓存…)".into();
        self.score_video.update(cx, |v, cx| {
            v.set_pool_status("正在读取素材缓存…", cx);
        });
        let live: HashSet<String> = group_ids.iter().cloned().collect();

        let peak = {
            let page = self
                .doc
                .pages
                .first()
                .map(|p| p.estimated_full_bytes())
                .unwrap_or(64 * 1024 * 1024);
            let max_sw = self.doc.pages.iter().map(|p| p.width()).max().unwrap_or(1);
            let (pw, ph) =
                apply_bg::process::page_size(max_sw, self.doc.bg_aspect_w, self.doc.bg_aspect_h);
            let bg_page = pw as u64 * ph as u64 * 3;
            page.saturating_mul(2).saturating_add(bg_page)
        };
        let conc = crate::page_cache::concurrency_for_peak(peak.max(128 * 1024 * 1024));

        let index_path = cache_root.join("index.json");
        cx.spawn(async move |this, cx| {
            let (tx, rx) = async_channel::bounded::<PoolScan>(1);
            std::thread::spawn(move || {
                let scan = scan_pool_cache(&cache_root, &snaps, &live, &hot);
                let _ = tx.send_blocking(scan);
            });
            let Ok(scan) = rx.recv().await else {
                return;
            };
            let PoolScan {
                cached,
                rebuild,
                fps,
                pixels,
            } = scan;
            let cached_n = cached.len();
            let rebuild_n = rebuild.len();
            let proceed = this
                .update(cx, |view, cx| {
                    if view.video_sync_gen != gen {
                        return false;
                    }
                    view.score_video.update(cx, |v, cx| {
                        v.set_pool(cached, cx);
                        if rebuild_n == 0 {
                            v.set_pool_status("", cx);
                        } else {
                            v.set_pool_status(format!("正在更新 {rebuild_n} 张…"), cx);
                        }
                    });
                    if rebuild_n == 0 {
                        view.video_pool_all_dirty = false;
                        view.video_pool_dirty.clear();
                        view.status = format!("视频工具 (素材 {cached_n} 张)").into();
                    } else {
                        view.status = if cached_n > 0 {
                            format!("视频工具 (已显示缓存 {cached_n} 张, 后台更新 {rebuild_n} 张)")
                                .into()
                        } else {
                            format!("视频工具 (正在生成素材 0/{rebuild_n})").into()
                        };
                    }
                    cx.notify();
                    rebuild_n > 0
                })
                .unwrap_or(false);
            if !proceed {
                return;
            }
            let rebuild_ids = rebuild;
            let mut done = 0usize;
            let total = rebuild_ids.len();
            for (chunk_i, chunk) in rebuild_ids.chunks(conc.max(1)).enumerate() {
                if chunk_i > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(1))
                        .await;
                }
                crate::trace::log(&format!(
                    "video_pool: 开始 chunk {} ({} 组)",
                    chunk_i + 1,
                    chunk.len()
                ));
                let gathered = this.update(cx, |view, _| {
                    if view.video_sync_gen != gen {
                        return None;
                    }
                    let mut out = Vec::with_capacity(chunk.len());
                    for gid in chunk {
                        let Some(idx) = view.doc.groups.iter().position(|g| &g.id == gid) else {
                            continue;
                        };
                        let label = view.doc.groups[idx].display_name(idx);
                        let cache_path = index_path
                            .parent()
                            .unwrap_or(std::path::Path::new("."))
                            .join(format!("{gid}.png"));
                        let job = view.doc.prepare_group_render_job_from_disk(gid);
                        out.push(VideoPoolRebuildEntry {
                            gid: gid.clone(),
                            label,
                            cache_path,
                            job,
                            fp: fps.get(gid).copied(),
                            pixel: pixels.get(gid).copied(),
                        });
                    }
                    Some(out)
                });
                let Ok(Some(mut gathered)) = gathered else {
                    crate::trace::log(&format!(
                        "video_pool: chunk {} 结束 cancelled=true",
                        chunk_i + 1
                    ));
                    return;
                };
                let (tx, rx) = async_channel::bounded(1);
                let index_for_chunk = index_path.clone();
                std::thread::spawn(move || {
                    crate::page_cache::set_background_thread_priority();
                    precrop_pool_bg_pages(&mut gathered);
                    let mut chunk_items = Vec::with_capacity(gathered.len());
                    for entry in gathered {
                        let VideoPoolRebuildEntry {
                            gid,
                            label,
                            cache_path,
                            job,
                            fp,
                            pixel,
                        } = entry;
                        let mut item = None;
                        if let Some(job) = job {
                            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                job.render()
                            })) {
                                Ok(Ok(rgb)) => {
                                    if crate::page_cache::save_rgb_png_fast(&rgb, &cache_path)
                                        .is_ok()
                                    {
                                        let prev =
                                            crate::page_cache::pool_preview_jpeg(&cache_path);
                                        let _ = crate::page_cache::save_rgb_preview_jpeg(
                                            &rgb, &prev, 2048,
                                        );
                                        item = Some(MaterialItem {
                                            group_id: gid.clone(),
                                            label: label.clone().into(),
                                            width: rgb.width(),
                                            height: rgb.height(),
                                            cache_path: cache_path.clone(),
                                        });
                                    } else {
                                        crate::trace::log(&format!(
                                            "video_pool: {gid} 写入缓存失败"
                                        ));
                                    }
                                }
                                Ok(Err(e)) => {
                                    crate::trace::log(&format!(
                                        "video_pool: {gid} render 失败: {e}"
                                    ));
                                }
                                Err(_) => {
                                    crate::trace::log(&format!(
                                        "video_pool: {gid} render panic, 跳过"
                                    ));
                                }
                            }
                        } else {
                            crate::trace::log(&format!("video_pool: {gid} 无成员片段, 跳过渲染"));
                        }
                        if item.is_none() {
                            if let Some((w, h)) =
                                crate::page_cache::png_file_dimensions(&cache_path)
                            {
                                item = Some(MaterialItem {
                                    group_id: gid.clone(),
                                    label: label.into(),
                                    width: w,
                                    height: h,
                                    cache_path,
                                });
                            } else {
                                crate::trace::log(&format!(
                                    "video_pool: {gid} 无缓存且渲染失败, 跳过"
                                ));
                            }
                        }
                        if let Some(it) = item {
                            remember_pool_index(
                                &index_for_chunk,
                                &it.group_id,
                                it.width,
                                it.height,
                                fp,
                                pixel,
                            );
                            chunk_items.push(it);
                        }
                    }
                    let _ = tx.send_blocking(chunk_items);
                });
                let Ok(chunk_items) = rx.recv().await else {
                    crate::trace::log(&format!(
                        "video_pool: chunk {} 工作线程通道关闭",
                        chunk_i + 1
                    ));
                    return;
                };
                done += chunk.len();
                let still_current = this
                    .update(cx, |view, cx| {
                        if view.video_sync_gen != gen {
                            return false;
                        }
                        view.score_video.update(cx, |v, cx| {
                            v.upsert_pool_items(chunk_items, &group_ids, cx);
                            if done < total {
                                v.set_pool_status(format!("正在更新 {done}/{total}…"), cx);
                            }
                        });
                        let n = view.score_video.read(cx).pool_len();
                        view.status = format!("视频工具 (素材 {n} 张, 更新 {done}/{total})").into();
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                crate::trace::log(&format!(
                    "video_pool: chunk {} 结束 cancelled={}",
                    chunk_i + 1,
                    !still_current
                ));
                if !still_current {
                    return;
                }
            }
            crate::trace::log("video_pool: 全部 chunk 完成, 写回素材池");
            this.update(cx, |view, cx| {
                if view.video_sync_gen == gen {
                    view.video_pool_all_dirty = false;
                    view.video_pool_dirty.clear();
                    let n = view.score_video.read(cx).pool_len();
                    view.score_video
                        .update(cx, |v, cx| v.set_pool_status("", cx));
                    view.status = format!("视频工具 (素材 {n} 张)").into();
                    cx.notify();
                }
            })
            .ok();
            crate::mem::release_unused_to_os();
        })
        .detach();
    }

    /// 从蒙版目标恢复分块页签与选中组合.
    pub(super) fn restore_crop_from_mask_target(&mut self, cx: &mut Context<Self>) {
        let gid = self
            .mask_target
            .clone()
            .or_else(|| self.doc.active_group_id.clone());
        let Some(gid) = gid else {
            return;
        };
        self.doc.active_group_id = Some(gid.clone());
        let Some(g) = self.doc.groups.iter().find(|g| g.id == gid).cloned() else {
            return;
        };
        self.doc.selected_region_ids = g.region_ids.iter().cloned().collect();
        if let Some(rid) = g.region_ids.first() {
            if let Some((pi, _)) = self.doc.find_region(rid) {
                if pi != self.doc.current_page_index {
                    self.switch_page(pi, cx);
                    self.scroll_group_list_to_active();
                    return;
                }
            }
        }
        self.scroll_group_list_to_active();
        cx.notify();
    }

    pub(super) fn after_doc_change(&mut self, cx: &mut Context<Self>) {
        self.cancel_align_all();
        self.doc.prune_dangling_groups_if_hydrated();
        self.doc.sync_group_colors();
        self.doc.seed_guide_defaults();
        self.mark_dirty();
        self.video_pool_needs_diff = true;
        // 若当前页尺寸变了不必重渲整图, 但区域会重绘
        if let Some(page) = self.doc.current_page() {
            if page.width() != self.img_w || page.height() != self.img_h {
                self.refresh_render(cx);
                return;
            }
        } else {
            self.retire_current_render_image();
            self.img_w = 0;
            self.img_h = 0;
        }
        if self.uses_mask_canvas() {
            if self.side_tool == SideTool::Mask {
                self.flush_mask_to_doc(cx);
            }
            self.mask_tool.update(cx, |m, cx| m.clear_view("", cx));
            self.mask_target = None;
            self.sync_mask_image(cx);
        }
        cx.notify();
    }
}

/// 与 `DocState::set_block_layout` 一致: 全是空操作等价于未设置.
fn block_layout_effectively_differs(
    new: &[mask_tool::layout::BlockAdjust],
    stored: &[mask_tool::layout::BlockAdjust],
) -> bool {
    let new_live = new.iter().any(|a| !a.is_noop());
    let stored_live = stored.iter().any(|a| !a.is_noop());
    match (new_live, stored_live) {
        (false, false) => false,
        (true, true) => new != stored,
        _ => true,
    }
}

#[cfg(test)]
mod layout_diff_tests {
    use super::block_layout_effectively_differs;
    use mask_tool::layout::BlockAdjust;

    fn adj(id: &str, extra_top: i32) -> BlockAdjust {
        BlockAdjust {
            region_id: id.into(),
            extra_top,
            extra_bottom: 0,
            extra_left: 0,
            extra_right: 0,
            gap_before: 0,
            gap_after: 0,
            shift_x: 0,
            shift_y: 0,
        }
    }

    #[test]
    fn empty_and_all_noop_layouts_are_the_same() {
        assert!(!block_layout_effectively_differs(&[], &[]));
        assert!(!block_layout_effectively_differs(&[adj("a", 0)], &[]));
        assert!(!block_layout_effectively_differs(&[], &[adj("a", 0)]));
    }

    #[test]
    fn live_layout_differs_from_empty() {
        assert!(block_layout_effectively_differs(&[adj("a", 4)], &[]));
        assert!(block_layout_effectively_differs(&[], &[adj("a", 4)]));
        assert!(block_layout_effectively_differs(
            &[adj("a", 4)],
            &[adj("a", 5)]
        ));
    }
}

#[cfg(test)]
mod pool_scan_tests {
    use super::{read_pool_index, scan_pool_cache, write_pool_index, PoolIndexEntry, PoolSnap};
    use std::collections::HashSet;
    use std::path::Path;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "score-sync-pool-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_png(path: &Path) {
        let img = image::RgbImage::from_pixel(2, 2, image::Rgb([9, 9, 9]));
        img.save(path).unwrap();
    }

    fn snap(dir: &Path, gid: &str, force: bool) -> PoolSnap {
        let cache_path = dir.join(format!("{gid}.png"));
        write_png(&cache_path);
        PoolSnap {
            gid: gid.into(),
            label: gid.into(),
            cache_path,
            mem_fp: Some(11),
            pixel_fp: Some(22),
            files: Vec::new(),
            force,
        }
    }

    #[test]
    fn untouched_group_with_missing_fp_only_updates_hash() {
        let dir = scratch("hash-only");
        let snap = snap(&dir, "g-later", false);
        let live = HashSet::from([snap.gid.clone()]);
        let scan = scan_pool_cache(&dir, &[snap], &live, &[]);
        assert!(scan.rebuild.is_empty(), "{:?}", scan.rebuild);
        let entry = read_pool_index(&dir.join("index.json"))
            .groups
            .remove("g-later")
            .unwrap();
        assert!(entry.fp.is_some());
        assert!(entry.pixel.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn changed_group_without_stored_fp_rebuilds() {
        let dir = scratch("rebuild");
        let snap = snap(&dir, "g-edit", true);
        let live = HashSet::from([snap.gid.clone()]);
        let scan = scan_pool_cache(&dir, &[snap], &live, &[]);
        assert_eq!(scan.rebuild, vec!["g-edit".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_pixels_do_not_rebuild_when_the_stored_fp_moved() {
        let dir = scratch("pixel");
        let snap = snap(&dir, "g-moved", false);
        let live = HashSet::from([snap.gid.clone()]);
        let first = scan_pool_cache(&dir, &[snap.clone()], &live, &[]);
        assert!(first.rebuild.is_empty());
        let mut index = read_pool_index(&dir.join("index.json"));
        let stored = index.groups.get("g-moved").unwrap().clone();
        assert!(stored.pixel.is_some());
        index.groups.insert(
            "g-moved".into(),
            PoolIndexEntry {
                fp: Some(1),
                ..stored.clone()
            },
        );
        write_pool_index(&dir.join("index.json"), &index);
        let snap = PoolSnap {
            force: true,
            ..snap
        };
        let second = scan_pool_cache(&dir, &[snap], &live, &[]);
        assert!(second.rebuild.is_empty(), "{:?}", second.rebuild);
        let entry = read_pool_index(&dir.join("index.json"))
            .groups
            .remove("g-moved")
            .unwrap();
        assert_eq!(entry.fp, stored.fp);
        assert_eq!(entry.pixel, stored.pixel);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// 诊断: 切蒙版/底色后画面要等一会. 对真实 Chopin 工程按
/// `build_mask_preview` 逐步计时 (发布模式). 跑法:
/// `cargo test -r -p score_sync --bin score_sync probe_chopin_mask_preview_wait -- --ignored --nocapture`
#[cfg(test)]
mod mask_preview_wait_probe {
    use super::*;
    use image::{Frame, ImageBuffer, RgbaImage};
    use smallvec::smallvec;
    use std::hint::black_box;
    use std::io::Read;
    use std::path::PathBuf;
    use std::time::Instant;

    const GPU_TEX_MAX_SIDE: u32 = 2048;

    fn chopin_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("score_sync crate parent")
            .join("Chopin - 4 Scherzos, Henle.pdf_p001.staffcrop")
    }

    fn zip_bytes(archive: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Vec<u8> {
        let alt = name.replace('/', "\\");
        let idx = archive
            .index_for_name(name)
            .or_else(|| archive.index_for_name(&alt));
        let idx = idx.unwrap_or_else(|| panic!("zip 里没有 {name}"));
        let mut zf = archive.by_index(idx).expect("zip by_index");
        let mut buf = Vec::new();
        zf.read_to_end(&mut buf).expect("read zip entry");
        buf
    }

    fn decode_rgb(bytes: &[u8]) -> image::RgbImage {
        image::load_from_memory(bytes)
            .expect("decode png")
            .to_rgb8()
    }

    fn ms(t0: Instant) -> f64 {
        t0.elapsed().as_secs_f64() * 1000.0
    }

    fn step(name: &str, t0: Instant) {
        eprintln!("  {name:<44} {:>8.1} ms", ms(t0));
    }

    fn scaled_dims(w: u32, h: u32) -> (u32, u32) {
        let m = w.max(h);
        if m <= GPU_TEX_MAX_SIDE {
            return (w, h);
        }
        let tw = ((w as u64).saturating_mul(GPU_TEX_MAX_SIDE as u64) / m as u64).max(1) as u32;
        let th = ((h as u64).saturating_mul(GPU_TEX_MAX_SIDE as u64) / m as u64).max(1) as u32;
        (tw, th)
    }

    fn triangle_downscale(rgb: &image::RgbImage) -> image::RgbImage {
        let (w, h) = rgb.dimensions();
        let (tw, th) = scaled_dims(w, h);
        if (tw, th) == (w, h) {
            return rgb.clone();
        }
        image::imageops::resize(rgb, tw, th, image::imageops::FilterType::Triangle)
    }

    fn nearest_downscale(rgb: &image::RgbImage) -> image::RgbImage {
        let (w, h) = rgb.dimensions();
        let (tw, th) = scaled_dims(w, h);
        if (tw, th) == (w, h) {
            return rgb.clone();
        }
        image::imageops::resize(rgb, tw, th, image::imageops::FilterType::Nearest)
    }

    fn rgb_to_bgra_buf(rgb: &image::RgbImage) -> RgbaImage {
        let (w, h) = rgb.dimensions();
        let src = rgb.as_raw();
        let n = src.len() / 3 * 4;
        let mut buf: Vec<u8> = Vec::with_capacity(n);
        #[allow(clippy::uninit_vec)]
        unsafe {
            buf.set_len(n);
        }
        for (dst, s) in buf.chunks_exact_mut(4).zip(src.chunks_exact(3)) {
            dst[0] = s[2];
            dst[1] = s[1];
            dst[2] = s[0];
            dst[3] = 255;
        }
        ImageBuffer::from_raw(w, h, buf).expect("rgba size")
    }

    #[test]
    #[ignore]
    fn probe_chopin_mask_preview_wait() {
        let path = chopin_path();
        assert!(
            path.is_file(),
            "找不到样例工程: {} (把 Chopin .staffcrop 放在 crop_sheet/ 下)",
            path.display()
        );

        let t_open = Instant::now();
        let file = std::fs::File::open(&path).unwrap();
        let mut zip = zip::ZipArchive::new(file).unwrap();
        let project_bytes = zip_bytes(&mut zip, "project.json");
        let doc: serde_json::Value = serde_json::from_slice(&project_bytes).unwrap();
        let gid = doc["active_group_id"].as_str().unwrap();
        let group = doc["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["id"].as_str() == Some(gid))
            .expect("active group");
        let rid = group["region_ids"][0].as_str().unwrap();
        let mut page_image = None;
        let mut y0 = 0u32;
        let mut y1 = 0u32;
        for page in doc["pages"].as_array().unwrap() {
            for r in page["regions"].as_array().unwrap() {
                if r["id"].as_str() == Some(rid) {
                    page_image = page["image"].as_str().map(|s| s.to_string());
                    y0 = r["y0"].as_i64().unwrap().max(0) as u32;
                    y1 = r["y1"].as_i64().unwrap().max(0) as u32;
                }
            }
        }
        let page_entry = page_image.expect("region page");
        let ink = doc["ink_threshold"].as_i64().unwrap_or(200) as i32;
        let bg_on = doc["bg"]["enabled"].as_bool().unwrap_or(false);
        let aspect_w = doc["bg"]["aspect_w"].as_u64().unwrap_or(2560) as u32;
        let aspect_h = doc["bg"]["aspect_h"].as_u64().unwrap_or(1440) as u32;
        let voff_shift = doc["group_voff_shift"][gid].as_i64().unwrap_or(0);
        let height = y1.saturating_sub(y0) + 1;

        let page_png = zip_bytes(&mut zip, &page_entry.replace('\\', "/"));
        let bg_png = zip_bytes(&mut zip, "bg.png");
        drop(zip);
        eprintln!("[probe] 打开 zip + 读 json/png 字节: {:.1} ms", ms(t_open));
        eprintln!(
            "[probe] 组合 {gid} 成员 {rid}  {page_entry}  y0={y0} h={height}  bg={bg_on}  {aspect_w}x{aspect_h}  voff_shift={voff_shift}"
        );

        let t0 = Instant::now();
        let page = decode_rgb(&page_png);
        step("PNG 解码页图", t0);
        let (pw, ph) = page.dimensions();
        eprintln!(
            "         页图 {pw}x{ph}  ({:.1} MB RGB)",
            (pw as u64 * ph as u64 * 3) as f64 / 1e6
        );

        let t0 = Instant::now();
        let bg = decode_rgb(&bg_png);
        step("PNG 解码底色", t0);
        let (bw, bh) = bg.dimensions();
        eprintln!(
            "         底色 {bw}x{bh}  ({:.1} MB RGB)",
            (bw as u64 * bh as u64 * 3) as f64 / 1e6
        );

        let t0 = Instant::now();
        let piece = crate::model::crop_band_fast(&page, y0, height);
        step("crop_band_fast 条带", t0);
        let (sw, sh) = piece.dimensions();
        eprintln!("         条带 {sw}x{sh}");

        let t0 = Instant::now();
        let stats = mask_tool::layout::compute_piece_stats(&piece, ink);
        black_box(&stats);
        step("compute_piece_stats", t0);

        let t0 = Instant::now();
        let mut pieces = vec![(rid.to_string(), piece)];
        let sheet =
            crate::model::compose_parts_impl(&pieces, &[], ink, false, None).expect("compose");
        step("compose_parts_impl (单块 clone)", t0);

        let frame = apply_bg::process::preview_frame(
            sheet.width(),
            sheet.height(),
            bw,
            bh,
            aspect_w,
            aspect_h,
            voff_shift,
        );
        eprintln!(
            "         preview_frame canvas={}x{} scale={:.4} shows_bg={}",
            frame.canvas_w, frame.canvas_h, frame.content_scale, frame.shows_bg
        );

        let t0 = Instant::now();
        let (canvas, hoff, voff) =
            apply_bg::process::composite_preview(&sheet, &bg, aspect_w, aspect_h, voff_shift, 0, 0)
                .expect("composite");
        step("composite_preview (含 content_scale 缩放)", t0);
        eprintln!(
            "         画布 {}x{}  hoff={hoff} voff={voff}",
            canvas.width(),
            canvas.height()
        );

        let t0 = Instant::now();
        let piece_ys = mask_tool::staff::piece_staff_ys_from_parts(&pieces, ink);
        black_box(&piece_ys);
        step("piece_staff_ys_from_parts (谱表扫描)", t0);

        let t0 = Instant::now();
        let tile = mask_tool::gui::BlockTile::from_piece(rid.to_string(), &pieces[0].1, stats);
        black_box(&tile);
        step("BlockTile::from_piece (条带贴图)", t0);
        let (tw, th) = scaled_dims(sw, sh);
        eprintln!("         Triangle {sw}x{sh} -> {tw}x{th}");

        let t0 = Instant::now();
        let crop = apply_bg::process::crop_bg_to_page(&bg, aspect_w, aspect_h, sw)
            .expect("bg covers page");
        step("crop_bg_to_page", t0);
        eprintln!("         裁切 {}x{}", crop.width(), crop.height());

        let t0 = Instant::now();
        let bg_tile =
            mask_tool::gui::BlockBgTile::from_full(&bg, aspect_w, aspect_h, sw).expect("from_full");
        black_box(&bg_tile);
        step("BlockBgTile::from_full (目标页裁切贴图)", t0);
        assert_eq!(
            (
                bg_tile.width,
                bg_tile.height,
                bg_tile.src_width,
                bg_tile.src_height
            ),
            (crop.width(), crop.height(), bw, bh)
        );
        let (btw, bth) = scaled_dims(bg_tile.width, bg_tile.height);
        eprintln!(
            "         Triangle {}x{} -> {btw}x{bth}",
            bg_tile.width, bg_tile.height
        );

        let t0 = Instant::now();
        let render = mask_tool::gui::rgb_to_render_image(&canvas);
        black_box(&render);
        step("rgb_to_render_image (合成预览贴图)", t0);
        let (ctw, cth) = scaled_dims(canvas.width(), canvas.height());
        eprintln!(
            "         Triangle {}x{} -> {ctw}x{cth}",
            canvas.width(),
            canvas.height()
        );

        eprintln!("--- 把 rgb_to_render_image 拆开 ---");
        let t0 = Instant::now();
        let bg_scaled = triangle_downscale(&bg);
        step("  Triangle 缩底色", t0);
        let t0 = Instant::now();
        let _ = nearest_downscale(&bg);
        step("  Nearest 缩底色 (对照)", t0);
        let t0 = Instant::now();
        let bgra = rgb_to_bgra_buf(&bg_scaled);
        step("  RGB→BGRA 底色缩略", t0);
        let t0 = Instant::now();
        let _ = Arc::new(gpui::RenderImage::new(smallvec![Frame::new(bgra)]));
        step("  RenderImage::new 底色", t0);

        let t0 = Instant::now();
        let _ = triangle_downscale(&pieces[0].1);
        step("  Triangle 缩条带", t0);
        let t0 = Instant::now();
        let _ = triangle_downscale(&canvas);
        step("  Triangle 缩合成画布", t0);

        eprintln!("--- 切面板时页已在内存 (不解码) 的整条 build_mask_preview ---");
        let members = vec![MaskPreviewMemberSnap {
            rid: rid.to_string(),
            page_idx: 0,
            img_w: pw.max(1),
            img_h: ph.max(1),
            y0,
            height,
            image: Some(Arc::new(page)),
            disk_path: PathBuf::from("unused"),
            override_path: None,
            vector_scene: None,
            vector: None,
            anchor: None,
        }];
        let bg_arc = Arc::new(bg);
        let t0 = Instant::now();
        let built = build_mask_preview(
            members,
            ink,
            Vec::new(),
            bg_on,
            Some(bg_arc.clone()),
            None,
            bg_arc.width(),
            bg_arc.height(),
            aspect_w,
            aspect_h,
            voff_shift,
            true,
            crate::page_cache::DEFAULT_DISPLAY_MAX_SIDE,
            false,
        )
        .expect("build_mask_preview");
        step("build_mask_preview 全流水线 (页已在内存, 三层缩略图)", t0);
        black_box(&built);
        eprintln!(
            "         画布 {}x{}  hoff={} voff={}",
            built.canvas_w, built.canvas_h, built.hoff, built.voff
        );

        eprintln!("--- 旧路径对照: 整图合成 + Triangle 贴图 (已不再走) ---");
        let page2 = decode_rgb(&page_png);
        let piece2 = crate::model::crop_band_fast(&page2, y0, height);
        pieces[0].1 = piece2;
        let sheet2 = crate::model::compose_parts_impl(&pieces, &[], ink, false, None).unwrap();
        let t0 = Instant::now();
        let (canvas2, _, _) = apply_bg::process::composite_preview(
            &sheet2,
            bg_arc.as_ref(),
            aspect_w,
            aspect_h,
            voff_shift,
            0,
            0,
        )
        .unwrap();
        let preview = mask_tool::gui::rgb_to_render_image(&canvas2);
        black_box(&preview);
        step("第一帧必需 (composite + 预览贴图)", t0);
    }
}

fn mix_file_fingerprint(mem: u64, paths: &[PathBuf]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    mem.hash(&mut hasher);
    for path in paths {
        path.hash(&mut hasher);
        match std::fs::metadata(path) {
            Ok(meta) => {
                meta.len().hash(&mut hasher);
                meta.modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .hash(&mut hasher);
            }
            Err(_) => 0u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// 像素是否还是那一张. 页图和 PDF 不看路径, 也不看修改时间, 只抽几段字节;
/// 修图文件同尺寸覆盖时字节头可能不变, 所以仍看修改时间.
fn mix_pixel_fingerprint(mem: u64, paths: &[PathBuf]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    mem.hash(&mut hasher);
    for path in paths {
        let edit = path.components().any(|c| c.as_os_str() == "edits");
        match std::fs::metadata(path) {
            Ok(meta) => {
                let len = meta.len();
                len.hash(&mut hasher);
                if edit {
                    meta.modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .hash(&mut hasher);
                } else {
                    hash_file_sample(path, len, &mut hasher);
                }
            }
            Err(_) => 0u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

fn hash_file_sample(path: &Path, len: u64, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        0u8.hash(hasher);
        return;
    };
    let mut buf = [0u8; 4096];
    let tail = len.saturating_sub(4096);
    for off in [0u64, len / 2, tail] {
        if file.seek(SeekFrom::Start(off)).is_err() {
            0u8.hash(hasher);
            continue;
        }
        let n = file.read(&mut buf).unwrap_or(0);
        n.hash(hasher);
        buf[..n].hash(hasher);
    }
}

fn read_pool_index(path: &Path) -> PoolIndexFile {
    let Ok(bytes) = std::fs::read(path) else {
        return PoolIndexFile::default();
    };
    serde_json::from_slice(&bytes).unwrap_or_default()
}

fn write_pool_index(path: &Path, index: &PoolIndexFile) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(bytes) = serde_json::to_vec(index) {
        let _ = std::fs::write(path, bytes);
    }
}

fn remember_pool_index(
    path: &Path,
    gid: &str,
    w: u32,
    h: u32,
    fp: Option<u64>,
    pixel: Option<u64>,
) {
    let mut index = read_pool_index(path);
    index
        .groups
        .insert(gid.to_string(), PoolIndexEntry { w, h, fp, pixel });
    write_pool_index(path, &index);
}

fn scan_pool_cache(
    cache_root: &Path,
    snaps: &[PoolSnap],
    live: &HashSet<String>,
    hot: &[String],
) -> PoolScan {
    let started = Instant::now();
    let _ = std::fs::create_dir_all(cache_root);
    crate::page_cache::prune_pool_cache(cache_root, live);
    let index_path = cache_root.join("index.json");
    let mut index = read_pool_index(&index_path);
    let mut cached = Vec::new();
    let mut rebuild = Vec::new();
    let mut fps = HashMap::new();
    let mut pixels = HashMap::new();
    let mut index_dirty = false;
    let mut hash_only = 0usize;
    for snap in snaps {
        let exists = snap.cache_path.is_file();
        let prev = index.groups.get(&snap.gid).cloned();
        let dims = if exists {
            prev.as_ref()
                .map(|item| (item.w, item.h))
                .filter(|(w, h)| *w > 0 && *h > 0)
                .or_else(|| crate::page_cache::png_file_dimensions(&snap.cache_path))
        } else {
            None
        };
        if let Some((w, h)) = dims {
            cached.push(MaterialItem {
                group_id: snap.gid.clone(),
                label: snap.label.clone().into(),
                width: w,
                height: h,
                cache_path: snap.cache_path.clone(),
            });
        }
        let Some(mem) = snap.mem_fp else {
            if !exists {
                rebuild.push(snap.gid.clone());
            } else if prev.is_none() {
                if let Some((w, h)) = dims {
                    index.groups.insert(
                        snap.gid.clone(),
                        PoolIndexEntry {
                            w,
                            h,
                            fp: None,
                            pixel: None,
                        },
                    );
                    index_dirty = true;
                }
            }
            continue;
        };
        let full = mix_file_fingerprint(mem, &snap.files);
        let pixel = snap
            .pixel_fp
            .map(|px| mix_pixel_fingerprint(px, &snap.files));
        fps.insert(snap.gid.clone(), full);
        if let Some(px) = pixel {
            pixels.insert(snap.gid.clone(), px);
        }
        let stored_fp = prev.as_ref().and_then(|item| item.fp);
        let stored_px = prev.as_ref().and_then(|item| item.pixel);
        let same_fp = stored_fp == Some(full);
        let same_pixel = pixel.is_some() && stored_px == pixel;
        // 没改过的组: 图还在就只把新指纹写进索引.
        // 改过的组: 旧指纹对得上, 或像素指纹对得上, 同样不重画.
        // 改过但索引里还没有指纹时, 不能假定旧图仍有效, 要重画.
        let keep = exists && (same_fp || same_pixel || (!snap.force && stored_fp.is_none()));
        if keep {
            if let Some((w, h)) = dims {
                let entry = PoolIndexEntry {
                    w,
                    h,
                    fp: Some(full),
                    pixel,
                };
                if prev.as_ref() != Some(&entry) {
                    if !same_fp {
                        hash_only += 1;
                    }
                    index.groups.insert(snap.gid.clone(), entry);
                    index_dirty = true;
                }
            }
            continue;
        }
        if !exists || snap.force || stored_px.is_some() {
            rebuild.push(snap.gid.clone());
            continue;
        }
        if let Some((w, h)) = dims {
            let entry = PoolIndexEntry {
                w,
                h,
                fp: Some(full),
                pixel,
            };
            if prev.as_ref() != Some(&entry) {
                hash_only += 1;
                index.groups.insert(snap.gid.clone(), entry);
                index_dirty = true;
            }
        }
    }
    let before = index.groups.len();
    index.groups.retain(|gid, _| live.contains(gid));
    if index.groups.len() != before {
        index_dirty = true;
    }
    if index_dirty {
        write_pool_index(&index_path, &index);
    }
    rebuild.sort_by_key(|gid| hot.iter().position(|id| id == gid).unwrap_or(usize::MAX));
    crate::trace::log(&format!(
        "video_pool: 后台扫描缓存 {} 张, 重渲 {} 张, 只改指纹 {} 张, {}ms",
        cached.len(),
        rebuild.len(),
        hash_only,
        started.elapsed().as_millis()
    ));
    PoolScan {
        cached,
        rebuild,
        fps,
        pixels,
    }
}

fn sample_paper_rgb(img: Option<&image::RgbImage>) -> [u8; 3] {
    let Some(img) = img else {
        return [0xE8, 0xD4, 0xB0];
    };
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return [0xE8, 0xD4, 0xB0];
    };
    let mut rs = 0u64;
    let mut gs = 0u64;
    let mut bs = 0u64;
    let mut n = 0u64;
    for yi in 0..8u32 {
        for xi in 0..8u32 {
            let x = (w - 1) * xi / 7;
            let y = (h - 1) * yi / 7;
            let p = img.get_pixel(x, y);
            rs += p[0] as u64;
            gs += p[1] as u64;
            bs += p[2] as u64;
            n += 1;
        }
    }
    [(rs / n) as u8, (gs / n) as u8, (bs / n) as u8]
}
