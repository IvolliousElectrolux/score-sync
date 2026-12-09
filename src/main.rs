//! 曲谱同步 / Score Sync (GPUI).
//!
//! 打开图片或 PDF, 自动识别谱表行, 跨页组合、蒙版与加底色, 导出竖向拼接切片.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod detect_cache;
mod error;
mod export;
mod file_assoc;
mod gui;
mod macro_log;
mod mem;
mod model;
mod page_cache;
mod pdf;
mod project;
mod staff_detect;
mod trace;
mod update;
mod update_apply;
mod vector_page;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "score_sync",
    about = "曲谱同步一条龙: 分块 / 蒙版 / 加底色 / 工程保存"
)]
struct Args {
    /// 初始打开的图片、PDF 或工程文件 (可多个; 工程文件会单独打开)
    paths: Vec<PathBuf>,
    /// 重放一份 .ssmacro. 保存对话框会写到临时目录, 不覆盖当时的文件
    #[arg(long)]
    replay: Option<PathBuf>,
    /// 1 按录制时间走, max 不等待轨迹里的间隔
    #[arg(long, default_value = "1")]
    replay_speed: String,
    /// 检查点对不上就记失败
    #[arg(long)]
    replay_assert: bool,
    /// 重放结束后退出
    #[arg(long)]
    replay_exit: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    // 损坏/类型不对的文件交给 GUI 弹窗, 不要在进窗前直接退出
    // (否则设成 .staffcrop 默认打开程序后, 双击坏文件只会闪一下).
    if let Some(path) = args.replay.clone() {
        crate::macro_log::queue_cli_replay(
            path,
            crate::macro_log::ReplayOptions {
                speed_max: args.replay_speed.eq_ignore_ascii_case("max"),
                assert_checkpoints: args.replay_assert,
                exit_when_done: args.replay_exit,
            },
        );
    }
    page_cache::init_session();
    trace::init();
    crate::trace::log("main: 即将进入 GUI");
    file_assoc::ensure_staffcrop_association();
    let _guard = scopeguard_cleanup();
    gui::run_gui(args.paths);
    crate::trace::log("main: GUI 已退出");
    ExitCode::SUCCESS
}

fn scopeguard_cleanup() -> impl Drop {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            page_cache::cleanup_session();
        }
    }
    Guard
}
