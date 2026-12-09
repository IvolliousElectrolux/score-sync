//! 调试用宏: 把输入轨迹和用到的文件记成 `.ssmacro`, 再按同一条路径重放.
//!
//! 鼠标, 键盘, 滚轮从 gpui 的输入入口进来. 文本从输入法入口进来.
//! 系统文件对话框不经过 gpui, 由 [`intercept_paths`] 记下返回值, 重放时直接交回.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use gpui::{
    point, px, ExternalPaths, FileDropEvent, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers,
    ModifiersChangedEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    PlatformInput, Point, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MacroManifest {
    pub version: u32,
    pub started_unix_ms: u64,
    pub window_w: f32,
    pub window_h: f32,
    pub project: Option<String>,
    pub embed_files: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MacroFileNote {
    pub role: String,
    pub path: String,
    pub sha256: String,
    pub size: u64,
    pub embedded: Option<String>,
}

#[derive(Clone, Debug)]
struct MacroEvent {
    t: f64,
    seq: u64,
    kind: String,
    body: serde_json::Value,
}

#[derive(Clone, Debug)]
pub struct LoadedMacro {
    pub manifest: MacroManifest,
    pub events: Vec<serde_json::Value>,
    /// 校验过的文件清单. 测试会读它; 正式重放只用事件.
    #[cfg_attr(not(test), allow(dead_code))]
    pub files: Vec<MacroFileNote>,
}

struct RecState {
    started: Instant,
    events: Vec<MacroEvent>,
    files: Vec<MacroFileNote>,
    embed: bool,
    seq: u64,
    project: Option<String>,
    window_w: f32,
    window_h: f32,
}

struct ReplayState {
    events: Vec<serde_json::Value>,
    cursor: usize,
    dialogs: Vec<serde_json::Value>,
    dialog_at: usize,
    speed_max: bool,
    assert_checkpoints: bool,
    exit_when_done: bool,
    save_dir: PathBuf,
    failed: Option<String>,
}

fn rec() -> &'static Mutex<Option<RecState>> {
    static REC: OnceLock<Mutex<Option<RecState>>> = OnceLock::new();
    REC.get_or_init(|| Mutex::new(None))
}

fn replay() -> &'static Mutex<Option<ReplayState>> {
    static REPLAY: OnceLock<Mutex<Option<ReplayState>>> = OnceLock::new();
    REPLAY.get_or_init(|| Mutex::new(None))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|err| err.into_inner())
}

pub fn is_recording() -> bool {
    lock(&rec()).is_some()
}

pub fn is_replaying() -> bool {
    lock(&replay()).is_some()
}

pub fn recording_event_count() -> usize {
    lock(&rec()).as_ref().map(|s| s.events.len()).unwrap_or(0)
}

pub fn embed_files_enabled() -> bool {
    lock(&rec())
        .as_ref()
        .map(|s| s.embed)
        .unwrap_or_else(|| *lock(embed_pref()))
}

fn embed_pref() -> &'static Mutex<bool> {
    static PREF: OnceLock<Mutex<bool>> = OnceLock::new();
    PREF.get_or_init(|| Mutex::new(false))
}

pub fn set_embed_files(on: bool) {
    if let Some(state) = lock(&rec()).as_mut() {
        state.embed = on;
    }
    *lock(embed_pref()) = on;
}

pub fn set_record_window(w: f32, h: f32) {
    if let Some(state) = lock(&rec()).as_mut() {
        state.window_w = w;
        state.window_h = h;
    }
}

pub fn start_recording(project: Option<&Path>) -> Result<(), String> {
    if is_replaying() {
        return Err("正在重放, 不能同时录制".into());
    }
    let mut guard = lock(&rec());
    if guard.is_some() {
        return Err("已经在录制".into());
    }
    *guard = Some(RecState {
        started: Instant::now(),
        events: Vec::new(),
        files: Vec::new(),
        embed: *lock(embed_pref()),
        seq: 0,
        project: project.map(|p| p.display().to_string()),
        window_w: 0.0,
        window_h: 0.0,
    });
    if let Some(path) = project {
        drop(guard);
        note_opened_file("project", path);
    }
    Ok(())
}

