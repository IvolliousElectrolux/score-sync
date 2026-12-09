//! score_sync: 可选的输入观察, 给宏录制用. 只在 UI 线程读写.

use std::cell::RefCell;

use crate::PlatformInput;

thread_local! {
    static INPUT_OBSERVER: RefCell<Option<Box<dyn Fn(&PlatformInput)>>> = const { RefCell::new(None) };
    static TEXT_OBSERVER: RefCell<Option<Box<dyn Fn(&str)>>> = const { RefCell::new(None) };
    static REPLAYING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 登记一个回调, 在 `Window::dispatch_event` 开头看到每一颗平台输入.
/// 传 `None` 取消. 只在 UI 线程调用.
pub fn set_input_observer(observer: Option<Box<dyn Fn(&PlatformInput)>>) {
    INPUT_OBSERVER.with(|slot| *slot.borrow_mut() = observer);
}

/// 登记一个回调, 在输入法替换文本时看到插入的字符串.
/// 传 `None` 取消. 只在 UI 线程调用.
pub fn set_text_observer(observer: Option<Box<dyn Fn(&str)>>) {
    TEXT_OBSERVER.with(|slot| *slot.borrow_mut() = observer);
}

/// 重放宏时关掉观察, 避免把重放出来的输入再录进去.
pub fn set_replay_suppressed(on: bool) {
    REPLAYING.with(|cell| cell.set(on));
}

pub(crate) fn observe_input(event: &PlatformInput) {
    if REPLAYING.with(|cell| cell.get()) {
        return;
    }
    INPUT_OBSERVER.with(|slot| {
        if let Some(observer) = slot.borrow().as_ref() {
            observer(event);
        }
    });
}

pub(crate) fn observe_text(text: &str) {
    if REPLAYING.with(|cell| cell.get()) {
        return;
    }
    TEXT_OBSERVER.with(|slot| {
        if let Some(observer) = slot.borrow().as_ref() {
            observer(text);
        }
    });
}
