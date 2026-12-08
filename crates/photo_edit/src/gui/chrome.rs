use gpui::{
    canvas, div, img, prelude::*, px, relative, rgb, DispatchPhase, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, SharedString,
};

use super::grade::{filter_caption, tone_caption};
use super::*;
use crate::process::Look;

impl PhotoEditApp {
    pub fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .flex_wrap()
            .when(!self.standalone, |d| d.flex_nowrap().overflow_hidden())
            .w_full()
            .child(self.tool_btn(
                "sel",
                ui_kit::menu_label(ui_kit::t("photo.select"), "photo.select"),
                self.mode == ToolMode::Select,
                ToolMode::Select,
                cx,
            ))
            .child(self.tool_btn(
                "mov",
                ui_kit::menu_label(ui_kit::t("photo.move"), "photo.move"),
                self.mode == ToolMode::Move,
                ToolMode::Move,
                cx,
            ))
            .child(self.tool_btn(
                "can",
                ui_kit::menu_label(ui_kit::t("photo.canvas"), "photo.canvas"),
                self.mode == ToolMode::Canvas,
                ToolMode::Canvas,
                cx,
            ))
            .child(self.tool_btn(
                "hel",
                ui_kit::menu_label(ui_kit::t("photo.heal"), "photo.heal"),
                self.mode == ToolMode::Heal,
                ToolMode::Heal,
                cx,
            ))
            .child(self.tool_btn(
                "cln",
                ui_kit::menu_label(ui_kit::t("photo.clone"), "photo.clone"),
                self.mode == ToolMode::Clone,
                ToolMode::Clone,
                cx,
            ))
            .child(self.tool_btn(
                "pnt",
                ui_kit::menu_label(ui_kit::t("photo.paint"), "photo.paint"),
                self.mode == ToolMode::Paint,
                ToolMode::Paint,
                cx,
            ))
            .child(self.tool_btn(
                "ers",
                ui_kit::menu_label(ui_kit::t("photo.eraser"), "photo.eraser"),
                self.mode == ToolMode::Eraser,
                ToolMode::Eraser,
                cx,
            ))
            .child(self.tool_btn(
                "wnd",
                ui_kit::menu_label(ui_kit::t("photo.wand"), "photo.wand"),
                self.mode == ToolMode::Wand,
                ToolMode::Wand,
                cx,
            ))
            .child(self.tool_btn(
                "las",
                ui_kit::menu_label(ui_kit::t("photo.lasso"), "photo.lasso"),
                self.mode == ToolMode::Lasso,
                ToolMode::Lasso,
                cx,
            ))
            .child(self.action_btn(
                "newl",
                ui_kit::menu_label(ui_kit::t("photo.extract"), "photo.extract"),
                |t, _, cx| t.new_layer_from_selection(cx),
                cx,
            ))
            .child(self.action_btn(
                "fit",
                ui_kit::menu_label(ui_kit::t("photo.fit"), "photo.fit"),
                |t, _, cx| t.fit_to_view(cx),
                cx,
            ))
            .when(!self.standalone, |d| {
                d.child(self.action_btn(
                    "apply",
                    ui_kit::t_src("应用并退出"),
                    |t, _, cx| t.request_apply(cx),
                    cx,
                ))
                .child(self.action_btn(
                    "cancel",
                    ui_kit::menu_label(ui_kit::t("photo.cancel"), "photo.cancel"),
                    |t, _, cx| t.request_cancel(cx),
                    cx,
                ))
                .child(self.action_btn(
                    "rest",
                    ui_kit::t_src("还原"),
                    |t, _, cx| t.request_restore(cx),
                    cx,
                ))
            })
            .when(!self.status.is_empty(), |d| {
                d.child(div().flex_1()).child(
                    div()
                        .px_2()
                        .flex()
                        .items_center()
                        .text_xs()
                        .text_color(ui_kit::chrome(0x64748b))
                        .child(self.status.clone()),
                )
            })
    }

    pub fn toolbar_embedded(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.toolbar(cx)
    }

    fn tool_btn(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        on: bool,
        mode: ToolMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.chip(
            id,
            label,
            on,
            move |this, _, cx| this.set_mode(mode, cx),
            cx,
        )
    }

    fn action_btn(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.chip(id, label, false, f, cx)
    }

    fn chip(
        &self,
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        on: bool,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id.into())
            .h(px(26.))
            .px_2()
            .flex()
            .items_center()
            .text_xs()
            .cursor_pointer()
            .when(on, |d| {
                d.bg(ui_kit::chrome(0xd8e0ea))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
            })
            .hover(|s| s.bg(ui_kit::chrome(0xd8e0ea)))
            .child(label.into())
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                    f(this, window, cx);
                }),
            )
    }

    pub fn side_panel(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let fit = self.fit_label();
        div()
            .id("photo_side")
            .when(self.standalone, |d| {
                d.w(px(260.))
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(ui_kit::chrome(0xcbd5e1))
            })
            .when(!self.standalone, |d| d.w_full())
            .h_full()
            .flex()
            .flex_col()
            .relative()
            .bg(ui_kit::chrome(0xf1f5f9))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &gpui::MouseDownEvent, _, _| {
                    this.note_side_target();
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                // 轨道只有十几像素高. 按住后移到轨道外, 事件不再打在滑条上.
                if let Some(DragKind::Slider(kind)) = &this.drag {
                    let kind = *kind;
                    this.set_slider_from_x(f32::from(ev.position.x), kind, window, cx);
                    return;
                }
                if matches!(this.drag, Some(DragKind::LayerReorder { .. })) {
                    this.update_layer_reorder(
                        f32::from(ev.position.x),
                        f32::from(ev.position.y),
                        cx,
                    );
                } else if matches!(this.drag, Some(DragKind::PaletteSb)) {
                    this.set_palette_sb_from_pos(
                        f32::from(ev.position.x),
                        f32::from(ev.position.y),
                        cx,
                    );
                } else if matches!(this.drag, Some(DragKind::PaletteHue)) {
                    this.set_palette_hue_from_y(f32::from(ev.position.y), cx);
                } else if matches!(this.drag, Some(DragKind::PaletteAlpha)) {
                    this.set_palette_alpha_from_x(f32::from(ev.position.x), cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if matches!(
                        this.drag,
                        Some(DragKind::PaletteSb | DragKind::PaletteHue | DragKind::PaletteAlpha | DragKind::Slider(_))
                    ) {
                        if matches!(this.drag, Some(DragKind::Slider(kind)) if kind.previews_grade())
                        {
                            this.commit_live_tone();
                        }
                        this.drag = None;
                        this.notify_chrome(cx);
                        return;
                    }
                    this.finish_layer_reorder(cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if matches!(
                        this.drag,
                        Some(DragKind::PaletteSb | DragKind::PaletteHue | DragKind::PaletteAlpha | DragKind::Slider(_))
                    ) {
                        if matches!(this.drag, Some(DragKind::Slider(kind)) if kind.previews_grade())
                        {
                            this.commit_live_tone();
                        }
                        this.drag = None;
                        this.notify_chrome(cx);
                        return;
                    }
                    this.finish_layer_reorder(cx);
                }),
            )
            .child(
                canvas(
                    {
                        let entity = cx.entity().clone();
                        move |bounds, _, cx| {
                            entity.update(cx, |this, _| {
                                this.side_bounds = bounds;
                                this.side_origin =
                                    (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
                            });
                        }
                    },
                    {
                        let entity = cx.entity().clone();
                        move |_, _, window, cx| {
                            let kind = entity.update(cx, |this, _| match &this.drag {
                                Some(DragKind::Slider(kind)) => Some(*kind),
                                _ => None,
                            });
                            let Some(kind) = kind else {
                                return;
                            };
                            // 拖出侧栏后, 侧栏的移动事件不再进来. 按下时窗口已 SetCapture.
                            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                                // Capture 阶段先改数值, 避免左侧画布挡住后 Bubble 到不了侧栏.
                                if phase != DispatchPhase::Capture {
                                    return;
                                }
                                let x = f32::from(ev.position.x);
                                entity.update(cx, |this, cx| {
                                    if !matches!(&this.drag, Some(DragKind::Slider(k)) if *k == kind)
                                    {
                                        return;
                                    }
                                    this.set_slider_from_x(x, kind, window, cx);
                                });
                            });
                        }
                    },
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
            .child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("图层"),
            )
            .child(self.layer_list(cx))
            .child(self.fit_box(fit))
            .child(self.grade_menu(cx))
            .child(self.grade_body(cx))
            .child(self.layer_drag_ghost())
            .when(self.color_picker_open, |d| {
                d.child(self.color_picker_floating(cx))
            })
    }

    fn layer_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_layer_thumbs();
        let mut list = div().id("photo_layers").flex().flex_col().px_1().gap_1();
        let drag_from = match &self.drag {
            Some(DragKind::LayerReorder {
                from, armed: true, ..
            }) => Some(*from),
            _ => None,
        };
        let (line_at, line_after) = match &self.drag {
            Some(DragKind::LayerReorder {
                line_at,
                line_after,
                armed: true,
                ..
            }) => (*line_at, *line_after),
            _ => (None, false),
        };
        if let Some(doc) = self.doc.as_ref() {
            let n = doc.layers.len();
            for (storage, layer) in doc.layers.iter().enumerate().rev() {
                let display = n - 1 - storage;
                let active = storage == doc.active;
                let vis = layer.visible;
                let name = layer.name.clone();
                let thumb = self.layer_thumbs.get(&layer.id).map(|t| t.tex.clone());
                let fade = if vis {
                    layer.opacity.clamp(0.15, 1.0)
                } else {
                    0.35
                };
                let dragging = drag_from == Some(display);
                let show_line = line_at == Some(display);
                list = list.child(
                    div()
                        .id(SharedString::from(format!("ly-{storage}")))
                        .relative()
                        .flex()
                        .flex_row()
                        .items_center()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(if active {
                            ui_kit::chrome(0x2563eb)
                        } else {
                            ui_kit::chrome(0xe2e8f0)
                        })
                        .text_color(if active {
                            rgb(0xffffff)
                        } else {
                            ui_kit::chrome(0x0f172a)
                        })
                        .text_xs()
                        .cursor_pointer()
                        .flex_shrink_0()
                        .when(dragging, |d| d.opacity(0.35))
                        .when(show_line && !line_after, |d| {
                            d.border_t_2().border_color(ui_kit::chrome(0xf59e0b))
                        })
                        .when(show_line && line_after, |d| {
                            d.border_b_2().border_color(ui_kit::chrome(0xf59e0b))
                        })
                        .child(Self::measure_layer_bounds(cx.entity(), display))
                        .child(
                            div()
                                .id(SharedString::from(format!("lyv-{storage}")))
                                .w(px(18.))
                                .h(px(16.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .cursor_pointer()
                                .child(apply_bg::palette::eye_icon(
                                    vis,
                                    if active {
                                        rgb(0xffffff)
                                    } else {
                                        ui_kit::chrome(0x334155)
                                    },
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                    }),
                                )
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, window, cx| {
                                        this.focus_handle.focus(window, cx);
                                        this.toggle_layer_vis(storage, cx);
                                    }),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(layer_thumb_slot(thumb, fade))
                                .child(div().flex_1().min_w(px(0.)).truncate().child(name))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                                        this.focus_handle.focus(window, cx);
                                        let mx = f32::from(ev.position.x);
                                        let my = f32::from(ev.position.y);
                                        let (ox, oy) = this
                                            .layer_bounds
                                            .get(&display)
                                            .map(|b| (f32::from(b.origin.x), f32::from(b.origin.y)))
                                            .unwrap_or((mx, my));
                                        this.drag = Some(DragKind::LayerReorder {
                                            from: display,
                                            to: display,
                                            line_at: None,
                                            line_after: false,
                                            start_x: mx,
                                            start_y: my,
                                            origin_x: ox,
                                            origin_y: oy,
                                            x: mx,
                                            y: my,
                                            armed: false,
                                        });
                                        cx.notify();
                                    }),
                                )
                                .on_mouse_move(cx.listener(
                                    move |this, ev: &MouseMoveEvent, _, cx| {
                                        if matches!(this.drag, Some(DragKind::LayerReorder { .. }))
                                        {
                                            this.update_layer_reorder(
                                                f32::from(ev.position.x),
                                                f32::from(ev.position.y),
                                                cx,
                                            );
                                        }
                                    },
                                )),
                        ),
                );
            }
        }
        list
    }
}

