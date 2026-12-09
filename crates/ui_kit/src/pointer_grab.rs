//! 拖动期间不看命中测试的鼠标跟踪.
//!
//! gpui 的 `on_mouse_move` / `on_mouse_up` 只在元素自己被命中时触发.
//! 指针移到菜单栏, 滚动条, 别的面板上, 画布就收不到后续事件: 边不再跟着走,
//! 松开也结束不了, 回到画布又会粘住. 这里在捕获阶段监听整个窗口, 拖动中的
//! 移动和松开都交给发起拖动的视图, 并拦住后面的按钮.

use std::cell::Cell;

use gpui::{
    Context, DispatchPhase, MouseButton, MouseMoveEvent, MouseUpEvent, Window,
};

thread_local! {
    static IN_GRAB: Cell<bool> = const { Cell::new(false) };
}

struct GrabGuard;

impl Drop for GrabGuard {
    fn drop(&mut self) {
        IN_GRAB.with(|cell| cell.set(false));
    }
}

fn enter_grab() -> GrabGuard {
    IN_GRAB.with(|cell| cell.set(true));
    GrabGuard
}

/// 捕获阶段正在把这次事件交给拖动发起者. 元素自己的移动回调这时应让开, 避免一笔算两次.
pub fn in_pointer_grab() -> bool {
    IN_GRAB.with(|cell| cell.get())
}

pub trait PointerGrab: Sized + 'static {
    fn grab_active(&self) -> bool;
    fn grab_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>);
    fn grab_up(&mut self, ev: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>);
}

/// 左键或中键仍按着, 拖动可以继续. 没有按键, 或换成右键, 应当结束.
pub fn button_keeps_grab(button: Option<MouseButton>) -> bool {
    matches!(button, Some(MouseButton::Left) | Some(MouseButton::Middle))
}

pub fn install_pointer_grab<T: PointerGrab>(window: &mut Window, entity: gpui::Entity<T>) {
    let move_entity = entity.clone();
    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        let keep = button_keeps_grab(ev.pressed_button);
        let pos = ev.position;
        let modifiers = ev.modifiers;
        move_entity.update(cx, |this, cx| {
            if !this.grab_active() {
                return;
            }
            let _guard = enter_grab();
            if keep {
                this.grab_move(ev, window, cx);
            } else {
                let up = MouseUpEvent {
                    button: MouseButton::Left,
                    position: pos,
                    modifiers,
                    click_count: 1,
                };
                this.grab_up(&up, window, cx);
            }
            cx.stop_propagation();
        });
    });
    let up_entity = entity;
    window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        if ev.button != MouseButton::Left && ev.button != MouseButton::Middle {
            return;
        }
        up_entity.update(cx, |this, cx| {
            if !this.grab_active() {
                return;
            }
            let _guard = enter_grab();
            this.grab_up(ev, window, cx);
            cx.stop_propagation();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::button_keeps_grab;
    use gpui::MouseButton;

    #[test]
    fn release_or_right_button_ends_the_grab() {
        assert!(button_keeps_grab(Some(MouseButton::Left)));
        assert!(button_keeps_grab(Some(MouseButton::Middle)));
        assert!(!button_keeps_grab(None));
        assert!(!button_keeps_grab(Some(MouseButton::Right)));
    }
}
