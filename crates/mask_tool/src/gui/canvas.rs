//! 画布交互, 坐标, 窗口外鼠标转发.

use super::*;

impl MaskToolApp {
    pub(super) fn xform(&self) -> ViewXform {
        let vw = f32::from(self.view_bounds.size.width);
        let vh = f32::from(self.view_bounds.size.height);
        // 拖动分块时用锁定的尺寸算缩放比例, 避免拼合图总高实时变化导致
        // 画面跟着缩放抖动, 也保证鼠标坐标换算全程用同一套比例 (见字段
        // 注释); 松手后 freeze 仍保持到整图回填, 避免中间一帧闪回旧图.
        // 图像本身仍按当前实际尺寸绘制 (`img_bounds` 用的是活的
        // `self.img_w/h`), 只是缩放比例暂时不跟着重算.
        let (fit_w, fit_h) = self
            .block_drag_freeze
            .unwrap_or((self.img_w as f32, self.img_h as f32));
        ViewXform::compute(fit_w, fit_h, vw, vh, self.zoom, self.pan, self.user_zoomed)
    }

    pub(super) fn screen_in_view(&self, pos: Point<Pixels>) -> (f32, f32) {
        (
            f32::from(pos.x) - f32::from(self.view_bounds.origin.x),
            f32::from(pos.y) - f32::from(self.view_bounds.origin.y),
        )
    }
}

/// 拖动进行中的一颗指针事件. 左键已经起来, 或这是松开, 都必须结束拖动.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LivePointer {
    Move {
        left_down: bool,
    },
    #[cfg_attr(not(test), allow(dead_code))]
    Up,
}

/// 拖动还记着, 物理左键已经起来. 这时不能再跟手.
pub(crate) fn drag_is_stale(drag_active: bool, button_down: bool) -> bool {
    drag_active && !button_down
}

pub(crate) fn live_pointer_ends_drag(ev: LivePointer) -> bool {
    match ev {
        LivePointer::Move { left_down } => !left_down,
        LivePointer::Up => true,
    }
}

/// 按时间重放一次分块边拖动. 返回结束时是否还按着拖.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn replay_edge_drag(events: &[LivePointer]) -> bool {
    let mut dragging = false;
    // 第一颗如果是按住移动, 视为已经按下上界.
    for ev in events {
        if !dragging {
            if matches!(ev, LivePointer::Move { left_down: true }) {
                dragging = true;
            }
            continue;
        }
        if live_pointer_ends_drag(*ev) {
            dragging = false;
        }
    }
    dragging
}

impl MaskToolApp {
    /// 指针是否还在画布矩形内. 菜单栏, 页签和窗口标题栏都在这块外面.
    pub fn pointer_in_view(&self, x: f32, y: f32) -> bool {
        let left = f32::from(self.view_bounds.origin.x);
        let top = f32::from(self.view_bounds.origin.y);
        let right = left + f32::from(self.view_bounds.size.width);
        let bottom = top + f32::from(self.view_bounds.size.height);
        x >= left && y >= top && x < right && y < bottom
    }

    /// 分块边/本体和辅助线: 指针离开画布后元素级鼠标事件会停, 要在窗口上接着跟.
    pub fn tracks_pointer_outside_view(&self) -> bool {
        matches!(
            self.drag,
            Some(
                DragKind::BlockMove { .. }
                    | DragKind::BlockResizeTop { .. }
                    | DragKind::BlockResizeBottom { .. }
                    | DragKind::BlockResizeLeft { .. }
                    | DragKind::BlockResizeRight { .. }
                    | DragKind::GuideMove { .. }
            )
        )
    }

    /// 限制平移: 画布边界就是目标分辨率 (拼合图, 含底色合成时为底色画布)
    /// 边界, 填不满视口的方向强制居中, 填得满的方向最多平移到边缘贴视口
    /// 边缘, 不允许露出画布之外的空白.
    pub(super) fn clamp_pan(&mut self) {
        let vw = f32::from(self.view_bounds.size.width);
        let vh = f32::from(self.view_bounds.size.height);
        if vw < 1.0 || vh < 1.0 || self.img_w == 0 || self.img_h == 0 {
            return;
        }
        let fit = (vw / self.img_w as f32)
            .min(vh / self.img_h as f32)
            .max(0.0001);
        let scale = if self.user_zoomed {
            (fit * self.zoom).max(0.0001)
        } else {
            fit
        };
        let drawn_w = self.img_w as f32 * scale;
        let drawn_h = self.img_h as f32 * scale;
        let centered_x = (vw - drawn_w) * 0.5;
        let centered_y = (vh - drawn_h) * 0.5;
        let (pan_x_min, pan_x_max) = if drawn_w <= vw {
            (0.0, 0.0)
        } else {
            (vw - drawn_w - centered_x, -centered_x)
        };
        let (pan_y_min, pan_y_max) = if drawn_h <= vh {
            (0.0, 0.0)
        } else {
            (vh - drawn_h - centered_y, -centered_y)
        };
        self.pan.x = self.pan.x.clamp(pan_x_min, pan_x_max);
        self.pan.y = self.pan.y.clamp(pan_y_min, pan_y_max);
    }
    /// 独立打开的整图, 或嵌入宿主时的三层贴图, 都算画布已就绪.
    pub(super) fn has_canvas_preview(&self) -> bool {
        self.render_image.is_some() || !self.block_tiles.is_empty()
    }

    pub(super) fn on_view_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_canvas_preview() {
            return;
        }
        self.drop_stale_drag(ev.position, cx);
        // 上一次拖动的松开若丢在别的面板上, 这里可能还留着 drag.
        // 新的按下说明那次已经松开, 先结束, 再按这次点击处理.
        if ev.button == MouseButton::Left && self.drag.is_some() {
            self.apply_mouse_up_at(ev.position, cx);
        }
        if ev.click_count >= 2 && ev.button == MouseButton::Left {
            self.fit_to_view(cx);
            return;
        }
        if self.preview_only {
            if ev.button == MouseButton::Right && self.host_pick_armed {
                self.host_pick_armed = false;
                self.host_pick_hover = None;
                self.status = "已取消取色".into();
                cx.notify();
                return;
            }
            if ev.button != MouseButton::Left {
                return;
            }
            if self.host_pick_armed {
                let (sx, sy) = self.screen_in_view(ev.position);
                let (ix, iy) = self.xform().screen_to_image(sx, sy);
                if let Some(rgb) = self.sample_image_rgb(ix, iy) {
                    self.host_pick_hover = Some(rgb);
                    self.host_pick_click = Some(rgb);
                    self.host_pick_armed = false;
                    self.status = "已取色".into();
                }
                cx.notify();
                return;
            }
            self.drag = Some(DragKind::PagePan { last: ev.position });
            trace_mouse_app("drag -> PagePan");
            return;
        }
        if ev.button != MouseButton::Left {
            if ev.button == MouseButton::Right && self.eyedropper_armed {
                self.cancel_eyedropper(cx);
            }
            return;
        }
        self.ensure_sheet_masks();
        let (sx, sy) = self.screen_in_view(ev.position);
        let xform = self.xform();
        let (ix, iy) = xform.screen_to_image(sx, sy);
        if self.eyedropper_armed {
            self.confirm_eyedropper_at(ix, iy, cx);
            return;
        }
        let control = apply_bg::is_primary_mod(&ev.modifiers);
        let shift = ev.modifiers.shift;
        self.last_shift = shift;