fn layer_thumb_slot(tex: Option<std::sync::Arc<gpui::RenderImage>>, fade: f32) -> gpui::Div {
    let mut slot = div()
        .w(px(36.))
        .h(px(28.))
        .flex_shrink_0()
        .rounded_sm()
        .overflow_hidden()
        .bg(rgb(0xd4d4d8))
        .flex()
        .items_center()
        .justify_center()
        .opacity(fade);
    if let Some(tex) = tex {
        slot = slot.child(img(tex).size_full().object_fit(ObjectFit::Contain));
    }
    slot
}

impl PhotoEditApp {
    fn measure_layer_bounds(entity: gpui::Entity<Self>, key: usize) -> impl IntoElement {
        canvas(
            move |bounds, _, cx| {
                entity.update(cx, |this, _| {
                    this.layer_bounds.insert(key, bounds);
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    fn layer_drag_ghost(&self) -> impl IntoElement {
        let Some(DragKind::LayerReorder {
            from,
            start_x,
            start_y,
            origin_x,
            origin_y,
            x,
            y,
            armed: true,
            ..
        }) = &self.drag
        else {
            return div().into_any_element();
        };
        let n = self.doc.as_ref().map(|d| d.layers.len()).unwrap_or(0);
        let label = if n > 0 && *from < n {
            let storage = n - 1 - from;
            self.doc
                .as_ref()
                .and_then(|d| d.layers.get(storage))
                .map(|l| l.name.clone())
                .unwrap_or_else(|| "...".into())
        } else {
            "...".into()
        };
        let gx = *origin_x + (*x - *start_x) - self.side_origin.0;
        let gy = *origin_y + (*y - *start_y) - self.side_origin.1;
        div()
            .id("layer-drag-ghost")
            .absolute()
            .left(px(gx))
            .top(px(gy))
            .opacity(0.72)
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(ui_kit::card())
            .text_color(ui_kit::chrome(0x0f172a))
            .text_xs()
            .border_1()
            .border_color(ui_kit::chrome(0x94a3b8))
            .whitespace_nowrap()
            .child(label)
            .into_any_element()
    }

    fn fit_label(&self) -> String {
        let Some(doc) = self.doc.as_ref() else {
            return "未打开".into();
        };
        if self.fit_hint.aspect_w == 0 || !self.fit_hint.bg_enabled {
            return format!("画布 {}×{}", doc.canvas_w, doc.canvas_h);
        }
        let scale = self.fit_hint.scale_for(doc.canvas_w, doc.canvas_h);
        let sheet_h = self.fit_hint.other_h.saturating_add(doc.canvas_h);
        let page_h = self.fit_hint.page_h(doc.canvas_w);
        if scale < 0.999 {
            format!(
                "装页偏高: 组高 {sheet_h} / 页高 {page_h} (缩尺 {:.0}%)",
                scale * 100.0
            )
        } else {
            format!("装得进 16:9 (组高 {sheet_h} ≤ 页高 {page_h})")
        }
    }

    fn fit_box(&self, text: String) -> impl IntoElement {
        let ok = text.contains("装得进");
        div()
            .mx_2()
            .my_1()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(if ok { rgb(0xdcfce7) } else { rgb(0xfef3c7) })
            .text_xs()
            .child(text)
    }

    fn tool_opts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut box_ = div().flex().flex_col().px_2().py_1().gap_1().text_xs();
        match self.mode {
            ToolMode::Heal | ToolMode::Clone => {
                box_ = box_
                    .child(self.brush_size_slider(cx))
                    .child(self.hardness_slider(cx));
            }
            ToolMode::Paint => {
                box_ = box_
                    .child(self.paint_color_row(cx))
                    .child(self.brush_size_slider(cx))
                    .child(self.hardness_slider(cx));
            }
            ToolMode::Eraser => {
                box_ = box_.child(self.brush_size_slider(cx)).child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(self.chip(
                            "erase_trace",
                            "痕迹",
                            self.erase_target == EraseTarget::Trace,
                            |this, _, cx| {
                                this.erase_target = EraseTarget::Trace;
                                this.notify_chrome(cx);
                            },
                            cx,
                        ))
                        .child(self.chip(
                            "erase_layer",
                            "图层",
                            self.erase_target == EraseTarget::Layer,
                            |this, _, cx| {
                                this.erase_target = EraseTarget::Layer;
                                this.notify_chrome(cx);
                            },
                            cx,
                        )),
                );
                if self.erase_target == EraseTarget::Trace {
                    box_ = box_.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(self.chip(
                                "erase_dab",
                                "笔尖",
                                self.trace_erase == TraceErase::Dab,
                                |this, _, cx| {
                                    this.trace_erase = TraceErase::Dab;
                                    this.notify_chrome(cx);
                                },
                                cx,
                            ))
                            .child(self.chip(
                                "erase_stroke",
                                "整笔",
                                self.trace_erase == TraceErase::Stroke,
                                |this, _, cx| {
                                    this.trace_erase = TraceErase::Stroke;
                                    this.notify_chrome(cx);
                                },
                                cx,
                            )),
                    );
                }
            }
            ToolMode::Wand => {
                box_ = box_.child(self.wand_tol_slider(cx)).child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(self.chip(
                            "wand_contig",
                            "连续",
                            self.wand_contiguous,
                            |this, _, cx| {
                                this.wand_contiguous = !this.wand_contiguous;
                                this.notify_chrome(cx);
                            },
                            cx,
                        ))
                        .child(self.chip(
                            "wand_aa",
                            "抗锯齿",
                            self.wand_antialias,
                            |this, _, cx| {
                                this.wand_antialias = !this.wand_antialias;
                                this.notify_chrome(cx);
                            },
                            cx,
                        )),
                );
            }
            _ => {}
        }
        if !self.import_options.is_empty() {
            box_ = box_.child(
                div()
                    .mt_1()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("从其它块导入"),
            );
            for opt in &self.import_options {
                let id = opt.id.clone();
                let label = opt.label.clone();
                box_ = box_.child(
                    div()
                        .id(SharedString::from(format!("imp-{id}")))
                        .px_1()
                        .py_1()
                        .rounded_sm()
                        .bg(ui_kit::chrome(0xe2e8f0))
                        .cursor_pointer()
                        .child(label)
                        .on_mouse_up(
                            gpui::MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.host_cmd = Some(HostCmd::RequestImport(id.clone()));
                                this.notify_chrome(cx);
                            }),
                        ),
                );
            }
        }
        box_
    }

    fn paint_color_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.paint_color;
        let paper = self
            .doc
            .as_ref()
            .map(|d| d.paper_rgb)
            .unwrap_or([245, 245, 240]);
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("photo_paint_swatch")
                    .relative()
                    .w(px(22.))
                    .h(px(22.))
                    .rounded_sm()
                    .overflow_hidden()
                    .border_1()
                    .border_color(ui_kit::chrome(0x94a3b8))
                    .cursor_pointer()
                    .hover(|s| s.border_color(ui_kit::chrome(0x334155)))
                    .child(apply_bg::palette::checkerboard(4.0))
                    .child(div().absolute().inset_0().bg(gpui::rgba(
                        (u32::from(c[0]) << 24)
                            | (u32::from(c[1]) << 16)
                            | (u32::from(c[2]) << 8)
                            | u32::from(self.paint_alpha),
                    )))
                    .child(
                        canvas(
                            {
                                let entity = cx.entity().clone();
                                move |bounds, _, cx| {
                                    entity.update(cx, |this, _| {
                                        this.paint_swatch_bounds = bounds;
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_color_picker(cx);
                        }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .text_color(ui_kit::chrome(0x64748b))
                    .child(format!("点色块开调色盘 · {} 取样", apply_bg::alt_mod())),
            )
            .child(self.chip(
                "paper_c",
                "谱纸",
                false,
                move |this, _, cx| {
                    this.set_paint_color(paper, cx);
                },
                cx,
            ))
            .child(self.chip(
                "ink_c",
                "墨",
                false,
                |this, _, cx| {
                    this.set_paint_color([32, 32, 32], cx);
                },
                cx,
            ))
    }

    fn brush_size_slider(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let size_frac = brush_size_to_t(self.brush, BRUSH_MIN, self.brush_size_max());
        let brush_px = self.brush.round() as i32;
        self.frac_slider(
            "photo_brush_size_track",
            size_frac,
            format!("{brush_px}px"),
            SliderKind::BrushSize,
            cx,
        )
    }

    fn hardness_slider(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.frac_slider(
            "photo_hardness_track",
            self.brush_hardness.clamp(0.0, 1.0),
            format!("硬度 {:.0}%", self.brush_hardness * 100.0),
            SliderKind::Hardness,
            cx,
        )
    }

    fn wand_tol_slider(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = (self.wand_tol as f32 / WAND_TOL_MAX as f32).clamp(0.0, 1.0);
        self.frac_slider(
            "photo_wand_tol_track",
            t,
            format!("容差 {}", self.wand_tol),
            SliderKind::WandTol,
            cx,
        )
    }

    fn frac_slider(
        &self,
        id: &'static str,
        frac: f32,
        caption: String,
        kind: SliderKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let frac = frac.clamp(0.0, 1.0);
        let (cap_at, cap_ml) = caption_shift(frac);
        div()
            .relative()
            .w_full()
            .h(px(28.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.drag = Some(DragKind::Slider(kind));
                    this.set_slider_from_x(f32::from(ev.position.x), kind, window, cx);
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, ev: &gpui::MouseMoveEvent, window, cx| {
                    if matches!(this.drag, Some(DragKind::Slider(k)) if k == kind) {
                        this.set_slider_from_x(f32::from(ev.position.x), kind, window, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if matches!(this.drag, Some(DragKind::Slider(k)) if k == kind) {
                        if kind.previews_grade() {
                            this.commit_live_tone();
                        }
                        this.drag = None;
                        this.notify_chrome(cx);
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(cap_at))
                    .bottom(px(16.))
                    .ml(px(cap_ml))
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(ui_kit::chrome(0x64748b))
                    .child(caption),
            )
            .child(
                div()
                    .id(id)
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(14.))
                    .rounded_full()
                    .bg(ui_kit::chrome(0xe2e8f0))
                    .border_1()
                    .border_color(ui_kit::chrome(0x94a3b8))
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        canvas(
                            {
                                let entity = cx.entity().clone();
                                move |bounds, _, cx| {
                                    entity.update(cx, |this, _| {
                                        *this.slider_track_mut(kind) = bounds;
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .size_full()
                        .absolute(),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(relative(frac))
                            .bg(ui_kit::chrome(0x2563eb))
                            .rounded_full(),
                    ),
            )
    }

    fn grade_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .gap_1()
            .px_2()
            .py_1()
            .child(self.chip(
                "grade_tools",
                "工具",
                self.grade_pane == GradePane::Tool,
                |this, _, cx| this.toggle_grade(GradePane::Tool, cx),
                cx,
            ))
            .child(self.chip(
                "grade_filters",
                "滤镜",
                self.grade_pane == GradePane::Filters,
                |this, _, cx| this.toggle_grade(GradePane::Filters, cx),
                cx,
            ))
            .child(self.chip(
                "grade_tone",
                "调整",
                self.grade_pane == GradePane::Tone,
                |this, _, cx| this.toggle_grade(GradePane::Tone, cx),
                cx,
            ))
    }

    fn grade_body(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let body = div()
            .id("photo_grade_body")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        match self.grade_pane {
            GradePane::Filters => body.child(self.filter_pane(cx)),
            GradePane::Tone => body.child(self.tone_pane(cx)),
            GradePane::Tool => body.child(self.tool_opts(cx)),
        }
    }

    fn filter_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut row = div().flex().flex_row().flex_wrap().gap_1().px_2().pt_1();
        for look in Look::ONCE {
            row = row.child(self.chip(
                look.id(),
                look.label(),
                false,
                move |this, _, cx| this.apply_look(look, cx),
                cx,
            ));
        }
        let mut col = div().flex().flex_col().px_2().py_1().gap_1().text_xs();
        for kind in FilterSlider::ALL {
            col = col.child(self.filter_slider(kind, cx));
        }
        div().flex().flex_col().gap_1().child(row).child(col)
    }

    fn filter_slider(&self, kind: FilterSlider, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.filter_amt.slot(kind.index());
        self.frac_slider(
            kind.id(),
            v,
            filter_caption(kind.index(), v),
            SliderKind::Filter(kind),
            cx,
        )
    }

    fn tone_pane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().flex().flex_col().px_2().py_1().gap_1().text_xs();
        col = col.child(self.chip(
            Look::GrayWorld.id(),
            Look::GrayWorld.label(),
            false,
            |this, _, cx| this.apply_look(Look::GrayWorld, cx),
            cx,
        ));
        for kind in ToneSlider::ALL {
            col = col.child(self.tone_slider(kind, cx));
        }
        col
    }

    fn tone_slider(&self, kind: ToneSlider, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.tone.slot(kind.index());
        self.bipolar_slider(
            kind.id(),
            v,
            tone_caption(kind.index(), v),
            SliderKind::Tone(kind),
            cx,
        )
    }

    fn bipolar_slider(
        &self,
        id: &'static str,
        value: f32,
        caption: SharedString,
        kind: SliderKind,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let frac = ((value + 1.0) * 0.5).clamp(0.0, 1.0);
        let left = frac.min(0.5);
        let span = (frac - 0.5).abs().max(0.01);
        let (cap_at, cap_ml) = caption_shift(frac);
        div()
            .relative()
            .w_full()
            .h(px(28.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.drag = Some(DragKind::Slider(kind));
                    this.set_slider_from_x(f32::from(ev.position.x), kind, window, cx);
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, ev: &gpui::MouseMoveEvent, window, cx| {
                    if matches!(this.drag, Some(DragKind::Slider(k)) if k == kind) {
                        this.set_slider_from_x(f32::from(ev.position.x), kind, window, cx);
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if matches!(this.drag, Some(DragKind::Slider(k)) if k == kind) {
                        if kind.previews_grade() {
                            this.commit_live_tone();
                        }
                        this.drag = None;
                        this.notify_chrome(cx);
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(cap_at))
                    .bottom(px(16.))
                    .ml(px(cap_ml))
                    .whitespace_nowrap()
                    .text_xs()
                    .text_color(ui_kit::chrome(0x64748b))
                    .child(caption),
            )
            .child(
                div()
                    .id(id)
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(14.))
                    .rounded_full()
                    .bg(ui_kit::chrome(0xe2e8f0))
                    .border_1()
                    .border_color(ui_kit::chrome(0x94a3b8))
                    .overflow_hidden()
                    .cursor_pointer()
                    .child(
                        canvas(
                            {
                                let entity = cx.entity().clone();
                                move |bounds, _, cx| {
                                    entity.update(cx, |this, _| {
                                        *this.slider_track_mut(kind) = bounds;
                                    });
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .size_full()
                        .absolute(),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(left))
                            .w(relative(span))
                            .bg(ui_kit::chrome(0x2563eb)),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(0.5))
                            .ml(px(-0.5))
                            .w(px(1.))
                            .bg(ui_kit::chrome(0x64748b)),
                    ),
            )
    }
}

/// 文字跟着拇指走, 靠左时往右长, 靠右时往左收, 避免被滚动容器从边上裁掉.
fn caption_shift(frac: f32) -> (f32, f32) {
    let frac = frac.clamp(0.0, 1.0);
    if frac < 0.42 {
        (frac, 0.0)
    } else if frac > 0.7 {
        (frac, -52.0)
    } else {
        (frac, -20.0)
    }
}
