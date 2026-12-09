//! score_sync: 可选的输入观察, 给宏录制用. 只在 UI 线程读写.

use std::cell::RefCell;

use crate::PlatformInput;

thread_local! {
    static INPUT_OBSERVER: RefCell<Option<Box<dyn Fn(&PlatformInput)>>> = const { RefCell::new(None) };
    static TEXT_OBSERVER: RefCell<Option<Box<dyn Fn(&str)>>> = const { RefCell::new(None) };
    static REPLAYING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_input_observer(observer: Option<Box<dyn Fn(&PlatformInput)>>) {
    INPUT_OBSERVER.with(|slot| *slot.borrow_mut() = observer);
}

pub fn set_text_observer(observer: Option<Box<dyn Fn(&str)>>) {
    TEXT_OBSERVER.with(|slot| *slot.borrow_mut() = observer);
}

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
