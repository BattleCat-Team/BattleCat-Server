//! The match clock. Live worlds read the system clock; the headless match simulator (`simulate`) runs on its own
//! thread with a virtual clock that it advances one tick at a time, far faster than real time.

use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static VIRTUAL: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub fn now() -> Instant {
    VIRTUAL.with(Cell::get).unwrap_or_else(Instant::now)
}

/// The time since `earlier` on this thread's clock.
pub fn since(earlier: Instant) -> Duration {
    now().saturating_duration_since(earlier)
}

/// Switches this thread to a virtual clock that stands still until `advance`.
pub fn start_virtual() {
    VIRTUAL.with(|clock| clock.set(Some(Instant::now())));
}

pub fn advance(step: Duration) {
    VIRTUAL.with(|clock| clock.set(Some(clock.get().expect("a virtual clock") + step)));
}
