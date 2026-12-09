//! 宏的开始, 停止和重放. 重放走 `Window::dispatch_event`, 和真实输入同一条路.

use std::path::PathBuf;
use std::time::Duration;

use gpui::set_replay_suppressed;

use super::ScoreSyncApp;
use super::*;
use crate::macro_log::{self, ReplayOptions};

impl ScoreSyncApp {
    pub(super) fn macro_fingerprint(&self) -> String {
        format!(
            "pages={} groups={} tool={:?} dirty={}",
            self.doc.pages.len(),
            self.doc.groups.len(),
            self.side_tool,
            self.dirty
        )
    }

    pub(super) fn toggle_macro_record(&mut self, cx: &mut Context<Self>) {
        if macro_log::is_replaying() {
            self.status = "正在重放, 不能录制".into();
            cx.notify();
            return;
        }
        if macro_log::is_recording() {
            let path = macro_log::default_record_path();
            match macro_log::stop_recording(&path) {
                Ok(()) => {
                    self.status = format!("宏已写入 {}", path.display()).into();
                }
                Err(err) => self.status = err.into(),
            }
            cx.notify();
            return;
        }
        if self.dirty {
            self.status = "有未保存的修改, 先保存再录制".into();
            cx.notify();
            return;
        }
        macro_log::set_record_window(self.viewport_w, self.viewport_h);
        match macro_log::start_recording(self.project_path.as_deref()) {
            Ok(()) => self.status = "正在录制宏".into(),
            Err(err) => self.status = err.into(),
        }
        cx.notify();
    }

    pub(super) fn macro_checkpoint(&mut self, cx: &mut Context<Self>) {
        let summary = self.macro_fingerprint();
        macro_log::checkpoint(&summary);
        self.status = format!("已记下检查点: {summary}").into();
        cx.notify();
    }

    pub(super) fn pick_macro_replay(&mut self, cx: &mut Context<Self>) {
        Self::spawn_native_dialog(
            cx,
            || {
                rfd::FileDialog::new()
                    .set_title("重放宏")
                    .add_filter("Score Sync 宏", &["ssmacro"])
                    .pick_file()
            },
            |this, path, cx| {
                let Some(path) = path else {
                    return;
                };
                this.start_macro_replay(
                    path,
                    ReplayOptions {
                        speed_max: true,
                        assert_checkpoints: true,
                        exit_when_done: false,
                    },
                    cx,
                );
            },
        );
    }

    pub(super) fn start_macro_replay(
        &mut self,
        path: PathBuf,
        opts: ReplayOptions,
        cx: &mut Context<Self>,
    ) {
        let loaded = match macro_log::load_macro(&path) {
            Ok(loaded) => loaded,
            Err(err) => {
                self.status = err.into();
                cx.notify();
                return;
            }
        };
        let project = loaded.manifest.project.clone();
        if let Err(err) = macro_log::begin_replay(loaded, opts) {
            self.status = err.into();
            cx.notify();
            return;
        }
        if let Some(project) = project {
            let path = PathBuf::from(project);
            if self.project_path.as_ref() != Some(&path) {
                self.open_project_path(path, cx);
            }
        }
        self.status = "正在重放宏".into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut prev_t = 0.0;
            loop {
                if ui_kit::busy_count() > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(16))
                        .await;
                    continue;
                }
                let opening = this
                    .update(cx, |app, _| app.opening)
                    .unwrap_or(false);
                if opening {
                    cx.background_executor()
                        .timer(Duration::from_millis(30))
                        .await;
                    continue;
                }
                let Some(event) = macro_log::next_replay_event() else {
                    break;
                };
                let (wait, t) = macro_log::replay_delay_ms(&event, prev_t);
                prev_t = t;
                if wait > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(wait))
                        .await;
                }
                let kind = event.get("kind").and_then(|v| v.as_str()).unwrap_or("");
                if kind == "checkpoint" {
                    let recorded = event
                        .get("summary")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    this.update(cx, |app, cx| {
                        let now = app.macro_fingerprint();
                        if let Err(err) = macro_log::check_checkpoint(&now, &recorded) {
                            app.status = err.into();
                            cx.notify();
                        }
                    })
                    .ok();
                    continue;
                }
                let Some(input) = macro_log::event_to_input(&event) else {
                    continue;
                };
                set_replay_suppressed(true);
                this.update_in(cx, |_app, window, cx| {
                    window.dispatch_event(input, cx);
                })
                .ok();
                set_replay_suppressed(false);
            }
            let failed = macro_log::replay_failed();
            let exit = macro_log::replay_wants_exit();
            macro_log::finish_replay();
            this.update(cx, |app, cx| {
                app.status = failed.unwrap_or_else(|| "宏重放结束".into()).into();
                cx.notify();
            })
            .ok();
            if exit {
                this.update(cx, |_app, cx| cx.quit()).ok();
            }
        })
        .detach();
    }
}
