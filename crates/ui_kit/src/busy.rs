//! 后台任务计数. 宏回放在加速模式下等它归零再发下一条输入.

use std::sync::atomic::{AtomicUsize, Ordering};

static BUSY: AtomicUsize = AtomicUsize::new(0);

pub struct BusyGuard;

impl BusyGuard {
    pub fn enter() -> Self {
        BUSY.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn busy_count() -> usize {
    BUSY.load(Ordering::SeqCst)
}
