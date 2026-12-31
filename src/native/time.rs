//! `std.time` — wall-clock and monotonic time (M8).
//!
//! `now()` is whole seconds since the Unix epoch (UTC); `now_ms()` is the same wall clock in epoch
//! milliseconds.`monotonic()` is seconds elapsed since the
//! first time it (or any time fn) was touched in this process — a steady stopwatch for measuring
//! durations, immune to wall-clock adjustments. `sleep_ms(n)` parks the thread.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};
use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Process-start reference for `monotonic()`. Set on first use.
static START: OnceLock<Instant> = OnceLock::new();

fn now(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "now", 0)?;
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok(NativeRet::Int(secs))
}

/// Milliseconds since the Unix epoch (UTC). A WALL clock: it can step backwards (NTP, a leap second)
/// and is never clamped. Deliberately separate from `monotonic()`, which is a different clock.
fn now_ms(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "now_ms", 0)?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Ok(NativeRet::Int(ms))
}

fn monotonic(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "monotonic", 0)?;
    let start = START.get_or_init(Instant::now);
    Ok(NativeRet::Float(start.elapsed().as_secs_f64()))
}

fn sleep_ms(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "sleep_ms", 1)?;
    let ms = h.arg_int(0)?;
    if ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(ms as u64));
    }
    Ok(NativeRet::Nil)
}

/// `_fire_at(ch, ms)`: `ch` is ready from now + `ms` on.
fn fire_at(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    let ms = h.arg_int(1)?.max(0) as u64;
    h.fire_channel_at(0, deadline_in(ms))?;
    Ok(NativeRet::Nil)
}

/// The instant `ms` milliseconds from now. One that `Instant` cannot hold (centuries away) is a year
/// away: no program can see the difference.
pub fn deadline_in(ms: u64) -> std::time::Instant {
    let now = std::time::Instant::now();
    now.checked_add(std::time::Duration::from_millis(ms))
        .unwrap_or_else(|| now + std::time::Duration::from_secs(86_400 * 365))
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("now", now, Kind::Inline),
    ("now_ms", now_ms, Kind::Inline),
    ("monotonic", monotonic, Kind::Inline),
    ("sleep_ms", sleep_ms, Kind::TimedWait),
    ("_fire_at", fire_at, Kind::Inline),
];
