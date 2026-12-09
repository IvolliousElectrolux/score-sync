//! 打开 / 保存 / 导出 / 更新检查.

use super::ScoreSyncApp;
use super::*;

impl ScoreSyncApp {
    pub(super) fn start_update_check(&mut self, cx: &mut Context<Self>) {
        if !ui_kit::check_updates() {
            return;
        }
        let (tx, rx) = async_channel::bounded::<crate::update::UpdateInfo>(1);
        std::thread::spawn(move || {
            if let crate::update::UpdateCheck::Available(info) = crate::update::check_latest() {
                let _ = tx.send_blocking(info);
            }
        });
        cx.spawn(async move |this, cx| {
            if let Ok(info) = rx.recv().await {
                this.update(cx, |view, cx| {
                    view.pending_update = Some(info);
                    view.try_show_update_dialog(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    pub(super) fn try_show_update_dialog(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let Some(info) = self.pending_update.take() else {
            return;
        };
        self.show_update_offer(info, cx);
    }

    fn show_update_offer(&mut self, info: crate::update::UpdateInfo, cx: &mut Context<Self>) {
        self.update_scroll.set_offset(point(px(0.), px(0.)));
        self.dialog = Some(update_dialog(&info));
        self.update_offer = Some(info);
        self.update_dl = None;
        cx.notify();
    }

    pub(super) fn dismiss_dialog(&mut self, cx: &mut Context<Self>) {
        if matches!(self.dialog, Some(DialogKind::UpdateAvailable { .. })) {
            self.cancel_update_download();
            self.update_offer = None;
        }
        self.dialog = None;
        self.try_show_update_dialog(cx);
        cx.notify();
    }

    pub(super) fn close_update_dialog(&mut self, cx: &mut Context<Self>) {
        self.cancel_update_download();
        self.update_offer = None;
        self.pending_update = None;
        self.dialog = None;
        cx.notify();
    }

    pub(super) fn watch_opened_urls(
        &mut self,
        rx: async_channel::Receiver<Vec<PathBuf>>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Ok(paths) = rx.recv().await {
                this.update(cx, |view, cx| view.load_paths(paths, cx)).ok();
            }
        })
        .detach();
    }

    pub(super) fn start_update_install(&mut self, cx: &mut Context<Self>) {
        if self
            .update_dl
            .as_ref()
            .is_some_and(|dl| matches!(dl.phase, UpdatePhase::Downloading | UpdatePhase::Applying))
        {
            return;
        }
        self.refresh_dirty_from_panels(cx);
        if self.dirty {
            self.dialog = Some(DialogKind::UnsavedUpdate);
            cx.notify();
            return;
        }
        self.begin_update_download(cx);
    }

    pub(super) fn begin_update_download(&mut self, cx: &mut Context<Self>) {
        let Some(info) = self.update_offer.clone() else {
            return;
        };
        let Some(asset) = info.asset.clone() else {
            return;
        };
        if !crate::update_apply::supports_auto_update() {
            return;
        }
        if let Some(prev) = &self.update_dl {
            prev.cancel.store(true, Ordering::Relaxed);
        }
        self.update_gen = self.update_gen.wrapping_add(1);
        let gen = self.update_gen;
        let cancel = Arc::new(AtomicBool::new(false));
        self.dialog = Some(update_dialog(&info));
        self.update_dl = Some(UpdateDownload {
            received: 0,
            total: (asset.size > 0).then_some(asset.size),
            phase: UpdatePhase::Downloading,
            cancel: cancel.clone(),
        });
        cx.notify();
        let (tx, rx) = async_channel::unbounded();
        std::thread::spawn(move || {
            let result = crate::update_apply::download_verified(&asset, &cancel, |got, total| {
                let _ = tx.try_send((gen, UpdateEvent::Progress(got, total)));
            });
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send_blocking((gen, UpdateEvent::Cancelled));
                return;
            }
            match result {
                Ok(path) => {
                    let _ = tx.send_blocking((gen, UpdateEvent::Applying));
                    if cancel.load(Ordering::Relaxed) {
                        let _ = tx.send_blocking((gen, UpdateEvent::Cancelled));
                        return;
                    }
                    match crate::update_apply::apply_downloaded(&path, &cancel) {
                        Ok(crate::update_apply::ApplyOutcome::Restarting) => {
                            let _ = tx.send_blocking((gen, UpdateEvent::Restart));
                        }
                        Ok(crate::update_apply::ApplyOutcome::OpenedDiskImage) => {
                            let _ = tx.send_blocking((gen, UpdateEvent::Manual));
                        }
                        Err(crate::update_apply::UpdateFailure::Cancelled) => {
                            let _ = tx.send_blocking((gen, UpdateEvent::Cancelled));
                        }
                        Err(err) => {
                            let _ = tx.send_blocking((gen, UpdateEvent::Failed(err)));
                        }
                    }
                }
                Err(crate::update_apply::UpdateFailure::Cancelled) => {
                    let _ = tx.send_blocking((gen, UpdateEvent::Cancelled));
                }
                Err(err) => {
                    let _ = tx.send_blocking((gen, UpdateEvent::Failed(err)));
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Ok((gen, event)) = rx.recv().await {
                let stop = this
                    .update(cx, |view, cx| view.on_update_event(gen, event, cx))
                    .unwrap_or(true);
                if stop {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_update_event(&mut self, gen: u64, event: UpdateEvent, cx: &mut Context<Self>) -> bool {
        if gen != self.update_gen || self.update_dl.is_none() {
            return true;
        }
        match event {
            UpdateEvent::Progress(got, total) => {
                if let Some(dl) = self.update_dl.as_mut() {
                    dl.received = got;
                    if total.is_some() {
                        dl.total = total;
                    }
                }
                cx.notify();
                false
            }
            UpdateEvent::Applying => {
                if let Some(dl) = self.update_dl.as_mut() {
                    dl.phase = UpdatePhase::Applying;
                }
                cx.notify();
                false
            }
            UpdateEvent::Restart => {
                self.allow_close = true;
                self.dirty = false;
                cx.quit();
                true
            }
            UpdateEvent::Manual => {
                if let Some(dl) = self.update_dl.as_mut() {
                    dl.phase = UpdatePhase::Manual;
                }
                cx.notify();
                true
            }
            UpdateEvent::Failed(err) => {
                let message = explain_update(&err);
                if let Some(dl) = self.update_dl.as_mut() {
                    dl.phase = UpdatePhase::Failed(message);
                }
                cx.notify();
                true
            }
            UpdateEvent::Cancelled => {
                self.update_dl = None;
                cx.notify();
                true
            }
        }
    }

    pub(super) fn cancel_update_download(&mut self) {
        let running = self
            .update_dl
            .as_ref()
            .is_some_and(|dl| matches!(dl.phase, UpdatePhase::Downloading | UpdatePhase::Applying));
        if running {
            if let Some(dl) = &self.update_dl {
                dl.cancel.store(true, Ordering::Relaxed);
            }
            self.update_gen = self.update_gen.wrapping_add(1);
        }
        self.update_dl = None;
    }

    pub(super) fn dismiss_error_overlays(&mut self, cx: &mut Context<Self>) {
        self.apply_bg.update(cx, |v, cx| v.clear_error(cx));
        self.score_video.update(cx, |v, cx| v.clear_error(cx));
    }

    /// Esc: 关掉普通提示/子面板错误, 确认关窗/新建的对话框也取消.
    pub(super) fn dismiss_blocking_overlays(&mut self, cx: &mut Context<Self>) {
        if self.settings_capture.is_some() {
            self.end_shortcut_capture(cx);
            return;
        }
        let confirm = matches!(
            self.dialog,
            Some(
                DialogKind::UnsavedExit
                    | DialogKind::UnsavedNew
                    | DialogKind::UnsavedUpdate
                    | DialogKind::UnsavedPhoto { .. }
                    | DialogKind::SwitchLayout { .. }
                    | DialogKind::UpdateAvailable { .. }
            )
        );
        if self.settings_open && !confirm {
            self.close_settings(cx);
            return;
        }
        if self.pdf_import.is_some() {
            self.close_import_dialog(cx);
            return;
        }
        if self.bg.pick_open {
            self.bg.pick_open = false;
            cx.notify();
            return;
        }
        if self.bg.batch_open {
            self.bg.batch_open = false;
            cx.notify();
            return;
        }
        if self.close_organize_menu() {
            cx.notify();
            return;
        }
        if self.page_organize.is_some() {
            self.close_page_organize(cx);
            return;
        }
        self.dismiss_error_overlays(cx);
        match self.dialog {
            Some(
                DialogKind::UnsavedExit | DialogKind::UnsavedNew | DialogKind::UnsavedPhoto { .. },
            ) => {
                self.dialog = None;
                cx.notify();
            }
            Some(DialogKind::UnsavedUpdate) => {
                self.dialog = None;
                if let Some(info) = self.update_offer.clone() {
                    self.pending_update = Some(info);
                }
                self.try_show_update_dialog(cx);
            }
            Some(
                DialogKind::Info { .. }
                | DialogKind::Help
                | DialogKind::SwitchLayout { .. }
                | DialogKind::UpdateAvailable { .. },
            ) => {
                self.dismiss_dialog(cx);
            }
            None => {}
        }
    }
    pub(super) fn load_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut projects = Vec::new();
        let mut openables = Vec::new();
        for path in paths {
            if !path.is_file() {
                self.show_error(
                    "无法打开",
                    crate::error::Error::msg(format!("找不到文件:\n{}", path.display())),
                    cx,
                );
                continue;
            }
            if is_project_path(&path) {
                projects.push(path);
            } else if is_pdf_path(&path) || is_image_path(&path) {
                openables.push(path);
            } else {
                self.show_error(
                    "无法打开",
                    crate::error::Error::msg(format!(
                        "不是 Score Sync 能打开的文件 (要 .staffcrop 工程, 或图片/PDF):\n{}",
                        path.display()
                    )),
                    cx,
                );
            }
        }

        if let Some(proj) = projects.pop() {
            self.open_project_path(proj, cx);
            if projects.is_empty() && openables.is_empty() {
                return;
            }
        }

        if !openables.is_empty() {
            self.import_dialog_add_paths(openables, cx);
            return;
        }
        cx.notify();
    }

    #[allow(dead_code)]
    pub(super) fn add_image_files(
        &mut self,
        images: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) -> usize {
        let mut added = 0usize;
        for path in images {
            match image::open(&path) {
                Ok(im) => {
                    let rgb = im.to_rgb8();
                    match self.doc.add_page(path.clone(), rgb, true) {
                        Ok(_) => {
                            added += 1;
                            self.mark_dirty();
                            self.video_pool_needs_diff = true;
                        }
                        Err(e) => {
                            self.show_error(
                                "打开失败",
                                crate::error::Error::msg(format!("{}: {e}", path.display())),
                                cx,
                            );
                        }
                    }
                }
                Err(e) => {
                    self.show_error("打开失败", crate::error::Error::image_open(&path, e), cx);
                }
            }
        }
        added
    }

    #[allow(dead_code)]
    pub(super) fn start_pdf_load(&mut self, pdfs: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.start_import_jobs(
            pdfs.into_iter()
                .map(|path| ImportJob::Pdf {
                    path,
                    scales: Vec::new(),
                    fit: None,
                    pages: Vec::new(),
                })
                .collect(),
            true,
            cx,
        );
    }

    pub(super) fn start_import_jobs(
        &mut self,
        jobs: Vec<ImportJob>,
        record_undo: bool,
        cx: &mut Context<Self>,
    ) {
        if record_undo && !jobs.is_empty() {
            self.push_crop_undo_page_structure();
        }
        let summary = jobs
            .iter()
            .filter_map(|j| match j {
                ImportJob::Pdf { path, .. } | ImportJob::Image { path, .. } => {
                    path.file_name()?.to_str()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        crate::trace::log(&format!("ui: 开始导入 {} 项: {summary}", jobs.len()));
        let gen = self.pdf_load_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let token = Arc::clone(&self.pdf_load_gen);
        self.pdf_importing = true;
        self.status = format!("后台导入中… ({summary})").into();
        self.hint = self.status.clone();
        cx.notify();

        let (tx, rx) = async_channel::unbounded::<PdfLoadMsg>();
        let ink = self.doc.ink_threshold;
        let margin = self.doc.margin;
        let pack_lines = self.doc.staff_pack_lines;
        let pack_mode = self.doc.staff_pack_mode;
        std::thread::spawn(move || {
            for job in jobs {
                if token.load(Ordering::SeqCst) != gen {
                    break;
                }
                match job {
                    ImportJob::Image { path, target } => {
                        let _ = tx.send_blocking(PdfLoadMsg::Image { path, target });
                    }
                    ImportJob::Pdf {
                        path: pdf,
                        scales,
                        fit,
                        pages,
                    } => {
                        let name = pdf
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("pdf")
                            .to_string();
                        let token_loop = Arc::clone(&token);
                        let mut done = 0usize;
                        let result = pdf::pdf_pages_to_tmp_images_streaming(
                            &pdf,
                            ink,
                            margin,
                            pack_lines,
                            pack_mode,
                            &scales,
                            fit,
                            &pages,
                            move || token_loop.load(Ordering::SeqCst) == gen,
                            |i, total, page| {
                                done += 1;
                                let msg = match page {
                                    pdf::StreamedPdfPage::Raster(path) => PdfLoadMsg::Page {
                                        path,
                                        index: i,
                                        done,
                                        total,
                                        pdf_name: name.clone(),
                                    },
                                    pdf::StreamedPdfPage::Vector {
                                        source,
                                        preview_png,
                                        no_staff,
                                    } => PdfLoadMsg::VectorPage {
                                        source,
                                        bands_empty: no_staff,
                                        preview_png,
                                        index: i,
                                        done,
                                        total,
                                        pdf_name: name.clone(),
                                    },
                                };
                                let _ = tx.send_blocking(msg);
                            },
                        );
                        if token.load(Ordering::SeqCst) != gen {
                            break;
                        }
                        match result {
                            Ok(n) => {
                                let _ = tx.send_blocking(PdfLoadMsg::Done {
                                    pdf_name: name,
                                    pages: n,
                                });
                            }
                            Err(e) => {
                                let _ = tx.send_blocking(PdfLoadMsg::Err {
                                    pdf_name: name,
                                    message: e.to_string(),
                                });
                            }
                        }
                    }
                }
            }
            if token.load(Ordering::SeqCst) == gen {
                let _ = tx.send_blocking(PdfLoadMsg::AllFinished);
            }
        });

        cx.spawn(async move |this, cx| {
            let mut pages_since_yield = 0u32;
            while let Ok(msg) = rx.recv().await {
                let stop = matches!(msg, PdfLoadMsg::AllFinished);
                let is_page =
                    matches!(msg, PdfLoadMsg::Page { .. } | PdfLoadMsg::VectorPage { .. });
                this.update(cx, |view, cx| {
                    if view.pdf_load_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    match msg {
                        PdfLoadMsg::Page {
                            path,
                            index,
                            done,
                            total,
                            pdf_name,
                        } => {
                            let was_empty = view.doc.pages.is_empty();
                            let display =
                                PathBuf::from(format!("{pdf_name}_p{:03}.png", index + 1));
                            crate::trace::log(&format!(
                                "ui: 登记 PDF 页 {done}/{total} (原第 {}, run_detect=false)",
                                index + 1
                            ));
                            match view.doc.add_page_from_disk(
                                display,
                                path.clone(),
                                was_empty,
                                false,
                            ) {
                                Ok(_) => {
                                    view.mark_dirty();
                                    let refresh = was_empty || done == total || done % 8 == 0;
                                    if refresh {
                                        if was_empty {
                                            view.refresh_render(cx);
                                        }
                                        view.status = format!(
                                            "PDF {pdf_name}: 已载入 {done}/{total} 页 (共 {} 页)",
                                            view.doc.pages.len()
                                        )
                                        .into();
                                        view.hint = view.status.clone();
                                        cx.notify();
                                    }
                                }
                                Err(e) => {
                                    view.show_error(
                                        "打开失败",
                                        crate::error::Error::image_open(&path, e),
                                        cx,
                                    );
                                }
                            }
                        }
                        PdfLoadMsg::VectorPage {
                            source,
                            bands_empty,
                            preview_png,
                            index,
                            done,
                            total,
                            pdf_name,
                        } => {
                            let was_empty = view.doc.pages.is_empty();
                            let display =
                                PathBuf::from(format!("{pdf_name}_p{:03}.pdf", index + 1));
                            match view
                                .doc
                                .add_vector_page(display, preview_png, source, was_empty)
                            {
                                Ok(_) => {
                                    view.mark_dirty();
                                    view.video_pool_needs_diff = true;
                                    let note = if bands_empty {
                                        " (没有长水平谱线, 已收成整页一块)"
                                    } else {
                                        ""
                                    };
                                    view.status = format!(
                                        "PDF {pdf_name}: 矢量页 {done}/{total}{note} (共 {} 页)",
                                        view.doc.pages.len()
                                    )
                                    .into();
                                    view.hint = view.status.clone();
                                    if was_empty {
                                        view.refresh_render(cx);
                                    }
                                    cx.notify();
                                }
                                Err(e) => {
                                    view.show_error("打开失败", crate::error::Error::msg(e), cx);
                                }
                            }
                        }
                        PdfLoadMsg::Image { path, target } => {
                            view.import_one_image(path, target, cx);
                        }
                        PdfLoadMsg::Done { pdf_name, pages } => {
                            view.status = format!("PDF {pdf_name} 完成: {pages} 页已载入.").into();
                            view.hint = view.status.clone();
                            cx.notify();
                        }
                        PdfLoadMsg::Err { pdf_name, message } => {
                            view.show_error(
                                "PDF 转换失败",
                                crate::error::Error::PdfOpen(format!("{pdf_name}\n{message}")),
                                cx,
                            );
                        }
                        PdfLoadMsg::AllFinished => {
                            crate::trace::log("ui: 导入全部登记完成 (识别已写入 sidecar)");
                            view.pdf_importing = false;
                            view.refresh_render(cx);
                            view.start_hydrate_all(true, cx);
                            view.request_organize_thumbs(cx);
                        }
                    }
                })
                .ok();
                if stop {
                    break;
                }
                if is_page {
                    pages_since_yield += 1;
                    if pages_since_yield % 8 == 0 {
                        cx.background_executor()
                            .timer(Duration::from_millis(8))
                            .await;
                    }
                }
            }
        })
        .detach();
    }

    fn import_one_image(
        &mut self,
        path: PathBuf,
        target: Option<(u32, u32, bool)>,
        cx: &mut Context<Self>,
    ) {
        match image::open(&path) {
            Ok(im) => {
                let mut rgb = im.to_rgb8();
                if let Some((tw, th, lock)) = target {
                    rgb = if lock {
                        crate::pdf::scale_rgb_to_width(rgb, tw)
                    } else {
                        crate::pdf::scale_rgb_to_size(rgb, tw, th)
                    };
                }
                let was_empty = self.doc.pages.is_empty();
                match self.doc.add_page(path.clone(), rgb, was_empty) {
                    Ok(_) => {
                        self.mark_dirty();
                        self.video_pool_needs_diff = true;
                        self.status = format!(
                            "已导入图片 {} (共 {} 页)",
                            path.file_name().and_then(|s| s.to_str()).unwrap_or("img"),
                            self.doc.pages.len()
                        )
                        .into();
                        self.hint = self.status.clone();
                        if was_empty {
                            self.refresh_render(cx);
                        }
                        cx.notify();
                    }
                    Err(e) => {
                        self.show_error(
                            "打开失败",
                            crate::error::Error::msg(format!("{}: {e}", path.display())),
                            cx,
                        );
                    }
                }
            }
            Err(e) => {
                self.show_error("打开失败", crate::error::Error::image_open(&path, e), cx);
            }
        }
    }

    pub(super) fn spawn_native_dialog<T, F, A>(cx: &mut Context<Self>, work: F, apply: A)
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
        A: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        let (tx, rx) = async_channel::bounded::<T>(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(work());
        });
        cx.spawn(async move |this, cx| {
            if let Ok(val) = rx.recv().await {
                this.update(cx, |view, cx| apply(view, val, cx)).ok();
            }
        })
        .detach();
    }

    pub(super) fn open_file(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.open_import_dialog(cx);
    }

    pub(super) fn open_project(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        Self::spawn_native_dialog(
            cx,
            || {
                crate::macro_log::intercept_paths("open_project", || {
                    rfd::FileDialog::new()
                        .set_title("打开工程")
                        .add_filter("Score Sync 工程", &["staffcrop"])
                        .pick_file()
                        .map(|path| vec![path])
                })
                .and_then(|paths| paths.into_iter().next())
            },
            |this, file, cx| {
                if let Some(path) = file {
                    this.open_project_path(path, cx);
                }
            },
        );
    }

    pub(super) fn open_project_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        crate::macro_log::note_opened_file("project", &path);
        if self.opening || self.saving {
            self.status = "工程读写进行中, 请稍候…".into();
            self.hint = self.status.clone();
            cx.notify();
            return;
        }
        self.flush_mask_to_doc(cx);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("project")
            .to_string();
        self.opening = true;
        self.open_progress = format!("正在打开 {name}…").into();
        self.status = self.open_progress.clone();
        self.hint = self.status.clone();
        self.save_spin_phase = 0.0;
        cx.notify();
        self.start_busy_spinner(cx);
        if self.pdf_import.is_some() {
            self.close_import_dialog(cx);
        }
        if self.page_organize.is_some() {
            self.close_page_organize(cx);
        }
        if self.photo_open() {
            self.close_photo_session(cx);
        }
        self.abandon_pdf_import();
        let path_bg = path.clone();
        let (tx, rx) = async_channel::bounded::<Result<DocState, String>>(1);
        let (ptx, prx) = async_channel::unbounded::<crate::project::LoadProgress>();
        std::thread::spawn(move || {
            let started = Instant::now();
            let result = project::load_project_reporting(&path_bg, |progress| {
                let _ = ptx.send_blocking(progress);
            });
            crate::trace::log(&format!(
                "open_project: load_project {}ms ok={}",
                started.elapsed().as_millis(),
                result.is_ok()
            ));
            let _ = tx.send_blocking(result);
        });
        let open_name = name.clone();
        cx.spawn(async move |this, cx| loop {
            let Ok(mut latest) = prx.recv().await else {
                break;
            };
            while let Ok(next) = prx.try_recv() {
                latest = next;
            }
            let text = if latest.total > 0 {
                format!(
                    "正在打开 {open_name}: {} ({}/{})",
                    latest.stage, latest.done, latest.total
                )
            } else {
                format!("正在打开 {open_name}: {}", latest.stage)
            };
            this.update(cx, |view, cx| {
                if !view.opening {
                    return;
                }
                view.open_progress = text.into();
                view.status = view.open_progress.clone();
                view.hint = view.status.clone();
                cx.notify();
            })
            .ok();
            cx.background_executor()
                .timer(Duration::from_millis(33))
                .await;
        })
        .detach();

        cx.spawn(async move |this, cx| {
            let result = rx.recv().await;
            let apply_started = Instant::now();
            this.update(cx, |view, cx| {
                view.opening = false;
                view.open_progress = SharedString::default();
                match result {
                    Ok(Ok(doc)) => {
                        let video_snap = doc.video_state.clone();
                        let old_doc = std::mem::replace(&mut view.doc, doc);
                        std::thread::spawn(move || drop(old_doc));
                        view.project_path = Some(path.clone());
                        view.dirty = false;
                        view.clear_org_thumbs();
                        view.video_pool_all_dirty = false;
                        view.video_pool_dirty.clear();
                        view.seed_video_pool_sig();
                        config::remember_last_project(&path);
                        view.drag = None;
                        view.dialog = None;
                        view.tab_menu = None;
                        view.param_edit = None;
                        view.region_y_edit = None;
                        view.crop_histories.clear();
                        view.page_struct_history = CropHistory::default();
                        view.bg_history = BgHistory::default();
                        view.guide_undo.clear();
                        view.guide_redo.clear();
                        view.align_all_running = false;
                        view.align_all_gen = view.align_all_gen.wrapping_add(1);
                        view.side_tool = SideTool::Crop;
                        view.canvas_tool = CanvasTool::Normal;
                        view.mask_target = None;
                        view.mask_tool.update(cx, |m, cx| m.clear_view("", cx));
                        view.score_video
                            .update(cx, |v, cx| v.load_timeline_snapshot(video_snap, cx));
                        view.user_zoomed = false;
                        view.zoom = 1.0;
                        view.pan = point(0.0, 0.0);
                        let mask_prefs = view.doc.mask_prefs.clone();
                        let g_global = view.doc.guides_global;
                        let g_sync = view.doc.guides_sync_positions;
                        view.mask_tool.update(cx, |m, _| {
                            m.apply_color_prefs(mask_prefs);
                            m.set_guide_prefs(g_global, g_sync);
                            m.set_preview_only(false);
                        });
                        view.spread_selected.clear();
                        view.spread_anchor = None;
                        view.spread_seam = None;
                        view.spread_clip.clear();
                        view.organize_clip.clear();
                        view.spread_drag = None;
                        view.spread_menu = None;
                        view.refresh_render(cx);
                        view.sync_bg_ui_from_doc(cx);
                        view.start_hydrate_all(false, cx);
                        if view.doc.is_spread() {
                            view.request_organize_thumbs(cx);
                        }
                        view.status = format!(
                            "已打开工程: {} ({} 页, {} 组)",
                            path.file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("project"),
                            view.doc.pages.len(),
                            view.doc.groups.len()
                        )
                        .into();
                        view.hint = view.status.clone();
                        view.try_show_update_dialog(cx);
                    }
                    Ok(Err(e)) => {
                        if config::load().last_project == path.display().to_string() {
                            config::forget_last_project();
                        }
                        view.show_error(
                            "无法打开工程",
                            crate::error::Error::project(format!(
                                "{e}\n\n文件: {}",
                                path.display()
                            )),
                            cx,
                        );
                    }
                    Err(_) => {
                        view.show_error(
                            "打开工程失败",
                            crate::error::Error::msg("后台打开通道已关闭."),
                            cx,
                        );
                    }
                }
                crate::trace::log(&format!(
                    "open_project: 主线程套用 {}ms",
                    apply_started.elapsed().as_millis()
                ));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 新建空白工程: 有未保存改动时先确认.
    pub(super) fn request_new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening || self.saving {
            self.status = "工程读写进行中, 请稍候…".into();
            self.hint = self.status.clone();
            cx.notify();
            return;
        }
        self.refresh_dirty_from_panels(cx);
        if self.dirty {
            self.dialog = Some(DialogKind::UnsavedNew);
            cx.notify();
            return;
        }
        let _ = window;
        self.do_new_project(cx);
    }

    /// 丢掉进行中的 PDF 导入与全量 hydrate, 避免页回调写进新工程.
    pub(super) fn abandon_pdf_import(&mut self) {
        let _ = self.pdf_load_gen.fetch_add(1, Ordering::SeqCst);
        self.pdf_importing = false;
        self.hydrate_gen = self.hydrate_gen.wrapping_add(1);
        self.page_load_gen = self.page_load_gen.wrapping_add(1);
    }

    /// 清空当前文档/视频/蒙版状态, 回到可重新导入的空白工程.
    pub(super) fn do_new_project(&mut self, cx: &mut Context<Self>) {
        self.abandon_pdf_import();
        if self.pdf_import.is_some() {
            self.close_import_dialog(cx);
        }
        if self.page_organize.is_some() {
            self.close_page_organize(cx);
        }
        if self.photo_open() {
            self.close_photo_session(cx);
        }
        let mask_prefs = self.doc.mask_prefs.clone();
        self.flush_mask_to_doc(cx);
        self.doc = DocState::new();
        self.doc.mask_prefs = mask_prefs.clone();
        self.project_path = None;
        self.dirty = false;
        self.clear_org_thumbs();
        self.video_pool_all_dirty = true;
        self.video_pool_dirty.clear();
        self.video_pool_sig.clear();
        self.video_pool_sig_ready = true;
        self.video_pool_needs_diff = false;
        self.drag = None;
        self.dialog = None;
        self.spread_selected.clear();
        self.spread_anchor = None;
        self.spread_seam = None;
        self.spread_clip.clear();
        self.organize_clip.clear();
        self.spread_drag = None;
        self.spread_menu = None;
        self.tab_menu = None;
        self.param_edit = None;
        self.region_y_edit = None;
        self.crop_histories.clear();
        self.page_struct_history = CropHistory::default();
        self.bg_history = BgHistory::default();
        self.guide_undo.clear();
        self.guide_redo.clear();
        self.align_all_running = false;
        self.align_all_gen = self.align_all_gen.wrapping_add(1);
        self.side_tool = SideTool::Crop;
        self.canvas_tool = CanvasTool::Normal;
        self.mask_target = None;
        self.mask_tool.update(cx, |m, cx| {
            m.clear_view("", cx);
            m.apply_color_prefs(mask_prefs);
            m.set_preview_only(false);
        });
        self.score_video.update(cx, |v, cx| {
            v.load_timeline_snapshot(score_video::model::TimelineSnapshot::default(), cx);
            v.set_pool(Vec::new(), cx);
        });
        self.retire_current_render_image();
        self.img_w = 0;
        self.img_h = 0;
        self.user_zoomed = false;
        self.zoom = 1.0;
        self.pan = point(0.0, 0.0);
        self.status = format!(
            "已新建空白工程. 可用 {}O 导入图片/PDF.",
            apply_bg::primary_mod()
        )
        .into();
        self.hint = self.status.clone();
        self.bg.pick_open = false;
        self.bg.batch_open = false;
        self.bg.eyedropper_armed = false;
        self.sync_bg_ui_from_doc(cx);
        self.try_show_update_dialog(cx);
        cx.notify();
    }

    pub(super) fn save_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.project_path.clone() {
            self.save_project_to(path, cx);
        } else {
            self.save_project_as(window, cx);
        }
    }

    pub(super) fn save_project_as(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.doc.pages.is_empty() {
            if matches!(self.dialog, Some(DialogKind::UnsavedUpdate)) {
                self.park_update_offer();
            }
            self.show_error(
                "提示",
                crate::error::Error::msg("当前没有可保存的页面."),
                cx,
            );
            return;
        }
        let start_dir = self
            .project_path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        let start_name = self
            .project_path
            .as_ref()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .or_else(|| {
                self.doc
                    .pages
                    .first()
                    .and_then(|page| page.path.file_stem().and_then(|s| s.to_str()))
                    .map(|stem| format!("{stem}.staffcrop"))
            });
        Self::spawn_native_dialog(
            cx,
            move || {
                let mut dlg = rfd::FileDialog::new()
                    .set_title("保存工程")
                    .add_filter("Score Sync 工程", &["staffcrop"]);
                if let Some(dir) = start_dir {
                    dlg = dlg.set_directory(dir);
                }
                if let Some(name) = start_name {
                    dlg = dlg.set_file_name(name);
                }
                crate::macro_log::intercept_paths("save_project", || {
                    dlg.save_file().map(|path| vec![path])
                })
                .and_then(|paths| paths.into_iter().next())
            },
            |this, path, cx| {
                if let Some(path) = path {
                    this.save_project_to(path, cx);
                }
            },
        );
    }

    pub(super) fn save_project_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let update_after_early = matches!(self.dialog, Some(DialogKind::UnsavedUpdate));
        if self.saving || self.opening {
            self.status = "工程读写进行中, 请稍候…".into();
            self.hint = self.status.clone();
            cx.notify();
            return;
        }
        if self.pdf_importing {
            if update_after_early {
                self.park_update_offer();
            }
            self.show_error(
                "提示",
                crate::error::Error::msg(
                    "PDF 仍在载入, 请等全部页到齐后再保存; 若要放弃这份 PDF, 请先新建工程.",
                ),
                cx,
            );
            return;
        }
        if self.doc.pages.is_empty() {
            if update_after_early {
                self.park_update_offer();
            }
            self.show_error(
                "提示",
                crate::error::Error::msg("当前没有可保存的页面."),
                cx,
            );
            return;
        }
        self.flush_mask_to_doc(cx);
        self.doc.video_state = self.score_video.read(cx).timeline_snapshot();
        // 把尚未灌入内存的 sidecar 写进 regions, 避免工程包只带上窗口内几页的分块
        let hydrated = self.doc.hydrate_detect_sidecars();
        if hydrated > 0 {
            self.doc.ensure_all_page_groups();
        }
        self.saving = true;
        self.save_spin_phase = 0.0;
        self.status = "正在保存工程…".into();
        self.hint = self.status.clone();
        cx.notify();
        self.start_busy_spinner(cx);

        // 快照后放到后台流式打 zip; clone_for_save 不拷页图像素, 避免整首页一次进内存
        let doc = self.doc.clone_for_save();
        let (tx, rx) = async_channel::bounded::<Result<PathBuf, String>>(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(project::save_project(&doc, &path));
        });

        let quit_after = matches!(self.dialog, Some(DialogKind::UnsavedExit));
        let new_after = matches!(self.dialog, Some(DialogKind::UnsavedNew));
        let update_after = matches!(self.dialog, Some(DialogKind::UnsavedUpdate));
        cx.spawn(async move |this, cx| {
            let result = rx.recv().await;
            this.update(cx, |view, cx| {
                view.saving = false;
                match result {
                    Ok(Ok(saved)) => {
                        view.project_path = Some(saved.clone());
                        view.dirty = false;
                        // 保存成功后对齐视频快照基准, 避免关窗误判仍脏
                        view.doc.video_state = view.score_video.read(cx).timeline_snapshot();
                        config::remember_last_project(&saved);
                        view.status = format!("工程已保存: {}", saved.display()).into();
                        view.hint = view.status.clone();
                        if quit_after {
                            view.dialog = None;
                            view.allow_close = true;
                            cx.quit();
                        } else if update_after {
                            view.begin_update_download(cx);
                        } else if new_after {
                            view.do_new_project(cx);
                        }
                    }
                    Ok(Err(e)) => {
                        if update_after {
                            view.park_update_offer();
                        }
                        view.show_error("保存工程失败", crate::error::Error::project(e), cx);
                    }
                    Err(_) => {
                        if update_after {
                            view.park_update_offer();
                        }
                        view.show_error(
                            "保存工程失败",
                            crate::error::Error::msg("后台保存通道已关闭."),
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn export_groups_ui(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.side_tool == SideTool::Mask {
            self.flush_mask_to_doc(cx);
        }
        if self.doc.groups.is_empty() {
            self.show_error("提示", crate::error::Error::export("没有可导出的内容."), cx);
            return;
        }
        Self::spawn_native_dialog(
            cx,
            || {
                crate::macro_log::intercept_paths("export_dir", || {
                    rfd::FileDialog::new()
                        .set_title("选择导出目录")
                        .pick_folder()
                        .map(|path| vec![path])
                })
                .and_then(|paths| paths.into_iter().next())
            },
            |this, out, cx| {
                let Some(out) = out else {
                    return;
                };
                this.start_export_groups(out, cx);
            },
        );
    }

    pub(super) fn start_export_groups(&mut self, out: PathBuf, cx: &mut Context<Self>) {
        let group_ids: Vec<String> = self.doc.groups.iter().map(|g| g.id.clone()).collect();
        let n = group_ids.len();
        let peak = self
            .doc
            .pages
            .iter()
            .map(|p| p.estimated_full_bytes())
            .max()
            .unwrap_or(64 * 1024 * 1024)
            .saturating_mul(2);
        let conc = crate::page_cache::concurrency_for_peak(peak);
        self.status = format!("正在导出 {n} 个组合…").into();
        self.hint = self.status.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let mut saved = 0usize;
            let mut err: Option<crate::error::Error> = None;
            let mut abs = 0usize;
            for (chunk_i, chunk) in group_ids.chunks(conc.max(1)).enumerate() {
                if chunk_i > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(1))
                        .await;
                }
                let base = abs;
                abs += chunk.len();
                let batch = this
                    .update(cx, |view, _| {
                        match crate::export::export_groups_chunk(
                            &mut view.doc,
                            &out,
                            chunk,
                            base,
                        ) {
                            Ok(n) => {
                                saved += n;
                                view.doc.retain_memory_window();
                                view.status =
                                    format!("导出进度 {saved}/{}…", group_ids.len()).into();
                                view.hint = view.status.clone();
                                None
                            }
                            Err(e) => Some(e),
                        }
                    })
                    .unwrap_or(Some(crate::error::Error::export("导出任务中断")));
                if let Some(e) = batch {
                    err = Some(e);
                    break;
                }
            }
            this.update(cx, |view, cx| {
                view.doc.retain_memory_window();
                match err {
                    Some(e) => {
                        view.show_error("导出失败", e, cx);
                    }
                    None => {
                        view.dialog = Some(DialogKind::Info {
                            title: "完成".into(),
                            body: format!(
                                "已导出 {saved} 个组合到:\n{}\n(已按输出组合列表顺序拼接并套用各组蒙版)",
                                out.display()
                            ),
                        });
                        view.status = format!("已导出 {saved} 个组合.").into();
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn park_update_offer(&mut self) {
        if let Some(info) = self.update_offer.clone() {
            self.pending_update = Some(info);
        }
    }
}

enum UpdateEvent {
    Progress(u64, Option<u64>),
    Applying,
    Restart,
    Manual,
    Failed(crate::update_apply::UpdateFailure),
    Cancelled,
}

fn update_dialog(info: &crate::update::UpdateInfo) -> DialogKind {
    DialogKind::UpdateAvailable {
        current: info.current.clone(),
        latest: info.latest.clone(),
        url: info.url.clone(),
        changes: info.changes.clone(),
        can_apply: info.asset.is_some() && crate::update_apply::supports_auto_update(),
    }
}

fn explain_update(err: &crate::update_apply::UpdateFailure) -> String {
    use crate::update_apply::UpdateFailure::*;
    match err {
        Cancelled => String::new(),
        NoChecksum => ui_kit::t("update.no_checksum").to_string(),
        BadChecksum => ui_kit::t("update.bad_checksum").to_string(),
        SumsMissing => ui_kit::t("update.sums_missing").to_string(),
        Network(detail) => format!("{} ({detail})", ui_kit::t("update.network")),
        Io(detail) => format!("{} ({detail})", ui_kit::t("update.io")),
        Apply(detail) => format!("{} ({detail})", ui_kit::t("update.apply_failed")),
    }
}