pub fn stop_recording(dest: &Path) -> Result<(), String> {
    let state = lock(&rec()).take().ok_or("没有正在进行的录制")?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let manifest = MacroManifest {
        version: 1,
        started_unix_ms: unix_ms(),
        window_w: state.window_w,
        window_h: state.window_h,
        project: state.project,
        embed_files: state.embed,
    };
    let mut files = state.files;
    for note in &mut files {
        if note.sha256.is_empty() {
            if let Ok((hash, size)) = hash_file(Path::new(&note.path)) {
                note.sha256 = hash;
                note.size = size;
            }
        }
    }
    let file = File::create(dest).map_err(|e| format!("创建宏文件失败: {e}"))?;
    let mut zip = ZipWriter::new(file);
    let json_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    write_zip_json(
        &mut zip,
        "manifest.json",
        &serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?,
        json_opts,
    )?;
    let mut lines = String::new();
    for event in &state.events {
        let mut value = event.body.clone();
        if let Some(map) = value.as_object_mut() {
            map.insert("t".into(), serde_json::json!(event.t));
            map.insert("seq".into(), serde_json::json!(event.seq));
            map.insert("kind".into(), serde_json::json!(event.kind));
        }
        lines.push_str(&serde_json::to_string(&value).map_err(|e| e.to_string())?);
        lines.push('\n');
    }
    write_zip_json(&mut zip, "events.jsonl", lines.as_bytes(), json_opts)?;
    if state.embed {
        for note in &mut files {
            if note.size > 64 * 1024 * 1024 {
                continue;
            }
            let path = Path::new(&note.path);
            if !path.is_file() {
                continue;
            }
            let name = format!(
                "assets/{}",
                note.sha256.chars().take(16).collect::<String>()
            );
            if zip.start_file(&name, stored).is_err() {
                continue;
            }
            let bytes = std::fs::read(path).unwrap_or_default();
            if zip.write_all(&bytes).is_ok() {
                note.embedded = Some(name);
            }
        }
    }
    write_zip_json(
        &mut zip,
        "files.json",
        &serde_json::to_vec_pretty(&files).map_err(|e| e.to_string())?,
        json_opts,
    )?;
    zip.finish().map_err(|e| format!("关闭宏文件失败: {e}"))?;
    Ok(())
}

pub fn note_opened_file(role: &str, path: &Path) {
    let mut guard = lock(&rec());
    let Some(state) = guard.as_mut() else {
        return;
    };
    let text = path.display().to_string();
    if state.files.iter().any(|f| f.path == text && f.role == role) {
        return;
    }
    state.files.push(MacroFileNote {
        role: role.to_string(),
        path: text,
        sha256: String::new(),
        size: std::fs::metadata(path).map(|m| m.len()).unwrap_or(0),
        embedded: None,
    });
}

pub fn checkpoint(summary: &str) {
    push_event("checkpoint", serde_json::json!({ "summary": summary }));
}