        match self.mode {
            ToolMode::Draw => {
                self.drag = Some(DragKind::Draw {
                    x0: ix,
                    y0: iy,
                    x1: ix,
                    y1: iy,
                });
            }
            ToolMode::Poly => {
                let (ix, iy, snap) = self.poly_maybe_snap(ix, iy);
                if snap {
                    self.finalize_poly(cx);
                    return;
                }
                match &mut self.poly_draft {
                    Some(draft) => {
                        if let Some(&(lx, ly)) = draft.last() {
                            if (lx - ix).abs() < 0.5 && (ly - iy).abs() < 0.5 {
                                // 忽略重复点
                            } else {
                                draft.push((ix, iy));
                            }
                        } else {
                            draft.push((ix, iy));
                        }
                        self.poly_cursor = Some((ix, iy));
                        self.status = format!(
                            "套索 {} 点 · 靠近首点闭环, 或按住拖轨迹 (右键/Esc 取消)",
                            draft.len()
                        )
                        .into();
                    }
                    None => {
                        self.poly_draft = Some(vec![(ix, iy)]);
                        self.poly_cursor = Some((ix, iy));
                        self.status = "套索起点 · 继续点击折线, 或按住拖出轨迹".into();
                    }
                }
                self.drag = Some(DragKind::PolyStroke {
                    start_x: ix,
                    start_y: iy,
                    freehand: false,
                    snapped: false,
                });
            }
            ToolMode::Brush => {
                if self.img_w < 2 || self.img_h < 2 {
                    return;
                }
                let id = new_id();
                let r = self.canvas_radius_to_sheet(self.brush_size * 0.5);
                let (sx, sy) = self.canvas_to_sheet_xy(ix, iy);
                self.push_undo();
                self.masks.push(MaskRect {
                    id: id.clone(),
                    x0: (sx - r).floor() as i32,
                    y0: (sy - r).floor() as i32,
                    x1: (sx + r).ceil() as i32,
                    y1: (sy + r).ceil() as i32,
                    brush_points: vec![(sx, sy)],
                    brush_radius: r,
                    color: self.brush_color,
                    poly_points: Vec::new(),
                    opacity: self.brush_opacity,
                    bound_block: None,
                });
                self.selected.clear();
                self.selected.insert(id.clone());
                self.drag = Some(DragKind::Brush {
                    id,
                    start_iy: iy,
                    undid: true,
                });
                self.status = format!("蒙版 {} 个", self.masks.len()).into();
            }
            ToolMode::Eraser => {
                self.drag = Some(DragKind::Erase {
                    start_ix: ix,
                    start_iy: iy,
                    undid: false,
                    wiping: false,
                });
            }
            ToolMode::Pan => {
                let hit = self.hit_mask(ix, iy);
                if let Some(ref id) = hit {
                    if self.selected.contains(id) && !control {
                        self.drag = Some(DragKind::MoveMasks {
                            last_ix: ix,
                            last_iy: iy,
                            undid: false,
                        });
                    } else {
                        self.apply_selection_click(hit, control);
                    }
                } else {
                    if !control {
                        self.selected.clear();
                    }
                    self.drag = Some(DragKind::PagePan { last: ev.position });
                }
            }
            ToolMode::Select => {
                let hit = self.hit_mask(ix, iy);
                let tol = xform.edge_tol();
                let guide_hit = if hit.is_none() && self.selected.is_empty() {
                    self.guide_hit_test(iy, tol)
                } else {
                    None
                };
                // 未选中任何蒙版时: 先命中辅助线 (优先级最高, 细线容易被块
                // 边界线盖住), 否则点在分块上就是拖动/拉伸分块; Shift+点块
                // 本体/边 = 左右移 (不再开框选). 空白处 Shift 仍是框选蒙版.
                if let Some(idx) = guide_hit {
                    if control {
                        if self.guide_selected.contains(&idx) {
                            self.guide_selected.remove(&idx);
                        } else {
                            self.guide_selected.insert(idx);
                        }
                    } else {
                        self.begin_guide_drag(idx);
                    }
                } else if hit.is_none() && self.selected.is_empty() && self.has_block_pieces() {
                    self.guide_selected.clear();
                    match self.hit_block_at(ix, iy, tol) {
                        Some((rid, _)) if shift => self.begin_block_move(rid, ix, iy, true),
                        Some((rid, BlockHitZone::Top)) => self.begin_block_resize_top(rid, iy),
                        Some((rid, BlockHitZone::Bottom)) => {
                            self.begin_block_resize_bottom(rid, iy)
                        }
                        Some((rid, BlockHitZone::Left)) => self.begin_block_resize_left(rid, ix),
                        Some((rid, BlockHitZone::Right)) => self.begin_block_resize_right(rid, ix),
                        Some((rid, BlockHitZone::Body)) => {
                            self.begin_block_move(rid, ix, iy, false)
                        }
                        None if shift => {
                            self.drag = Some(DragKind::Marquee {
                                x0: ix,
                                y0: iy,
                                x1: ix,
                                y1: iy,
                                additive: control,
                            });
                        }
                        None => {}
                    }
                } else if shift {
                    self.guide_selected.clear();
                    self.block_selected = None;
                    self.drag = Some(DragKind::Marquee {
                        x0: ix,
                        y0: iy,
                        x1: ix,
                        y1: iy,
                        additive: control,
                    });
                } else {
                    self.guide_selected.clear();
                    self.block_selected = None;
                    self.apply_selection_click(hit, control);
                }
            }
        }
        if let Some(kind) = self.drag.as_ref() {
            trace_mouse_app(&format!("drag -> {}", drag_kind_name(kind)));
        }
        cx.notify();
    }

    pub fn has_active_drag(&self) -> bool {
        self.drag.is_some()
    }

    /// 滑条/色盘拖拽: 鼠标可离开控件但仍在窗口内, 需宿主根节点继续转发.
    pub fn needs_root_move_forward(&self) -> bool {
        matches!(
            self.drag,
            Some(
                DragKind::BrushSize
                    | DragKind::PaletteOpacity
                    | DragKind::PaletteSb
                    | DragKind::PaletteHue
            )
        ) || (self.preview_only && matches!(self.drag, Some(DragKind::PagePan { .. })))
    }

    /// 分块边/辅助线离开画布后仍跟手.
    /// 钩子或按键状态已经确认松开时, 在这里结束, 不等下一颗 mouse up.
    pub fn follow_block_drag(&mut self, x: f32, y: f32, cx: &mut Context<Self>) -> bool {
        if !self.tracks_pointer_outside_view() {
            return false;
        }
        if !super::left_button_is_down() {
            self.release_block_drag(x, y, cx);
            return true;
        }
        self.apply_mouse_move_at(point(px(x), px(y)), cx);
        true
    }

    /// 指针落在菜单栏, 页签或侧栏上松开. 这些层挡住了画布, 要在这里结束.
    pub fn release_block_drag(&mut self, x: f32, y: f32, cx: &mut Context<Self>) -> bool {
        if !self.tracks_pointer_outside_view() {
            return false;
        }
        self.toolbar_press = None;
        self.apply_mouse_up_at(point(px(x), px(y)), cx);
        true
    }

    /// 宿主在窗口外转发鼠标移动 (元素级 on_mouse_move 在窗口外不触发).
    /// 分块拖动不在这里结束. 滑条仍用 `left_down == false` 收尾.
    pub fn root_mouse_move(&mut self, x: f32, y: f32, left_down: bool, cx: &mut Context<Self>) {
        if self.follow_block_drag(x, y, cx) {
            return;
        }
        self.drop_stale_drag(point(px(x), px(y)), cx);
        if self.drag.is_none() {
            return;
        }
        if live_pointer_ends_drag(LivePointer::Move { left_down }) {
            self.apply_mouse_up_at(point(px(x), px(y)), cx);
            return;
        }
        self.apply_mouse_move_at(point(px(x), px(y)), cx);
    }

    /// 宿主在窗口外转发鼠标松开.
    pub fn root_mouse_up(&mut self, x: f32, y: f32, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        self.apply_mouse_up_at(point(px(x), px(y)), cx);
    }

    pub(super) fn on_view_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 捕获阶段已经跟过这次拖动. 画布若再收到同一颗移动, 不能再算一遍.
        if self.drag.is_some() && !ui_kit::in_pointer_grab() {
            return;
        }
        let shift = ev.modifiers.shift;
        if shift != self.last_shift {
            self.last_shift = shift;
            cx.notify();
        }
        self.drop_stale_drag(ev.position, cx);
        // 松开发生在菜单栏或标题栏时, 画布可能根本收不到 mouseup.
        // 回到画布后的移动若左键已经起来, 就把这次拖动结束掉.
        if self.drag.is_some()
            && live_pointer_ends_drag(LivePointer::Move {
                left_down: ev.dragging(),
            })
        {
            self.apply_mouse_up_at(ev.position, cx);
            return;
        }
        self.apply_mouse_move_at(ev.position, cx);
    }

    pub(super) fn apply_mouse_move_at(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let (sx, sy) = self.screen_in_view(position);
        if self.preview_only && self.host_pick_armed {
            let xform = self.xform();
            let (ix, iy) = xform.screen_to_image(sx, sy);
            if let Some(rgb) = self.sample_image_rgb(ix, iy) {
                if self.host_pick_hover != Some(rgb) {
                    self.host_pick_hover = Some(rgb);
                    cx.notify();
                }
            }
            return;
        }
        if self.eyedropper_armed {
            let xform = self.xform();
            let (ix, iy) = xform.screen_to_image(sx, sy);
            if let Some(rgb) = self.sample_image_rgb(ix, iy) {
                self.preview_eyedropper_rgb(rgb, cx);
            }
            return;
        }
        match self.drag.take() {
            Some(DragKind::Draw { x0, y0, .. }) => {
                let xform = self.xform();
                let (ix, iy) = xform.screen_to_image(sx, sy);
                self.drag = Some(DragKind::Draw {
                    x0,
                    y0,
                    x1: ix,
                    y1: iy,
                });
                cx.notify();
            }
            Some(DragKind::Brush {
                id,
                start_iy,
                undid,
            }) => {
                let xform = self.xform();
                let (ix, iy) = xform.screen_to_image(sx, sy);
                self.brush_cursor = Some((ix, iy));
                if self.append_brush_point(&id, ix, iy) {
                    cx.notify();
                } else {
                    cx.notify();
                }
                self.drag = Some(DragKind::Brush {
                    id,
                    start_iy,
                    undid,
                });
            }
            Some(DragKind::PagePan { last }) => {
                let dx = f32::from(position.x) - f32::from(last.x);
                let dy = f32::from(position.y) - f32::from(last.y);
                self.pan.x += dx;
                self.pan.y += dy;
                self.user_zoomed = true;
                self.clamp_pan();
                self.drag = Some(DragKind::PagePan { last: position });
                cx.notify();
            }
            Some(DragKind::MoveMasks {
                last_ix,
                last_iy,
                undid,
            }) => {
                let xform = self.xform();
                let (ix, iy) = xform.screen_to_image(sx, sy);
                let raw_dx = ix - last_ix;
                let raw_dy = iy - last_iy;
                let step_x = raw_dx.round() as i32;
                let step_y = raw_dy.round() as i32;
                let mut undid = undid;
                if (step_x != 0 || step_y != 0) && !undid {
                    self.push_undo();
                    undid = true;
                }
                let (applied_x, applied_y) = self.translate_selected(step_x, step_y);
                self.drag = Some(DragKind::MoveMasks {
                    last_ix: last_ix + applied_x as f32,
                    last_iy: last_iy + applied_y as f32,
                    undid,
                });
                cx.notify();
            }
            Some(DragKind::Marquee {
                x0, y0, additive, ..
            }) => {
                let xform = self.xform();
                let (ix, iy) = xform.screen_to_image(sx, sy);
                self.drag = Some(DragKind::Marquee {
                    x0,
                    y0,
                    x1: ix,
                    y1: iy,
                    additive,
                });
                cx.notify();
            }
            Some(DragKind::PolyStroke {
                start_x,
                start_y,
                mut freehand,
                ..
            }) => {
                let xform = self.xform();
                let (ix, iy) = xform.screen_to_image(sx, sy);
                let (psx, psy) = xform.image_to_screen(start_x, start_y);
                if !freehand && (sx - psx).hypot(sy - psy) >= 5.0 {
                    freehand = true;
                }
                let mut snapped = false;
                if freehand {
                    let (ix, iy, did_snap) =
                        self.poly_snap_within(ix, iy, POLY_DRAG_SNAP_SCREEN_PX);
                    snapped = did_snap;
                    if snapped {
                        self.poly_cursor = Some((ix, iy));
                        self.status = "套索已贴到起点 · 松手闭环".into();
                    } else {
                        if let Some(draft) = &mut self.poly_draft {
                            if let Some(&(lx, ly)) = draft.last() {
                                let (lsx, lsy) = xform.image_to_screen(lx, ly);
                                if (lsx - sx).hypot(lsy - sy) >= 2.5 {
                                    draft.push((ix, iy));
                                }
                            } else {
                                draft.push((ix, iy));
                            }
                        }
                        self.poly_cursor = Some((ix, iy));
                        if let Some(n) = self.poly_draft.as_ref().map(|d| d.len()) {
                            self.status =
                                format!("套索轨迹 {n} 点 · 松手继续, 拖回起点闭环").into();
                        }
                    }
                } else {
                    let (ix, iy, _) = self.poly_maybe_snap(ix, iy);
                    self.poly_cursor = Some((ix, iy));
                }
                self.drag = Some(DragKind::PolyStroke {
                    start_x,
                    start_y,
                    freehand,
                    snapped,
                });
                cx.notify();
            }
            Some(DragKind::PaletteOpacity) => {
                self.drag = Some(DragKind::PaletteOpacity);
                self.set_palette_opacity_from_x(f32::from(position.x), cx);
            }
            Some(DragKind::PaletteSb) => {
                self.drag = Some(DragKind::PaletteSb);
                self.set_palette_sb_from_pos(f32::from(position.x), f32::from(position.y), cx);
            }
            Some(DragKind::PaletteHue) => {
                self.drag = Some(DragKind::PaletteHue);
                self.set_palette_hue_from_y(f32::from(position.y), cx);
            }
            Some(DragKind::BrushSize) => {
                self.drag = Some(DragKind::BrushSize);
                self.set_brush_size_from_x(f32::from(position.x), cx);
            }
            Some(DragKind::Erase {
                start_ix,
                start_iy,
                undid,
                wiping,
            }) => {
                let xform = self.xform();
                let (ix, iy) = xform.screen_to_image(sx, sy);
                let mut undid = undid;
                let mut wiping = wiping;
                if !wiping {
                    let dx = ix - start_ix;
                    let dy = iy - start_iy;
                    if dx * dx + dy * dy >= ERASE_DRAG_SLOP_IMG * ERASE_DRAG_SLOP_IMG {
                        wiping = true;
                        if !undid {
                            self.push_undo();
                            undid = true;
                        }
                        self.erase_all_at(start_ix, start_iy);
                        self.erase_all_at(ix, iy);
                        self.status = format!("拖擦中 · 蒙版 {} 个", self.masks.len()).into();
                        cx.notify();
                    }
                } else if self.erase_all_at(ix, iy) {
                    self.status = format!("拖擦中 · 蒙版 {} 个", self.masks.len()).into();
                    cx.notify();
                }
                self.drag = Some(DragKind::Erase {
                    start_ix,
                    start_iy,
                    undid,
                    wiping,
                });
            }
            Some(DragKind::BlockMove {
                region_id,
                start_ix,
                start_iy,
                start_layout,
                start_voff,
                horizontal,
                undid,
            }) => {
                let xform = self.xform();
                let (ix, iy) = xform.screen_to_image(sx, sy);
                let (undid, changed) = self.apply_block_move(
                    &region_id,
                    start_ix,
                    start_iy,
                    &start_layout,
                    start_voff,
                    horizontal,
                    undid,
                    ix,
                    iy,
                );
                self.drag = Some(DragKind::BlockMove {
                    region_id,
                    start_ix,
                    start_iy,
                    start_layout,
                    start_voff,
                    horizontal,
                    undid,
                });
                if changed {
                    cx.notify();
                }
            }
            Some(DragKind::BlockResizeTop {
                region_id,
                start_iy,
                start_layout,
                start_voff,
                max_trim,
                undid,
            }) => {
                let xform = self.xform();
                let (_, iy) = xform.screen_to_image(sx, sy);
                let (undid, changed) = self.apply_block_resize_top(
                    &region_id,
                    start_iy,
                    &start_layout,
                    start_voff,
                    max_trim,
                    undid,
                    iy,
                );
                self.drag = Some(DragKind::BlockResizeTop {
                    region_id,
                    start_iy,
                    start_layout,
                    start_voff,
                    max_trim,
                    undid,
                });
                if changed {
                    cx.notify();
                }
            }
            Some(DragKind::BlockResizeBottom {
                region_id,
                start_iy,
                start_layout,
                start_voff,
                max_trim,
                undid,
            }) => {
                let xform = self.xform();
                let (_, iy) = xform.screen_to_image(sx, sy);
                let (undid, changed) = self.apply_block_resize_bottom(
                    &region_id,
                    start_iy,
                    &start_layout,
                    start_voff,
                    max_trim,
                    undid,
                    iy,
                );
                self.drag = Some(DragKind::BlockResizeBottom {
                    region_id,
                    start_iy,
                    start_layout,
                    start_voff,
                    max_trim,
                    undid,
                });
                if changed {
                    cx.notify();
                }
            }
            Some(DragKind::BlockResizeLeft {
                region_id,
                start_ix,
                start_layout,
                orig_w,
                undid,
            }) => {
                let xform = self.xform();
                let (ix, _) = xform.screen_to_image(sx, sy);
                let (undid, changed) = self.apply_block_resize_side(
                    &region_id,
                    start_ix,
                    &start_layout,
                    orig_w,
                    true,
                    undid,
                    ix,
                );
                self.drag = Some(DragKind::BlockResizeLeft {
                    region_id,
                    start_ix,
                    start_layout,
                    orig_w,
                    undid,
                });
                if changed {
                    cx.notify();
                }
            }
            Some(DragKind::BlockResizeRight {
                region_id,
                start_ix,
                start_layout,
                orig_w,
                undid,
            }) => {
                let xform = self.xform();
                let (ix, _) = xform.screen_to_image(sx, sy);
                let (undid, changed) = self.apply_block_resize_side(
                    &region_id,
                    start_ix,
                    &start_layout,
                    orig_w,
                    false,
                    undid,
                    ix,
                );
                self.drag = Some(DragKind::BlockResizeRight {
                    region_id,
                    start_ix,
                    start_layout,
                    orig_w,
                    undid,
                });
                if changed {
                    cx.notify();
                }
            }
            Some(DragKind::GuideMove {
                idx,
                start_y,
                orig_lines,
                undid,
            }) => {
                let xform = self.xform();
                let (_, iy) = xform.screen_to_image(sx, sy);
                let undid = self.apply_guide_move(idx, start_y, &orig_lines, undid, iy);
                self.drag = Some(DragKind::GuideMove {
                    idx,
                    start_y,
                    orig_lines,
                    undid,
                });
                cx.notify();
            }
            None => {
                if self.mode == ToolMode::Poly && self.poly_draft.is_some() {
                    let xform = self.xform();
                    let (ix, iy) = xform.screen_to_image(sx, sy);
                    let (ix, iy, _) = self.poly_maybe_snap(ix, iy);
                    self.poly_cursor = Some((ix, iy));
                    cx.notify();
                } else if self.mode == ToolMode::Brush {
                    let xform = self.xform();
                    let (ix, iy) = xform.screen_to_image(sx, sy);
                    self.brush_cursor = Some((ix, iy));
                    cx.notify();
                } else if self.mode == ToolMode::Select
                    && self.selected.is_empty()
                    && self.has_block_pieces()
                {
                    let xform = self.xform();
                    let (ix, iy) = xform.screen_to_image(sx, sy);
                    let tol = xform.edge_tol();
                    let guide_hover = self.guide_hit_test(iy, tol);
                    if guide_hover != self.guide_hover {
                        self.guide_hover = guide_hover;
                        cx.notify();
                    }
                    let hover = if guide_hover.is_none() {
                        self.hit_block_at(ix, iy, tol).map(|(_, z)| z)
                    } else {
                        None
                    };
                    if hover != self.block_hover {
                        self.block_hover = hover;
                        cx.notify();
                    }
                } else if self.block_hover.is_some() || self.guide_hover.is_some() {
                    self.block_hover = None;
                    self.guide_hover = None;
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn on_view_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ev.button != MouseButton::Left {
            return;
        }
        self.apply_mouse_up_at(ev.position, cx);
    }
}

impl ui_kit::PointerGrab for MaskToolApp {
    fn grab_active(&self) -> bool {
        self.drag.is_some()
    }

    fn grab_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.on_view_mouse_move(ev, window, cx);
    }

    fn grab_up(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.on_view_mouse_up(ev, window, cx);
    }
}

impl MaskToolApp {
    /// 物理左键已经起来, 但拖动状态还在. 用当前指针位置结束.
    /// 渲染途中调用也安全: 这一帧会按松开后的状态画.
    pub fn set_device_scale(&mut self, scale: f32) {
        if scale.is_finite() && scale > 0.05 {
            self.device_scale = scale;
        }
    }

    /// 嵌入时宿主的 `Render` 才拿得到窗口焦点. 失焦时结束拖动.
    pub fn end_drag_if_window_inactive(&mut self, active: bool, cx: &mut Context<Self>) {
        if active || self.drag.is_none() {
            return;
        }
        self.apply_mouse_up_at(point(px(0.0), px(0.0)), cx);
    }

    fn drop_stale_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        if !drag_is_stale(self.drag.is_some(), super::left_button_is_down()) {
            return false;
        }
        trace_mouse_app("stale drag: physical button is up");
        self.apply_mouse_up_at(position, cx);
        true
    }

    pub(super) fn apply_mouse_up_at(&mut self, _position: Point<Pixels>, cx: &mut Context<Self>) {
        // 分块拖动的 freeze 不能在这里清: 松手后 `drag` 已空, 若同时丢掉
        // freeze, 下一帧会立刻改画过期的整图 (拖之前的合成结果), 等宿主
        // 后台合成完再闪到拖后状态. freeze 留到 `update_base_image`.
        let finished = self.drag.take();
        if let Some(kind) = finished.as_ref() {
            trace_mouse_app(&format!("drag -> none ({})", drag_kind_name(kind)));
        }
        match finished {
            Some(DragKind::PolyStroke {
                freehand, snapped, ..
            }) => {
                if freehand && snapped {
                    self.finalize_poly(cx);
                } else {
                    if freehand {
                        if let Some(n) = self.poly_draft.as_ref().map(|d| d.len()) {
                            self.status =
                                format!("套索 {n} 点 · 靠近首点闭环, 或按住拖轨迹 (右键/Esc 取消)")
                                    .into();
                        }
                    }
                    cx.notify();
                }
            }
            Some(DragKind::Draw { x0, y0, x1, y1 }) => {
                if self.img_w < 2 || self.img_h < 2 {
                    cx.notify();
                    return;
                }
                let min_x = x0.min(x1);
                let max_x = x0.max(x1);
                let min_y = y0.min(y1);
                let max_y = y0.max(y1);
                let w = max_x - min_x;
                let h = max_y - min_y;
                if w >= 3.0 && h >= 3.0 {
                    let iw = self.img_w as i32;
                    let ih = self.img_h as i32;
                    let clamp = |v: f32, hi: i32| -> i32 {
                        v.round().clamp(0.0, (hi - 1).max(0) as f32) as i32
                    };
                    let mid = new_id();
                    let bound_block = self.resolve_bound_block(y0, y1);
                    self.ensure_sheet_masks();
                    let (sx0, sy0) =
                        self.canvas_to_sheet_xy(clamp(min_x, iw) as f32, clamp(min_y, ih) as f32);
                    let (sx1, sy1) =
                        self.canvas_to_sheet_xy(clamp(max_x, iw) as f32, clamp(max_y, ih) as f32);
                    self.push_undo();
                    self.masks.push(MaskRect {
                        id: mid.clone(),
                        x0: sx0.round() as i32,
                        y0: sy0.round() as i32,
                        x1: sx1.round() as i32,
                        y1: sy1.round() as i32,
                        brush_points: Vec::new(),
                        brush_radius: 0.0,
                        color: self.mask_color,
                        poly_points: Vec::new(),
                        opacity: self.mask_opacity,
                        bound_block,
                    });
                    self.selected.clear();
                    self.selected.insert(mid);
                    self.status = format!("蒙版 {} 个", self.masks.len()).into();
                }
                cx.notify();
            }
            Some(DragKind::Brush { id, start_iy, .. }) => {
                if let Some(m) = self.masks.iter_mut().find(|m| m.id == id) {
                    m.refresh_brush_bounds();
                }
                let end_sheet_y = self
                    .masks
                    .iter()
                    .find(|m| m.id == id)
                    .and_then(|m| m.brush_points.last())
                    .map(|&(_, y)| y);
                let end_iy = end_sheet_y
                    .map(|y| self.sheet_to_canvas_xy(0.0, y).1)
                    .unwrap_or(start_iy);
                let bound_block = self.resolve_bound_block(start_iy, end_iy);
                if let Some(m) = self.masks.iter_mut().find(|m| m.id == id) {
                    m.bound_block = bound_block;
                }
                self.status = format!("蒙版 {} 个", self.masks.len()).into();
                cx.notify();
            }
            Some(DragKind::Marquee {
                x0,
                y0,
                x1,
                y1,
                additive,
            }) => {
                let min_x = x0.min(x1);
                let max_x = x0.max(x1);
                let min_y = y0.min(y1);
                let max_y = y0.max(y1);
                if (max_x - min_x) >= 2.0 && (max_y - min_y) >= 2.0 {
                    if !additive {
                        self.selected.clear();
                    }
                    for m in &self.masks {
                        let (sx0, sy0) = self.canvas_to_sheet_xy(min_x, min_y);
                        let (sx1, sy1) = self.canvas_to_sheet_xy(max_x, max_y);
                        if m.intersects_rect(sx0, sy0, sx1, sy1) {
                            self.selected.insert(m.id.clone());
                        }
                    }
                    self.status = format!("已选中 {} 个", self.selected.len()).into();
                }
                cx.notify();
            }
            Some(DragKind::MoveMasks { .. })
            | Some(DragKind::PagePan { .. })
            | Some(DragKind::BrushSize)
            | Some(DragKind::PaletteOpacity)
            | None => {
                self.opacity_undid = false;
                cx.notify();
            }
            Some(DragKind::BlockMove {
                region_id,
                horizontal,
                ..
            }) => {
                self.status = if horizontal {
                    format!("已左右移动分块 {region_id}")
                } else {
                    format!("已移动分块 {region_id}")
                }
                .into();
                cx.notify();
            }
            Some(DragKind::BlockResizeTop { region_id, .. })
            | Some(DragKind::BlockResizeBottom { region_id, .. })
            | Some(DragKind::BlockResizeLeft { region_id, .. })
            | Some(DragKind::BlockResizeRight { region_id, .. }) => {
                self.status = format!("已调整分块 {region_id} 边界").into();
                cx.notify();
            }
            Some(DragKind::GuideMove { .. }) => {
                self.status = "已调整辅助线.".into();
                if self.guides_sync {
                    self.guide_host_cmd = Some(GuideHostCmd::SyncPositions);
                }
                cx.notify();
            }
            Some(DragKind::PaletteSb) | Some(DragKind::PaletteHue) => {
                let c = self.picker_rgb();
                let mut prefs = self.color_prefs();
                prefs.push_recent(c);
                self.recent_colors = prefs.recent_colors;
                self.mark_prefs_dirty();
                self.opacity_undid = false;
                cx.notify();
            }
            Some(DragKind::Erase {
                start_ix,
                start_iy,
                undid,
                wiping,
            }) => {
                if !wiping {
                    if !undid {
                        self.push_undo();
                    }
                    if self.erase_topmost_at(start_ix, start_iy) {
                        self.status = format!("已擦除顶层 · 蒙版 {} 个", self.masks.len()).into();
                    } else {
                        self.undo_stack.pop();
                        self.status = "未点到可擦除蒙版.".into();
                    }
                } else {
                    self.status = format!("蒙版 {} 个", self.masks.len()).into();
                }
                cx.notify();
            }
        }
    }

    pub(super) fn on_scroll(
        &mut self,
        ev: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_canvas_preview() {
            return;
        }
        // Ctrl+滚轮仍是缩放. Ctrl+Shift+滚轮交给宿主换组合.
        if !self.preview_only && apply_bg::is_primary_mod(&ev.modifiers) && ev.modifiers.shift {
            if let Some(dir) = apply_bg::wheel_page_delta(ev) {
                self.page_step_wheel = dir;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.preview_only && !apply_bg::is_primary_mod(&ev.modifiers) {
            let dy = match ev.delta {
                ScrollDelta::Pixels(p) => f32::from(p.y),
                ScrollDelta::Lines(p) => p.y * 40.0,
            };
            if dy.abs() > 0.5 {
                self.preview_wheel = if dy > 0.0 { -1 } else { 1 };
                cx.notify();
                cx.stop_propagation();
            }
            return;
        }
        if ev.modifiers.alt && matches!(self.mode, ToolMode::Brush | ToolMode::Eraser) {
            let (dx, dy) = match ev.delta {
                ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                ScrollDelta::Lines(p) => (p.x * 40.0, p.y * 40.0),
            };
            let d = if dy.abs() > 0.01 { dy } else { dx };
            self.bump_brush_size(d > 0.0);
            cx.notify();
            cx.stop_propagation();
            return;
        }
        // 滚轮平移, Shift 只走横向. Ctrl 缩放在下面.
        if !apply_bg::is_primary_mod(&ev.modifiers) {
            let (delta_x, delta_y) = match ev.delta {
                ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
                ScrollDelta::Lines(p) => (p.x * 40.0, p.y * 40.0),
            };
            // Shift+滚轮在 Windows 上常把滚动量放进 x; 其它平台仍在 y.
            if ev.modifiers.shift {
                let dx = if delta_x.abs() > 0.01 {
                    delta_x
                } else {
                    delta_y
                };
                self.pan.x += dx;
            } else {
                self.pan.x += delta_x;
                self.pan.y += delta_y;
            }
            self.user_zoomed = true;
            self.clamp_pan();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        self.zoom_at(ui_kit::scroll_zoom_factor(ev.delta), ev.position, cx);
        cx.stop_propagation();
    }

    pub(super) fn on_pinch(
        &mut self,
        ev: &PinchEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_canvas_preview() {
            return;
        }
        self.zoom_at(ui_kit::pinch_zoom_factor(ev.delta), ev.position, cx);
        cx.stop_propagation();
    }

    fn zoom_at(&mut self, factor: f32, position: Point<Pixels>, cx: &mut Context<Self>) {
        if !factor.is_finite() || (factor - 1.0).abs() < 0.0001 {
            return;
        }
        let (sx, sy) = self.screen_in_view(position);
        let old = self.xform();
        let (ix, iy) = old.screen_to_image(sx, sy);
        let vw = f32::from(self.view_bounds.size.width);
        let vh = f32::from(self.view_bounds.size.height);
        let fit = if self.img_w > 0 && self.img_h > 0 && vw > 1.0 && vh > 1.0 {
            (vw / self.img_w as f32)
                .min(vh / self.img_h as f32)
                .max(0.0001)
        } else {
            1.0
        };
        let current_zoom = if self.user_zoomed { self.zoom } else { 1.0 };
        self.user_zoomed = true;
        self.zoom = (current_zoom * factor).clamp(0.05, 40.0);
        let new_scale = fit * self.zoom;
        self.pan.x = sx - (vw - self.img_w as f32 * new_scale) * 0.5 - ix * new_scale;
        self.pan.y = sy - (vh - self.img_h as f32 * new_scale) * 0.5 - iy * new_scale;
        self.clamp_pan();
        cx.notify();
    }
    pub fn image_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let ended_stale = self.drop_stale_drag(point(px(0.0), px(0.0)), cx);
        self.sync_view_lod(cx);
        let render = self.render_image.clone();
        let paint_items = self.overlay_paint_items();
        let selected = self.selected.clone();
        let img_w = self.img_w;
        let img_h = self.img_h;
        let zoom = self.zoom;
        let pan = self.pan;
        let user_zoomed = self.user_zoomed;
        let rubber = match &self.drag {
            Some(DragKind::Draw { x0, y0, x1, y1 }) => Some((*x0, *y0, *x1, *y1, false)),
            Some(DragKind::Marquee { x0, y0, x1, y1, .. }) => Some((*x0, *y0, *x1, *y1, true)),
            _ => None,
        };
        let poly_draft = self.poly_draft.clone();
        let poly_cursor = self.poly_cursor;
        let brush_cursor = self.brush_cursor;
        let brush_size = self.brush_size;
        let brush_color = self.brush_color;
        let brush_opacity = self.brush_opacity;
        let brush_ring = brush_cursor.map(|(bx, by)| {
            let samples = self.sample_ring_under(bx, by, brush_size * 0.5);
            ring_style_from_under(&samples, Some(brush_color))
        });
        let mask_color = self.mask_color;
        let show_blocks = !self.preview_only
            && self.mode == ToolMode::Select
            && self.selected.is_empty()
            && self.has_block_pieces();
        let block_boxes = if show_blocks {
            self.block_overlay_boxes()
        } else {
            Vec::new()
        };
        let crop_marks = if show_blocks {
            self.block_shift_crop_marks()
        } else {
            Vec::new()
        };
        let block_selected = self.block_selected.clone();
        let guide_lines = if self.preview_only {
            Vec::new()
        } else {
            self.guides.lines.clone()
        };
        let guide_selected = self.guide_selected.clone();
        let guide_hover = self.guide_hover;
        let freeze = self.block_drag_freeze;
        // 拖动中即使没有新的鼠标消息也要再画一帧, 才能发现物理按键已经起来.
        // 刚在这一帧清掉的拖动再请求一次, 把渲染途中吞掉的刷新补上.
        let drag_alive = self.drag.is_some() || ended_stale;
        let track_entity = cx.entity().clone();
        let tile_preview = self.wants_block_tile_preview();
        let block_tiles = if tile_preview {
            self.block_tiles.clone()
        } else {
            Vec::new()
        };
        let block_layout_paint = if tile_preview {
            self.block_layout.clone()
        } else {
            Vec::new()
        };
        let block_bg = if tile_preview {
            self.block_bg.clone()
        } else {
            None
        };
        let block_hoff = self.block_hoff;
        let block_voff_paint = self.block_voff;
        let block_shows_bg = self.block_shows_bg;
        let content_scale = self.content_scale;
        let masks_are_sheet = self.masks_are_sheet;
        let canvas_loading = self.canvas_loading;
        let allow_tile_overflow = !self.preview_only || self.spread;
        let spread_paint = self.spread;
        let view_detail = self.view_detail.clone();
        let packed_paint = self.packed_sheet.clone();
        let cursor = if self.host_pick_armed || self.eyedropper_armed {
            CursorStyle::Crosshair
        } else if self.preview_only {
            CursorStyle::OpenHand
        } else {
            match self.mode {
                ToolMode::Brush => CursorStyle::None,
                ToolMode::Draw | ToolMode::Poly | ToolMode::Eraser => CursorStyle::Crosshair,
                ToolMode::Pan => CursorStyle::OpenHand,
                ToolMode::Select => {
                    let dragging_h = matches!(
                        self.drag,
                        Some(DragKind::BlockMove {
                            horizontal: true,
                            ..
                        }) | Some(DragKind::BlockResizeLeft { .. })
                            | Some(DragKind::BlockResizeRight { .. })
                    );
                    let dragging_v = matches!(
                        self.drag,
                        Some(DragKind::BlockMove {
                            horizontal: false,
                            ..
                        }) | Some(DragKind::BlockResizeTop { .. })
                            | Some(DragKind::BlockResizeBottom { .. })
                            | Some(DragKind::GuideMove { .. })
                    );
                    let hover_h = matches!(
                        self.block_hover,
                        Some(BlockHitZone::Left | BlockHitZone::Right)
                    );
                    let hover_v = matches!(
                        self.block_hover,
                        Some(BlockHitZone::Top | BlockHitZone::Bottom | BlockHitZone::Body)
                    );
                    if dragging_h
                        || (hover_h && self.selected.is_empty())
                        || (self.block_hover.is_some()
                            && self.last_shift
                            && self.selected.is_empty())
                    {
                        CursorStyle::ResizeColumn
                    } else if dragging_v
                        || (self.guide_hover.is_some() && self.selected.is_empty())
                        || (hover_v && self.selected.is_empty())
                    {
                        CursorStyle::ResizeUpDown
                    } else {
                        CursorStyle::Arrow
                    }
                }
            }
        };

        div()
            .id("mask_image_view")
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(rgb(0x2b2b2b))
            .overflow_hidden()
            .relative()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_view_mouse_down))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    if this.preview_only && this.host_pick_armed {
                        this.host_pick_armed = false;
                        this.host_pick_hover = None;
                        this.status = "已取消取色".into();
                        cx.notify();
                    } else if this.eyedropper_armed {
                        this.cancel_eyedropper(cx);
                    } else if this.mode == ToolMode::Poly {
                        this.cancel_poly_draft(cx);
                    }
                }),
            )
            .on_mouse_move(cx.listener(Self::on_view_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_view_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_view_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_pinch(cx.listener(Self::on_pinch))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if this.preview_only {
                    return;
                }
                if let Some(p) = first_image_in_paths(paths.paths()) {
                    this.load_image(p, cx);
                }
            }))
            .child(
                canvas(
                    {
                        let entity = cx.entity().clone();
                        move |bounds, _, cx| {
                            entity.update(cx, |this, _| {
                                this.view_bounds = bounds;
                            });
                        }
                    },
                    move |bounds, _, window, _cx| {
                        if drag_alive {
                            window.request_animation_frame();
                        }
                        // 拖出画布, 压在菜单栏或别的面板上时, 元素级鼠标事件会停.
                        ui_kit::install_pointer_grab(window, track_entity);
                        let device_scale = window.scale_factor();
                        let vw = f32::from(bounds.size.width);
                        let vh = f32::from(bounds.size.height);
                        // 拖动分块时用锁定尺寸算缩放, 与鼠标坐标换算同一套,
                        // 避免拼合图总高变化把整页重新 fit 造成画面缩放抖动.
                        let (fit_w, fit_h) = freeze.unwrap_or((img_w as f32, img_h as f32));
                        let xform =
                            ViewXform::compute(fit_w, fit_h, vw, vh, zoom, pan, user_zoomed);
                        let img_bounds = Bounds {
                            origin: point(
                                bounds.origin.x + px(xform.origin_x),
                                bounds.origin.y + px(xform.origin_y),
                            ),
                            size: size(
                                px(img_w as f32 * xform.scale),
                                px(img_h as f32 * xform.scale),
                            ),
                        };

                        if tile_preview {
                            paint_live_block_tiles(
                                window,
                                img_bounds,
                                bounds,
                                xform,
                                &block_tiles,
                                &block_layout_paint,
                                block_hoff,
                                block_voff_paint,
                                block_bg.as_ref(),
                                block_shows_bg,
                                content_scale,
                                allow_tile_overflow,
                                &view_detail,
                                device_scale,
                                spread_paint,
                                packed_paint.as_ref(),
                            );
                        } else if let Some(ref img) = render {
                            ui_kit::paint_image_logged(window, 
                                img_bounds,
                                img_bounds,
                                Corners::default(),
                                img.clone(),
                                0,
                                false,
                            );
                            for d in view_detail.iter().filter(|d| d.region_id.is_empty()) {
                                let db = Bounds {
                                    origin: point(
                                        img_bounds.origin.x + px(d.x as f32 * xform.scale),
                                        img_bounds.origin.y + px(d.y as f32 * xform.scale),
                                    ),
                                    size: size(
                                        px((d.w as f32 * xform.scale).max(1.0)),
                                        px((d.h as f32 * xform.scale).max(1.0)),
                                    ),
                                };
                                let db = snap_device_bounds(db, device_scale);
                                ui_kit::paint_image_logged(window, 
                                    db,
                                    db,
                                    Corners::default(),
                                    d.tex.clone(),
                                    0,
                                    false,
                                );
                            }
                        }

                        if show_blocks {
                            for (rid, x0, y0, x1, y1) in &block_boxes {
                                let is_sel = block_selected.as_deref() == Some(rid.as_str());
                                // 选中的块不再叠色块 (会遮住原图颜色, 不方便对色),
                                // 改成更粗的实线边框; 未选中的块只画细虚线示意.
                                // 框跟着 shift_x / 左右裁扩, 可以画出页面左右.
                                let line_color = if is_sel { rgb(0xf97316) } else { rgb(0x38bdf8) };
                                let mut b = xform.image_rect_to_screen(
                                    x0.round() as i32,
                                    y0.round() as i32,
                                    x1.round() as i32,
                                    y1.round() as i32,
                                );
                                b.origin.x = bounds.origin.x + b.origin.x;
                                b.origin.y = bounds.origin.y + b.origin.y;
                                let mut stroke =
                                    PathBuilder::stroke(if is_sel { px(2.5) } else { px(1.) });
                                if !is_sel {
                                    stroke = stroke.dash_array(&[px(6.), px(4.)]);
                                }
                                stroke.move_to(b.origin);
                                stroke.line_to(point(b.origin.x + b.size.width, b.origin.y));
                                stroke.line_to(point(
                                    b.origin.x + b.size.width,
                                    b.origin.y + b.size.height,
                                ));
                                stroke.line_to(point(b.origin.x, b.origin.y + b.size.height));
                                stroke.close();
                                if let Ok(path) = stroke.build() {
                                    window.paint_path(path, line_color);
                                }
                            }
                            // 横移或左右向外扩超出原块时, 在原边界画一段虚线, 提醒后续界面会在这里裁掉.
                            let mark_color = rgb(0xf43f5e);
                            for (ox0, ox1, y0, y1) in &crop_marks {
                                for &x in &[*ox0, *ox1] {
                                    let (sx, sy0) = xform.image_to_screen(x, *y0);
                                    let (_, sy1) = xform.image_to_screen(x, *y1 + 1.0);
                                    let mut line = PathBuilder::stroke(px(1.6));
                                    line = line.dash_array(&[px(5.), px(4.)]);
                                    line.move_to(point(
                                        bounds.origin.x + px(sx),
                                        bounds.origin.y + px(sy0),
                                    ));
                                    line.line_to(point(
                                        bounds.origin.x + px(sx),
                                        bounds.origin.y + px(sy1),
                                    ));
                                    if let Ok(path) = line.build() {
                                        window.paint_path(path, mark_color);
                                    }
                                }
                            }
                        }

                        for (i, &y) in guide_lines.iter().enumerate() {
                            let is_sel = guide_selected.contains(&i);
                            let is_hover = guide_hover == Some(i);
                            let color = if is_sel {
                                ui_kit::chrome(0xf59e0b)
                            } else if is_hover {
                                rgb(0xfbbf24)
                            } else {
                                rgb(0xa855f7)
                            };
                            let sy = bounds.origin.y + px(xform.origin_y + y as f32 * xform.scale);
                            let mut line =
                                PathBuilder::stroke(if is_sel { px(2.) } else { px(1.2) });
                            line = line.dash_array(&[px(9.), px(5.)]);
                            line.move_to(point(bounds.origin.x, sy));
                            line.line_to(point(
                                bounds.origin.x + px(img_w as f32 * xform.scale),
                                sy,
                            ));
                            if let Ok(path) = line.build() {
                                window.paint_path(path, color);
                            }
                            // 左侧小三角把手, 便于识别可拖动的辅助线.
                            let handle = Bounds {
                                origin: point(bounds.origin.x, sy - px(5.)),
                                size: size(px(10.), px(10.)),
                            };
                            window.paint_quad(quad(
                                handle,
                                px(2.),
                                color,
                                px(0.),
                                color,
                                Default::default(),
                            ));
                        }

                        for item in &paint_items {
                            let m = match item {
                                OverlayPaint::Brush(brush) => {
                                    let (cs, hoff, voff) = if masks_are_sheet {
                                        (content_scale, block_hoff as f32, block_voff_paint as f32)
                                    } else {
                                        (1.0, 0.0, 0.0)
                                    };
                                    paint_brush_vector(
                                        window,
                                        brush,
                                        bounds.origin,
                                        xform.origin_x,
                                        xform.origin_y,
                                        xform.scale,
                                        cs,
                                        hoff,
                                        voff,
                                    );
                                    continue;
                                }
                                OverlayPaint::Shape(m) => m,
                            };
                            if m.is_poly() {
                                let color_u32 = color_rgb_u32(m.color);
                                let mut fill_c = rgb(color_u32);
                                fill_c.a = m.effective_opacity();
                                let border = if selected.contains(&m.id) {
                                    rgb(0xdc5050)
                                } else {
                                    rgb(0xb4b4b4)
                                };
                                let mut fill_builder = PathBuilder::fill();
                                let mut stroke_builder =
                                    PathBuilder::stroke(if selected.contains(&m.id) {
                                        px(2.)
                                    } else {
                                        px(1.)
                                    });
                                let mut first = true;
                                for &(px_i, py_i) in &m.poly_points {
                                    let sx = bounds.origin.x
                                        + px(xform.origin_x + px_i as f32 * xform.scale);
                                    let sy = bounds.origin.y
                                        + px(xform.origin_y + py_i as f32 * xform.scale);
                                    let pt = point(sx, sy);
                                    if first {
                                        fill_builder.move_to(pt);
                                        stroke_builder.move_to(pt);
                                        first = false;
                                    } else {
                                        fill_builder.line_to(pt);
                                        stroke_builder.line_to(pt);
                                    }
                                }
                                fill_builder.close();
                                stroke_builder.close();
                                if let Ok(path) = fill_builder.build() {
                                    window.paint_path(path, fill_c);
                                }
                                if let Ok(path) = stroke_builder.build() {
                                    window.paint_path(path, border);
                                }
                                continue;
                            }

                            let r = m.normalized();
                            let mut b = xform.image_rect_to_screen(r.x0, r.y0, r.x1, r.y1);
                            b.origin.x = bounds.origin.x + b.origin.x;
                            b.origin.y = bounds.origin.y + b.origin.y;
                            let color_u32 = color_rgb_u32(m.color);
                            let mut fill_c = rgb(color_u32);
                            fill_c.a = m.effective_opacity();
                            let border = if selected.contains(&m.id) {
                                rgb(0xdc5050)
                            } else {
                                rgb(0xb4b4b4)
                            };
                            let border_w = if selected.contains(&m.id) {
                                px(2.)
                            } else {
                                px(1.)
                            };
                            window.paint_quad(quad(
                                b,
                                px(0.),
                                fill_c,
                                border_w,
                                border,
                                Default::default(),
                            ));
                        }

                        if let Some((x0, y0, x1, y1, is_marquee)) = rubber {
                            let min_x = x0.min(x1) as i32;
                            let min_y = y0.min(y1) as i32;
                            let max_x = x0.max(x1) as i32;
                            let max_y = y0.max(y1) as i32;
                            let mut b = xform.image_rect_to_screen(min_x, min_y, max_x, max_y);
                            b.origin.x = bounds.origin.x + b.origin.x;
                            b.origin.y = bounds.origin.y + b.origin.y;
                            let mut fill_c = if is_marquee {
                                ui_kit::chrome(0x3b82f6)
                            } else {
                                rgb(color_rgb_u32(mask_color))
                            };
                            fill_c.a = if is_marquee { 0.18 } else { 0.24 };
                            let border = if is_marquee {
                                ui_kit::chrome(0x2563eb)
                            } else {
                                rgb(0x508cdc)
                            };
                            window.paint_quad(quad(
                                b,
                                px(0.),
                                fill_c,
                                px(1.),
                                border,
                                Default::default(),
                            ));
                            let mut builder = PathBuilder::stroke(px(1.));
                            builder = builder.dash_array(&[px(4.), px(3.)]);
                            builder.move_to(b.origin);
                            builder.line_to(point(b.origin.x + b.size.width, b.origin.y));
                            builder.line_to(point(
                                b.origin.x + b.size.width,
                                b.origin.y + b.size.height,
                            ));
                            builder.line_to(point(b.origin.x, b.origin.y + b.size.height));
                            builder.close();
                            if let Ok(path) = builder.build() {
                                window.paint_path(path, border);
                            }
                        }

                        // 折线草稿 + 橡皮筋
                        if let Some(ref draft) = poly_draft {
                            if !draft.is_empty() {
                                let to_screen = |ix: f32, iy: f32| {
                                    point(
                                        bounds.origin.x + px(xform.origin_x + ix * xform.scale),
                                        bounds.origin.y + px(xform.origin_y + iy * xform.scale),
                                    )
                                };
                                let mut stroke = PathBuilder::stroke(px(1.5));
                                stroke = stroke.dash_array(&[px(5.), px(3.)]);
                                let first = to_screen(draft[0].0, draft[0].1);
                                stroke.move_to(first);
                                for &(ix, iy) in draft.iter().skip(1) {
                                    stroke.line_to(to_screen(ix, iy));
                                }
                                if let Some((cx_i, cy_i)) = poly_cursor {
                                    stroke.line_to(to_screen(cx_i, cy_i));
                                }
                                if let Ok(path) = stroke.build() {
                                    window.paint_path(path, rgb(0x38bdf8));
                                }
                                let can_snap = draft.len() >= 3
                                    && poly_cursor
                                        .map(|(cx_i, cy_i)| {
                                            (cx_i - draft[0].0).abs() < 0.01
                                                && (cy_i - draft[0].1).abs() < 0.01
                                        })
                                        .unwrap_or(false);
                                let p = to_screen(draft[0].0, draft[0].1);
                                let sz = if can_snap { 10.0 } else { 6.0 };
                                window.paint_quad(quad(
                                    Bounds {
                                        origin: point(p.x - px(sz * 0.5), p.y - px(sz * 0.5)),
                                        size: size(px(sz), px(sz)),
                                    },
                                    px(1.),
                                    rgb(0xf97316),
                                    px(1.),
                                    rgb(0xffffff),
                                    Default::default(),
                                ));
                            }
                        }

                        // 画笔圆形光标: 填充跟画笔色, 外圈按底下颜色决定是否加反色描边
                        if let Some(((bx, by), style)) = brush_cursor.zip(brush_ring) {
                            let screen_r = (brush_size * 0.5 * xform.scale).max(1.5);
                            let cx_s =
                                f32::from(bounds.origin.x) + xform.origin_x + bx * xform.scale;
                            let cy_s =
                                f32::from(bounds.origin.y) + xform.origin_y + by * xform.scale;
                            let [cr, cg, cb] = brush_color;
                            let mut fill =
                                rgb(((cr as u32) << 16) | ((cg as u32) << 8) | (cb as u32));
                            fill.a = (brush_opacity * 0.35).clamp(0.12, 0.55);
                            let ring_w = (screen_r * 0.08).clamp(1.5, 2.5);
                            let b = Bounds {
                                origin: point(px(cx_s - screen_r), px(cy_s - screen_r)),
                                size: size(px(screen_r * 2.0), px(screen_r * 2.0)),
                            };
                            window.paint_quad(quad(
                                b,
                                px(screen_r),
                                fill,
                                px(0.),
                                fill,
                                Default::default(),
                            ));
                            paint_contrast_circle(window, cx_s, cy_s, screen_r, ring_w, style);
                        }
                    },
                )
                .size_full(),
            )
            .when(canvas_loading, |d| {
                d.child(
                    div()
                        .id("mask_preview_loading")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(ui_kit::chrome(0xe2e8f0))
                        .text_sm()
                        .child("加载中…"),
                )
            })
    }
}

