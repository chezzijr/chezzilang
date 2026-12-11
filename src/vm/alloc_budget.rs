//! The memory budget for an op that fills a fresh block sized from a user int.
//!
//! `xs.repeat(n)`, `"ab".repeat(n)` and `pad_left/pad_right` size a block from a user int and then
//! FILL it. The allocator's own answer is not enough: Linux with `vm.overcommit_memory=1` grants a
//! `mmap` of any address-space-sized block and fails only when a page is first written, so the fill
//! would run until the kernel OOM-kills the process (or the box). [`allows`] answers first, from the
//! memory available to the run: host `MemAvailable` and, when the process is in a cgroup, the
//! cgroup's remaining `memory.max` — whichever is smaller. An op whose block exceeds it reports its
//! own recoverable fault instead of filling.
//!
//! This is not `--max-heap`: that caps a test's live GC heap at a sweep, while this checks one block
//! before a fill. Lazy allocations (`bytes.zeroed`, `bytearray.zeroed`, a vec's growth) do not fill,
//! so they are not guarded here; the OS and `--max-heap` own them, as in Go. Off Linux the budget is
//! unlimited and behavior is unchanged.

use std::cell::Cell;
use std::sync::OnceLock;

thread_local! {
    /// A test's budget for this thread, over the process-wide read.
    static SCOPED: Cell<Option<usize>> = const { Cell::new(None) };
}

/// The memory available to the run, read on first use.
static AVAILABLE: OnceLock<usize> = OnceLock::new();

/// May a block of `bytes` be filled?
pub(super) fn allows(bytes: usize) -> bool {
    bytes <= budget()
}

/// The thread's scoped budget, else the process's snapshot.
fn budget() -> usize {
    match SCOPED.with(|s| s.get()) {
        Some(bytes) => bytes,
        None => *AVAILABLE.get_or_init(read_available),
    }
}

/// Run `f` with `bytes` as this thread's budget, restoring the previous value after.
#[cfg(test)]
pub(crate) fn scoped<T>(bytes: usize, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<usize>);
    impl Drop for Restore {
        fn drop(&mut self) {
            SCOPED.with(|s| s.set(self.0));
        }
    }
    let _restore = Restore(SCOPED.with(|s| s.replace(Some(bytes))));
    f()
}

/// The smaller of host `MemAvailable` and this cgroup's remaining limit.
#[cfg(target_os = "linux")]
fn read_available() -> usize {
    let host = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| mem_available_bytes(&text))
        .unwrap_or(usize::MAX);
    host.min(cgroup_remaining().unwrap_or(usize::MAX))
}

#[cfg(not(target_os = "linux"))]
fn read_available() -> usize {
    usize::MAX
}

/// Bytes left under this process's own cgroup `memory.max`, or `None` when it has no limit.
#[cfg(target_os = "linux")]
fn cgroup_remaining() -> Option<usize> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let dir = format!("/sys/fs/cgroup{path}");
    let max = std::fs::read_to_string(format!("{dir}/memory.max")).ok()?;
    let current = std::fs::read_to_string(format!("{dir}/memory.current")).ok()?;
    cgroup_limit_remaining(&max, &current)
}

/// `memory.max` minus `memory.current`; `None` when the cgroup is unlimited (`max`).
#[cfg(target_os = "linux")]
fn cgroup_limit_remaining(max: &str, current: &str) -> Option<usize> {
    let max = max.trim();
    if max == "max" {
        return None;
    }
    let max: usize = max.parse().ok()?;
    let current: usize = current.trim().parse().ok()?;
    Some(max.saturating_sub(current))
}

/// `MemAvailable:` in `/proc/meminfo`, in bytes.
#[cfg(target_os = "linux")]
fn mem_available_bytes(meminfo: &str) -> Option<usize> {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kb| kb.parse::<usize>().ok())
        .map(|kb| kb.saturating_mul(1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn available_comes_from_the_meminfo_line() {
        let text = "MemTotal: 16384000 kB\nMemAvailable: 13107200 kB\nSwapTotal: 0 kB\n";
        assert_eq!(mem_available_bytes(text), Some(13_107_200 * 1024));
        assert_eq!(mem_available_bytes("MemTotal: 1 kB\n"), None);
        assert_eq!(mem_available_bytes("MemAvailable: nonsense kB\n"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_cgroup_limit_is_the_bytes_left_under_its_max() {
        assert_eq!(cgroup_limit_remaining("max\n", "1024\n"), None);
        assert_eq!(
            cgroup_limit_remaining("1073741824\n", "268435456\n"),
            Some(805_306_368)
        );
        assert_eq!(cgroup_limit_remaining("1024\n", "2048\n"), Some(0));
        assert_eq!(cgroup_limit_remaining("nonsense\n", "1\n"), None);
    }

    #[test]
    fn a_scope_overrides_the_process_budget_and_restores_it() {
        assert!(allows(1));
        assert!(scoped(1024, || {
            assert!(allows(1024));
            assert!(!allows(1025));
            true
        }));
        // Restored: every host has more than 1025 bytes available.
        assert!(allows(1025));
    }
}