pub fn observe_platform(event: &PlatformInput) {
    if !is_recording() {
        return;
    }
    match event {
        PlatformInput::MouseMove(ev) => push_event(
            "mouse_move",
            serde_json::json!({
                "x": f32::from(ev.position.x),
                "y": f32::from(ev.position.y),
                "button": ev.pressed_button.map(button_name),
                "mods": mods_json(ev.modifiers),
            }),
        ),
        PlatformInput::MouseDown(ev) => push_event(
            "mouse_down",
            serde_json::json!({
                "x": f32::from(ev.position.x),
                "y": f32::from(ev.position.y),
                "button": button_name(ev.button),
                "clicks": ev.click_count,
                "mods": mods_json(ev.modifiers),
            }),
        ),
        PlatformInput::MouseUp(ev) => push_event(
            "mouse_up",
            serde_json::json!({
                "x": f32::from(ev.position.x),
                "y": f32::from(ev.position.y),
                "button": button_name(ev.button),
                "clicks": ev.click_count,
                "mods": mods_json(ev.modifiers),
            }),
        ),
        PlatformInput::KeyDown(ev) => push_event(
            "key_down",
            serde_json::json!({
                "key": ev.keystroke.key,
                "key_char": ev.keystroke.key_char,
                "held": ev.is_held,
                "mods": mods_json(ev.keystroke.modifiers),
            }),
        ),
        PlatformInput::KeyUp(ev) => push_event(
            "key_up",
            serde_json::json!({
                "key": ev.keystroke.key,
                "key_char": ev.keystroke.key_char,
                "mods": mods_json(ev.keystroke.modifiers),
            }),
        ),
        PlatformInput::ModifiersChanged(ev) => push_event(
            "modifiers",
            serde_json::json!({ "mods": mods_json(ev.modifiers) }),
        ),
        PlatformInput::Scroll(ev) => {
            let (kind, x, y) = match ev.delta {
                ScrollDelta::Pixels(p) => ("px", f32::from(p.x), f32::from(p.y)),
                ScrollDelta::Lines(p) => ("line", p.x, p.y),
            };
            push_event(
                "scroll",
                serde_json::json!({
                    "x": f32::from(ev.position.x),
                    "y": f32::from(ev.position.y),
                    "delta": kind,
                    "dx": x,
                    "dy": y,
                    "mods": mods_json(ev.modifiers),
                }),
            );
        }
        PlatformInput::FileDrop(FileDropEvent::Entered { position, paths }) => push_event(
            "file_drop",
            serde_json::json!({
                "phase": "entered",
                "x": f32::from(position.x),
                "y": f32::from(position.y),
                "paths": paths.paths().iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            }),
        ),
        PlatformInput::FileDrop(FileDropEvent::Submit { position }) => push_event(
            "file_drop",
            serde_json::json!({
                "phase": "submit",
                "x": f32::from(position.x),
                "y": f32::from(position.y),
            }),
        ),
        _ => {}
    }
}

pub fn observe_text(text: &str) {
    if text.is_empty() || !is_recording() {
        return;
    }
    push_event("text", serde_json::json!({ "text": text }));
}

/// 录制时记下对话框结果. 重放时不打开系统对话框, 按记录交回路径.
/// 保存类对话框重放到临时目录, 避免覆盖当时的文件.
pub fn intercept_paths(
    id: &str,
    live: impl FnOnce() -> Option<Vec<PathBuf>>,
) -> Option<Vec<PathBuf>> {
    if let Some(paths) = take_replay_dialog(id) {
        return paths;
    }
    let picked = live();
    if is_recording() {
        let list = picked.clone().unwrap_or_default();
        push_event(
            "dialog",
            serde_json::json!({
                "id": id,
                "cancel": picked.is_none(),
                "paths": list.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            }),
        );
        for path in &list {
            note_opened_file(id, path);
        }
    }
    picked
}

pub fn load_macro(path: &Path) -> Result<LoadedMacro, String> {
    let file = File::open(path).map_err(|e| format!("打开宏失败: {e}"))?;
    let mut zip = ZipArchive::new(file).map_err(|e| format!("宏不是压缩包: {e}"))?;
    let manifest: MacroManifest = serde_json::from_slice(&read_zip(&mut zip, "manifest.json")?)
        .map_err(|e| format!("manifest: {e}"))?;
    let events_text = String::from_utf8(read_zip(&mut zip, "events.jsonl")?)
        .map_err(|e| format!("events: {e}"))?;
    let mut events = Vec::new();
    for (i, line) in events_text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("第 {} 行: {e}", i + 1))?;
        events.push(value);
    }
    let files: Vec<MacroFileNote> = serde_json::from_slice(&read_zip(&mut zip, "files.json")?)
        .map_err(|e| format!("files: {e}"))?;
    for note in &files {
        if note.sha256.is_empty() {
            continue;
        }
        let path = Path::new(&note.path);
        if path.is_file() {
            let (hash, size) = hash_file(path).map_err(|e| format!("{}: {e}", note.path))?;
            if hash != note.sha256 || size != note.size {
                return Err(format!(
                    "文件已变化: {} (记录 {}, 现在 {hash})",
                    note.path, note.sha256
                ));
            }
        }
    }
    Ok(LoadedMacro {
        manifest,
        events,
        files,
    })
}

