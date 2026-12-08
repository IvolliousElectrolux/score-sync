//! 跨平台主修饰键: Windows/Linux = Ctrl, macOS = Command.

use gpui::{Action, KeyBinding, Modifiers, ScrollDelta, ScrollWheelEvent};

/// 多选、滚轮缩放等: Mac 上 ⌘ (也认 Control), 其它平台 Ctrl.
#[inline]
pub fn is_primary_mod(m: &Modifiers) -> bool {
    // Mac 上主修饰键是 ⌘, 同时仍认 Control. 其它平台是 Ctrl.
    #[cfg(target_os = "macos")]
    {
        m.platform || m.control
    }
    #[cfg(not(target_os = "macos"))]
    {
        m.control
    }
}

/// 界面文案里的修饰键: `"⌘"` 或 `"Ctrl+"`.
pub fn primary_mod() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl+"
    }
}

/// `"⌘⇧"` 或 `"Ctrl+Shift+"`.
pub fn primary_shift() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘⇧"
    } else {
        "Ctrl+Shift+"
    }
}

/// Option 或 Alt. macOS 的 ⌥ 对应 Windows 的 Alt, 不是 Win 键.
pub fn alt_mod() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌥"
    } else {
        "Alt"
    }
}

/// `"⌘⌥"` 或 `"Ctrl+Alt+"`. Control (macOS) 和 Win 键都不是这一组.
pub fn primary_alt() -> &'static str {
    if cfg!(target_os = "macos") {
        "⌘⌥"
    } else {
        "Ctrl+Alt+"
    }
}

pub fn with_mod(name: &str, key: &str) -> String {
    format!("{name} ({}{key})", primary_mod())
}

/// Ctrl+Shift+滚轮换页. 向上 (正) 为 `-1`, 向下为 `+1`.
/// 按住 Shift 时 Windows 把滚动量放在 x, 取绝对值更大的那一轴.
/// 一格只翻一页, 不按「每次滚动行数」连翻.
pub fn wheel_page_delta(ev: &ScrollWheelEvent) -> Option<i32> {
    let (x, y, min) = match ev.delta {
        ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y), 16.0),
        ScrollDelta::Lines(l) => (l.x, l.y, 0.5),
    };
    let v = if x.abs() > y.abs() { x } else { y };
    if v.abs() < min {
        None
    } else if v > 0.0 {
        Some(-1)
    } else {
        Some(1)
    }
}

/// gpui-pre 0.3 的 `KeyBinding::new` 只要 `'static` 键串. 用户改快捷键时会反复进来, 相同字符串复用同一份.
pub fn intern_key(key: &str) -> &'static str {
    use std::sync::Mutex;
    static KEYS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut keys = KEYS.lock().unwrap_or_else(|err| err.into_inner());
    if let Some(found) = keys.iter().copied().find(|item| *item == key) {
        return found;
    }
    let leaked: &'static str = Box::leak(key.to_string().into_boxed_str());
    keys.push(leaked);
    leaked
}

/// `rest` 如 `"s"` / `"shift-s"` / `"shift-z"`.
/// 主修饰键在 Mac 是 ⌘ (`cmd-`), 在 Win/Linux 是 Ctrl.
/// gpui 0.3 的 `KeyBinding::new` 不解析 `secondary-`, 传进去会在启动时 panic.
/// 另绑一份 `ctrl-`, 让 Mac 上 Control 也能用.
pub fn bind_primary<A: Action + Clone>(
    rest: &str,
    action: A,
    context: Option<&str>,
) -> [KeyBinding; 2] {
    let primary = if cfg!(target_os = "macos") {
        format!("cmd-{rest}")
    } else {
        format!("ctrl-{rest}")
    };
    [
        KeyBinding::new(intern_key(&primary), action.clone(), context),
        KeyBinding::new(intern_key(&format!("ctrl-{rest}")), action, context),
    ]
}