fn paint_circle_stroke(
    window: &mut Window,
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    color: gpui::Rgba,
) {
    let r = r.max(1.0);
    let mut clear = rgb(0x000000);
    clear.a = 0.0;
    window.paint_quad(quad(
        Bounds {
            origin: point(px(cx - r), px(cy - r)),
            size: size(px(r * 2.0), px(r * 2.0)),
        },
        px(r),
        clear,
        px(width),
        color,
        Default::default(),
    ));
}

fn paint_contrast_circle(
    window: &mut Window,
    cx: f32,
    cy: f32,
    r: f32,
    width: f32,
    style: RingStyle,
) {
    let r = r.max(1.0);
    let width = width.max(1.0);
    let to_rgb = |c: [u8; 3]| rgb(((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32));
    if let Some(halo) = style.halo {
        let halo_c = to_rgb(halo);
        paint_circle_stroke(window, cx, cy, r + width, width, halo_c);
        paint_circle_stroke(window, cx, cy, r, width, to_rgb(style.ring));
        paint_circle_stroke(window, cx, cy, (r - width).max(1.0), width, halo_c);
    } else {
        paint_circle_stroke(window, cx, cy, r, width, to_rgb(style.ring));
    }
}

fn snap_device_bounds(b: Bounds<Pixels>, device_scale: f32) -> Bounds<Pixels> {
    let sf = device_scale.max(0.0001);
    let x0 = f32::from(b.origin.x);
    let y0 = f32::from(b.origin.y);
    let x1 = x0 + f32::from(b.size.width);
    let y1 = y0 + f32::from(b.size.height);
    let sx0 = (x0 * sf).round() / sf;
    let sy0 = (y0 * sf).round() / sf;
    let sx1 = (x1 * sf).round() / sf;
    let sy1 = (y1 * sf).round() / sf;
    Bounds {
        origin: point(px(sx0), px(sy0)),
        size: size(px((sx1 - sx0).max(1.0 / sf)), px((sy1 - sy0).max(1.0 / sf))),
    }
}

fn intersect_bounds(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Bounds<Pixels> {
    let x0 = a.origin.x.max(b.origin.x);
    let y0 = a.origin.y.max(b.origin.y);
    let x1 = (a.origin.x + a.size.width).min(b.origin.x + b.size.width);
    let y1 = (a.origin.y + a.size.height).min(b.origin.y + b.size.height);
    let w = x1 - x0;
    let h = y1 - y0;
    if w <= px(0.) || h <= px(0.) {
        return Bounds {
            origin: a.origin,
            size: size(px(0.), px(0.)),
        };
    }
    Bounds {
        origin: point(x0, y0),
        size: size(w, h),
    }
}

/// 预览始终分三层画: 底色 GPU 贴图、分块谱面贴图、上面的画迹/蒙版.
/// 用加载时上传好的缩略图按当前 layout 摆放, 间隙与扩展区用纯色块填充.
/// 不再每帧生成整张预览图, 也不把底色烧进组合.
fn paint_live_block_tiles(
    window: &mut Window,
    img_bounds: Bounds<Pixels>,
    view_bounds: Bounds<Pixels>,
    xform: ViewXform,
    tiles: &[BlockTile],
    layout: &[BlockAdjust],
    hoff: i64,
    voff: i64,
    bg: Option<&BlockBgTile>,
    shows_bg: bool,
    content_scale: f32,
    allow_overflow: bool,
    details: &[PieceDetail],
    device_scale: f32,
    spread: bool,
    packed: Option<&super::blocks::PackedSheet>,
) {
    if tiles.is_empty() {
        return;
    }
    note_block_paint(tiles, details, device_scale, view_bounds, packed.is_some());
    let paint_piece = |window: &mut Window, piece_bounds: Bounds<Pixels>, tile: &BlockTile| {
        if let Some(sheet) = packed {
            if let Some(image_bounds) = sheet.image_bounds(&tile.region_id, piece_bounds) {
                ui_kit::paint_image_logged(
                    window,
                    piece_bounds,
                    image_bounds,
                    Corners::default(),
                    sheet.image.clone(),
                    0,
                    false,
                );
                return;
            }
        }
        ui_kit::paint_image_logged(
            window,
            piece_bounds,
            piece_bounds,
            Corners::default(),
            tile.image.clone(),
            0,
            false,
        );
    };
    let scale = xform.scale;
    let cs = if content_scale > 0.0001 {
        content_scale
    } else {
        1.0
    };
    let img_rect = |ix: f32, iy: f32, w: f32, h: f32| -> Bounds<Pixels> {
        Bounds {
            origin: point(
                img_bounds.origin.x + px(ix * scale),
                img_bounds.origin.y + px(iy * scale),
            ),
            size: size(px((w * scale).max(1.0)), px((h * scale).max(1.0))),
        }
    };
    let fill_rect = |window: &mut Window, ix: f32, iy: f32, w: f32, h: f32, color: [u8; 3]| {
        if w < 0.5 || h < 0.5 {
            return;
        }
        let c = rgb(color_rgb_u32(color));
        window.paint_quad(quad(
            img_rect(ix, iy, w, h),
            px(0.),
            c,
            px(0.),
            c,
            Default::default(),
        ));
    };
    let canvas_x = |sx: f32| hoff as f32 + sx * cs;
    let canvas_y = |sy: f32| voff as f32 + sy * cs;
    let canvas_s = |s: f32| s * cs;

    window.with_content_mask(Some(ContentMask { bounds: img_bounds }), |window| {
        if shows_bg {
            if let Some(bg) = bg {
                if let Some(c) = bg.solid {
                    let fill = rgb(color_rgb_u32(c));
                    window.paint_quad(quad(
                        img_bounds,
                        px(0.),
                        fill,
                        px(0.),
                        fill,
                        Default::default(),
                    ));
                } else {
                    // 贴图已是目标页裁切, 铺满预览画布; 不再用完整底色的
                    // bg_left/bg_top 做原点平移 (那会把已裁画布再错位一次).
                    ui_kit::paint_image_logged(window, 
                        img_bounds,
                        img_bounds,
                        Corners::default(),
                        bg.image.clone(),
                        0,
                        false,
                    );
                }
            }
        } else if !tiles.iter().any(|t| t.transparent_edges) {
            // 不透明谱面 (扫描件, 或已按墨色垫过的矢量) 的间隙垫白.
            // 带 alpha 的矢量块没有纸色, 垫白会把透明处画成白底.
            let white = rgb(0xffffff);
            window.paint_quad(quad(
                img_bounds,
                px(0.),
                white,
                px(0.),
                white,
                Default::default(),
            ));
        }
    });

    let sheet_w = tiles.iter().map(|t| t.width).max().unwrap_or(1) as f32;
    let hx = canvas_x(0.0);
    let dw = canvas_s(sheet_w);
    // 蒙版界面画出横向溢出; 底色/后续预览按原块左右裁 (谱面高于页面、
    // 左右有 letterbox 时不能裁到整张画布, 否则会画进两侧底色).
    let tile_clip = if allow_overflow {
        view_bounds
    } else {
        let img_h = if scale > 0.0001 {
            f32::from(img_bounds.size.height) / scale
        } else {
            0.0
        };
        intersect_bounds(img_rect(hx, 0.0, dw, img_h), img_bounds)
    };
    window.with_content_mask(Some(ContentMask { bounds: tile_clip }), |window| {
        if spread {
            let sizes: Vec<(String, u32, u32)> = tiles
                .iter()
                .map(|t| (t.region_id.clone(), t.width, t.height))
                .collect();
            let boxes = crate::layout::spread_boxes(&sizes, layout);
            for b in boxes {
                let Some(tile) = tiles.iter().find(|t| t.region_id == b.region_id) else {
                    continue;
                };
                let adj = BlockAdjust::find(layout, &tile.region_id)
                    .cloned()
                    .unwrap_or_default();
                if !tile.transparent_edges {
                    fill_rect(
                        window,
                        canvas_x(b.x as f32),
                        canvas_y(b.y as f32),
                        canvas_s(b.w as f32),
                        canvas_s(b.h as f32),
                        tile.top_fill,
                    );
                }
                let (trim_l, _, _, _, content_w) =
                    crate::layout::effective_h_metrics(tile.width as i32, &adj);
                let (_, _, content_h, _, trim_top) =
                    crate::layout::effective_metrics(tile.height as i32, &adj);
                if content_w > 0 && content_h > 0 {
                    let origin_x = canvas_x(b.origin_x as f32);
                    let origin_y = canvas_y(b.origin_y as f32);
                    let piece_bounds = img_rect(
                        origin_x,
                        origin_y,
                        canvas_s(tile.width as f32),
                        canvas_s(tile.height as f32),
                    );
                    let clip = img_rect(
                        canvas_x((b.origin_x + trim_l as i64) as f32),
                        canvas_y((b.origin_y + trim_top as i64) as f32),
                        canvas_s(content_w as f32),
                        canvas_s(content_h as f32),
                    );
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        paint_piece(window, piece_bounds, tile);
                        for d in details.iter().filter(|d| d.region_id == tile.region_id) {
                            ui_kit::paint_image_logged(window, 
                                snap_device_bounds(
                                    img_rect(
                                        origin_x + d.x as f32 * cs,
                                        origin_y + d.y as f32 * cs,
                                        d.w as f32 * cs,
                                        d.h as f32 * cs,
                                    ),
                                    device_scale,
                                ),
                                snap_device_bounds(
                                    img_rect(
                                        origin_x + d.x as f32 * cs,
                                        origin_y + d.y as f32 * cs,
                                        d.w as f32 * cs,
                                        d.h as f32 * cs,
                                    ),
                                    device_scale,
                                ),
                                Corners::default(),
                                d.tex.clone(),
                                0,
                                false,
                            );
                        }
                    });
                }
            }
            return;
        }
        let mut yy: i64 = 0;
        let mut prev_bottom: Option<[u8; 3]> = None;
        for (i, tile) in tiles.iter().enumerate() {
            let adj = BlockAdjust::find(layout, &tile.region_id)
                .cloned()
                .unwrap_or_default();
            let (gap, ext_top, content_h, ext_bottom, _trim_top) =
                crate::layout::effective_metrics(tile.height as i32, &adj);
            let (trim_l, trim_r, ext_l, ext_r, content_w) =
                crate::layout::effective_h_metrics(tile.width as i32, &adj);
            let hx_block = canvas_x(adj.shift_x as f32);
            let overlay_x = canvas_x((adj.shift_x - adj.extra_left) as f32);
            let overlay_w =
                canvas_s((tile.width as i32 + adj.extra_left + adj.extra_right).max(1) as f32);
            if gap > 0 {
                if i > 0 && !tile.transparent_edges {
                    if let Some(prev) = prev_bottom {
                        let top_half = gap / 2;
                        if top_half > 0 {
                            fill_rect(
                                window,
                                hx,
                                canvas_y(yy as f32),
                                dw,
                                canvas_s(top_half as f32),
                                prev,
                            );
                        }
                        let bottom_half = gap - top_half;
                        if bottom_half > 0 {
                            fill_rect(
                                window,
                                hx,
                                canvas_y((yy + top_half as i64) as f32),
                                dw,
                                canvas_s(bottom_half as f32),
                                tile.top_fill,
                            );
                        }
                    }
                }
                yy += gap as i64;
            }
            let span_y = canvas_y(yy as f32);
            let span_h = canvas_s((ext_top + content_h + ext_bottom) as f32);
            if ext_top > 0 && !tile.transparent_edges {
                fill_rect(
                    window,
                    overlay_x,
                    canvas_y(yy as f32),
                    overlay_w,
                    canvas_s(ext_top as f32),
                    tile.top_fill,
                );
            }
            let content_y = yy + ext_top as i64;
            if content_h > 0 && content_w > 0 {
                let piece_origin_y = canvas_y((yy + adj.extra_top as i64) as f32);
                let piece_bounds = img_rect(
                    hx_block,
                    piece_origin_y,
                    canvas_s(tile.width as f32),
                    canvas_s(tile.height as f32),
                );
                let clip = img_rect(
                    canvas_x((adj.shift_x + trim_l as i32) as f32),
                    canvas_y(content_y as f32),
                    canvas_s(content_w as f32),
                    canvas_s(content_h as f32),
                );
                window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                    paint_piece(window, piece_bounds, tile);
                    for d in details.iter().filter(|d| d.region_id == tile.region_id) {
                        ui_kit::paint_image_logged(window, 
                            snap_device_bounds(
                                img_rect(
                                    hx_block + d.x as f32 * cs,
                                    piece_origin_y + d.y as f32 * cs,
                                    d.w as f32 * cs,
                                    d.h as f32 * cs,
                                ),
                                device_scale,
                            ),
                            snap_device_bounds(
                                img_rect(
                                    hx_block + d.x as f32 * cs,
                                    piece_origin_y + d.y as f32 * cs,
                                    d.w as f32 * cs,
                                    d.h as f32 * cs,
                                ),
                                device_scale,
                            ),
                            Corners::default(),
                            d.tex.clone(),
                            0,
                            false,
                        );
                    }
                });
            }
            yy += ext_top as i64 + content_h as i64;
            if ext_bottom > 0 && !tile.transparent_edges {
                fill_rect(
                    window,
                    overlay_x,
                    canvas_y(yy as f32),
                    overlay_w,
                    canvas_s(ext_bottom as f32),
                    tile.bottom_fill,
                );
                yy += ext_bottom as i64;
            }
            if span_h > 0.5 && !tile.transparent_edges {
                let left_w = ext_l + trim_l;
                if left_w > 0 {
                    fill_rect(
                        window,
                        canvas_x((adj.shift_x - ext_l as i32) as f32),
                        span_y,
                        canvas_s(left_w as f32),
                        span_h,
                        tile.top_fill,
                    );
                }
                let right_w = trim_r + ext_r;
                if right_w > 0 {
                    fill_rect(
                        window,
                        canvas_x((adj.shift_x + tile.width as i32 - trim_r as i32) as f32),
                        span_y,
                        canvas_s(right_w as f32),
                        span_h,
                        tile.top_fill,
                    );
                }
            }
            prev_bottom = if tile.transparent_edges {
                None
            } else {
                Some(tile.bottom_fill)
            };
        }
    });
}