pub struct ReplayOptions {
    pub speed_max: bool,
    pub assert_checkpoints: bool,
    pub exit_when_done: bool,
}

fn pending_cli() -> &'static Mutex<Option<(PathBuf, ReplayOptions)>> {
    static PENDING: OnceLock<Mutex<Option<(PathBuf, ReplayOptions)>>> = OnceLock::new();
    PENDING.get_or_init(|| Mutex::new(None))
}

pub fn queue_cli_replay(path: PathBuf, opts: ReplayOptions) {
    *lock(pending_cli()) = Some((path, opts));
}

pub fn take_cli_replay() -> Option<(PathBuf, ReplayOptions)> {
    lock(pending_cli()).take()
}

pub fn begin_replay(loaded: LoadedMacro, opts: ReplayOptions) -> Result<(), String> {
    if is_recording() {
        return Err("正在录制, 先停止再重放".into());
    }
    let dialogs = loaded
        .events
        .iter()
        .filter(|ev| ev.get("kind").and_then(|k| k.as_str()) == Some("dialog"))
        .cloned()
        .collect();
    let save_dir = std::env::temp_dir().join(format!("score_sync_replay_{}", unix_ms()));
    std::fs::create_dir_all(&save_dir).map_err(|e| e.to_string())?;
    *lock(&replay()) = Some(ReplayState {
        events: loaded.events,
        cursor: 0,
        dialogs,
        dialog_at: 0,
        speed_max: opts.speed_max,
        assert_checkpoints: opts.assert_checkpoints,
        exit_when_done: opts.exit_when_done,
        save_dir,
        failed: None,
    });
    Ok(())
}

pub fn next_replay_event() -> Option<serde_json::Value> {
    let mut guard = lock(&replay());
    let state = guard.as_mut()?;
    while state.cursor < state.events.len() {
        let ev = state.events[state.cursor].clone();
        state.cursor += 1;
        if ev.get("kind").and_then(|k| k.as_str()) == Some("dialog") {
            continue;
        }
        return Some(ev);
    }
    None
}

pub fn replay_delay_ms(event: &serde_json::Value, prev_t: f64) -> (u64, f64) {
    let t = event.get("t").and_then(|v| v.as_f64()).unwrap_or(prev_t);
    let speed_max = lock(&replay())
        .as_ref()
        .map(|s| s.speed_max)
        .unwrap_or(false);
    if speed_max {
        return (0, t);
    }
    let delta = ((t - prev_t).max(0.0) * 1000.0).round() as u64;
    (delta.min(5_000), t)
}

pub fn replay_wants_exit() -> bool {
    lock(&replay())
        .as_ref()
        .map(|s| s.exit_when_done)
        .unwrap_or(false)
}

pub fn replay_failed() -> Option<String> {
    lock(&replay()).as_ref().and_then(|s| s.failed.clone())
}

pub fn finish_replay() {
    *lock(&replay()) = None;
}

pub fn check_checkpoint(summary: &str, recorded: &str) -> Result<(), String> {
    let assert_on = lock(&replay())
        .as_ref()
        .map(|s| s.assert_checkpoints)
        .unwrap_or(false);
    if !assert_on || summary == recorded {
        return Ok(());
    }
    let message = format!("检查点不一致:\n现在: {summary}\n记录: {recorded}");
    if let Some(state) = lock(&replay()).as_mut() {
        state.failed = Some(message.clone());
    }
    Err(message)
}

pub fn event_to_input(event: &serde_json::Value) -> Option<PlatformInput> {
    let kind = event.get("kind")?.as_str()?;
    let mods = mods_from(event.get("mods"));
    let at = point(px(num(event, "x")), px(num(event, "y")));
    Some(match kind {
        "mouse_move" => PlatformInput::MouseMove(MouseMoveEvent {
            position: at,
            pressed_button: event
                .get("button")
                .and_then(|v| v.as_str())
                .and_then(parse_button),
            modifiers: mods,
        }),
        "mouse_down" => PlatformInput::MouseDown(MouseDownEvent {
            button: parse_button(event.get("button")?.as_str()?).unwrap_or(MouseButton::Left),
            position: at,
            modifiers: mods,
            click_count: event.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
            first_mouse: false,
        }),
        "mouse_up" => PlatformInput::MouseUp(MouseUpEvent {
            button: parse_button(event.get("button")?.as_str()?).unwrap_or(MouseButton::Left),
            position: at,
            modifiers: mods,
            click_count: event.get("clicks").and_then(|v| v.as_u64()).unwrap_or(1) as usize,
        }),
        "key_down" => PlatformInput::KeyDown(KeyDownEvent {
            keystroke: keystroke_from(event, mods),
            is_held: event.get("held").and_then(|v| v.as_bool()).unwrap_or(false),
            prefer_character_input: false,
        }),
        "key_up" => PlatformInput::KeyUp(KeyUpEvent {
            keystroke: keystroke_from(event, mods),
        }),
        "modifiers" => PlatformInput::ModifiersChanged(ModifiersChangedEvent {
            modifiers: mods,
            capslock: Default::default(),
        }),
        "scroll" => PlatformInput::Scroll(ScrollEvent {
            position: at,
            delta: scroll_delta(event),
            modifiers: mods,
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        }),
        "file_drop" => file_drop_input(event, at)?,
        _ => return None,
    })
}

fn file_drop_input(event: &serde_json::Value, at: Point<Pixels>) -> Option<PlatformInput> {
    let phase = event.get("phase")?.as_str()?;
    let drop = match phase {
        "entered" => {
            let paths = event
                .get("paths")?
                .as_array()?
                .iter()
                .filter_map(|v| v.as_str().map(PathBuf::from))
                .collect::<Vec<_>>();
            FileDropEvent::Entered {
                position: at,
                paths: ExternalPaths(smallvec::SmallVec::from_vec(paths)),
            }
        }
        "submit" => FileDropEvent::Submit { position: at },
        _ => return None,
    };
    Some(PlatformInput::FileDrop(drop))
}

fn take_replay_dialog(id: &str) -> Option<Option<Vec<PathBuf>>> {
    let mut guard = lock(&replay());
    let state = guard.as_mut()?;
    if state.dialog_at >= state.dialogs.len() {
        return Some(None);
    }
    let dialog = state.dialogs[state.dialog_at].clone();
    state.dialog_at += 1;
    let recorded_id = dialog.get("id").and_then(|v| v.as_str()).unwrap_or("");
    if recorded_id != id {
        state.failed = Some(format!(
            "对话框顺序不一致: 程序要 {id}, 记录是 {recorded_id}"
        ));
    }
    if dialog
        .get("cancel")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return Some(None);
    }
    let save_dir = state.save_dir.clone();
    let paths = dialog
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(PathBuf::from))
                .map(|path| {
                    if id.contains("save") {
                        let name = path
                            .file_name()
                            .map(PathBuf::from)
                            .unwrap_or_else(|| PathBuf::from("replay.staffcrop"));
                        save_dir.join(name)
                    } else {
                        path
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(Some(paths))
}

fn push_event(kind: &str, body: serde_json::Value) {
    let mut guard = lock(&rec());
    let Some(state) = guard.as_mut() else {
        return;
    };
    let t = state.started.elapsed().as_secs_f64();
    let seq = state.seq;
    state.seq += 1;
    state.events.push(MacroEvent {
        t,
        seq,
        kind: kind.to_string(),
        body,
    });
}

fn mods_json(mods: Modifiers) -> serde_json::Value {
    serde_json::json!({
        "control": mods.control,
        "alt": mods.alt,
        "shift": mods.shift,
        "platform": mods.platform,
    })
}

fn mods_from(value: Option<&serde_json::Value>) -> Modifiers {
    let Some(value) = value else {
        return Modifiers::default();
    };
    Modifiers {
        control: flag(value, "control"),
        alt: flag(value, "alt"),
        shift: flag(value, "shift"),
        platform: flag(value, "platform"),
        function: false,
    }
}

fn flag(value: &serde_json::Value, key: &str) -> bool {
    value.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
}

fn num(value: &serde_json::Value, key: &str) -> f32 {
    value.get(key).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32
}

fn keystroke_from(event: &serde_json::Value, mods: Modifiers) -> Keystroke {
    Keystroke {
        modifiers: mods,
        key: event
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        key_char: event
            .get("key_char")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    }
}

fn scroll_delta(event: &serde_json::Value) -> ScrollDelta {
    let dx = num(event, "dx");
    let dy = num(event, "dy");
    if event.get("delta").and_then(|v| v.as_str()) == Some("px") {
        ScrollDelta::Pixels(point(px(dx), px(dy)))
    } else {
        ScrollDelta::Lines(point(dx, dy))
    }
}

fn button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
        MouseButton::Navigate(_) => "nav",
    }
}