fn note_block_paint(
    tiles: &[BlockTile],
    details: &[PieceDetail],
    device_scale: f32,
    view_bounds: Bounds<Pixels>,
    packed: bool,
) {
    if !ui_kit::trace_paint_enabled() {
        return;
    }
    use std::sync::Mutex;
    static LAST: std::sync::OnceLock<Mutex<String>> = std::sync::OnceLock::new();
    let mut parts = Vec::new();
    for tile in tiles {
        let (tw, th) = tile.thumb.dimensions();
        parts.push(format!(
            "{} {}x{} thumb {}x{}",
            tile.region_id, tile.width, tile.height, tw, th
        ));
    }
    let line = format!(
        "blocks n={} detail={} scale={device_scale:.2} view={}x{} packed={packed} {}",
        tiles.len(),
        details.len(),
        f32::from(view_bounds.size.width),
        f32::from(view_bounds.size.height),
        parts.join(" | ")
    );
    let slot = LAST.get_or_init(|| Mutex::new(String::new()));
    let mut last = slot.lock().unwrap_or_else(|err| err.into_inner());
    if *last == line {
        return;
    }
    *last = line.clone();
    ui_kit::trace_paint(&line);
}

fn drag_kind_name(kind: &DragKind) -> &'static str {
    match kind {
        DragKind::Draw { .. } => "Draw",
        DragKind::PolyStroke { .. } => "PolyStroke",
        DragKind::Brush { .. } => "Brush",
        DragKind::PagePan { .. } => "PagePan",
        DragKind::MoveMasks { .. } => "MoveMasks",
        DragKind::Marquee { .. } => "Marquee",
        DragKind::BrushSize => "BrushSize",
        DragKind::PaletteOpacity => "PaletteOpacity",
        DragKind::PaletteSb => "PaletteSb",
        DragKind::PaletteHue => "PaletteHue",
        DragKind::Erase { .. } => "Erase",
        DragKind::BlockMove { .. } => "BlockMove",
        DragKind::BlockResizeTop { .. } => "BlockResizeTop",
        DragKind::BlockResizeBottom { .. } => "BlockResizeBottom",
        DragKind::BlockResizeLeft { .. } => "BlockResizeLeft",
        DragKind::BlockResizeRight { .. } => "BlockResizeRight",
        DragKind::GuideMove { .. } => "GuideMove",
    }
}

fn trace_mouse_app(event: &str) {
    use std::io::Write;
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    let enabled = *ON.get_or_init(|| {
        std::env::var_os("SCORE_SYNC_TRACE_MOUSE").is_some_and(|value| value == "1")
    });
    if !enabled {
        return;
    }
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let path = std::env::temp_dir().join("score_sync_mouse.log");
    let line = format!("{millis} mask {event}\n");
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod pointer_drag_tests {
    use super::{drag_is_stale, replay_edge_drag, LivePointer};

    #[test]
    fn release_outside_then_return_is_not_still_dragging() {
        // 按下上界, 拖到菜单栏, 松开事件丢失, 回到画布时左键已经起来.
        let still = replay_edge_drag(&[
            LivePointer::Move { left_down: true },
            LivePointer::Move { left_down: true },
            LivePointer::Move { left_down: false },
            LivePointer::Move { left_down: false },
        ]);
        assert!(!still, "回到画布后不能继续拖");
    }

    #[test]
    fn mouse_up_outside_the_view_ends_the_drag() {
        let still = replay_edge_drag(&[
            LivePointer::Move { left_down: true },
            LivePointer::Move { left_down: true },
            LivePointer::Up,
        ]);
        assert!(!still);
    }

    #[test]
    fn holding_outside_the_view_keeps_the_drag() {
        let still = replay_edge_drag(&[
            LivePointer::Move { left_down: true },
            LivePointer::Move { left_down: true },
            LivePointer::Move { left_down: true },
        ]);
        assert!(still);
    }

    #[test]
    fn a_drag_is_stale_once_the_physical_button_is_up() {
        assert!(drag_is_stale(true, false));
        assert!(!drag_is_stale(true, true));
        assert!(!drag_is_stale(false, false));
    }
}