fn parse_button(name: &str) -> Option<MouseButton> {
    Some(match name {
        "left" => MouseButton::Left,
        "right" => MouseButton::Right,
        "middle" => MouseButton::Middle,
        _ => return None,
    })
}

fn hash_file(path: &Path) -> Result<(String, u64), String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((format!("{:x}", hasher.finalize()), size))
}

fn write_zip_json(
    zip: &mut ZipWriter<File>,
    name: &str,
    bytes: &[u8],
    opts: SimpleFileOptions,
) -> Result<(), String> {
    zip.start_file(name, opts)
        .map_err(|e| format!("写入 {name} 失败: {e}"))?;
    zip.write_all(bytes)
        .map_err(|e| format!("写入 {name} 失败: {e}"))?;
    Ok(())
}

fn read_zip(zip: &mut ZipArchive<File>, name: &str) -> Result<Vec<u8>, String> {
    let mut entry = zip
        .by_name(name)
        .map_err(|e| format!("宏里没有 {name}: {e}"))?;
    let mut buf = Vec::new();
    entry
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取 {name} 失败: {e}"))?;
    Ok(buf)
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn default_record_path() -> PathBuf {
    crate::config::config_dir().join(format!("macros/{}.ssmacro", unix_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macro_file_roundtrip_keeps_moves_and_dialogs() {
        let dir = std::env::temp_dir().join(format!("ssmacro_{}", unix_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let sample = dir.join("note.txt");
        std::fs::write(&sample, b"hello macro").unwrap();
        start_recording(None).unwrap();
        note_opened_file("audio", &sample);
        push_event(
            "mouse_move",
            serde_json::json!({"x": 12.0, "y": 34.0, "button": "left"}),
        );
        push_event(
            "dialog",
            serde_json::json!({"id": "open_project", "cancel": false, "paths": [sample.display().to_string()]}),
        );
        checkpoint("pages=1");
        let dest = dir.join("take.ssmacro");
        stop_recording(&dest).unwrap();
        let loaded = load_macro(&dest).unwrap();
        assert_eq!(loaded.events.len(), 3);
        assert_eq!(loaded.files.len(), 1);
        assert!(!loaded.files[0].sha256.is_empty());
        begin_replay(
            loaded,
            ReplayOptions {
                speed_max: true,
                assert_checkpoints: true,
                exit_when_done: false,
            },
        )
        .unwrap();
        let paths = intercept_paths("open_project", || None).unwrap();
        assert_eq!(paths, vec![sample.clone()]);
        let first = next_replay_event().unwrap();
        assert_eq!(
            first.get("kind").and_then(|v| v.as_str()),
            Some("mouse_move")
        );
        let input = event_to_input(&first).unwrap();
        assert!(matches!(input, PlatformInput::MouseMove(_)));
        let mark = next_replay_event().unwrap();
        assert_eq!(
            mark.get("kind").and_then(|v| v.as_str()),
            Some("checkpoint")
        );
        check_checkpoint("pages=1", "pages=1").unwrap();
        assert!(check_checkpoint("pages=2", "pages=1").is_err());
        finish_replay();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
