//! When a proto is worth compiling: the run's heat counters and the loop entry they open.
//!
//! A compile costs millions of instructions, so a proto is compiled only once it is hot. Function
//! entries and interpreted loop back-edges add heat. The counters are the run's
//! ([`SharedJit`](super::jit::SharedJit)), not a `Vm`'s, so many short tasks heat one function
//! together.

use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

/// Entries plus back-edges a small proto runs interpreted before it is compiled. Measured: the
/// "Compile threshold" table in `docs/contributing/benchmarks.md`.
const DEFAULT_HOT: u32 = 1000;

/// The size, in ops, up to which a proto is small. A compile costs about as much per op, so the
/// threshold of a larger proto grows with its length: a module body of thousands of lines must not
/// compile for one short loop.
const SMALL_PROTO: usize = 8;

/// One heat counter per proto, beside the threshold it is compared with.
pub(super) struct Heat {
    counts: Vec<(AtomicU32, u32)>,
    /// Test-only: backward jumps the interpreter ran with the JIT on. Proves that a loop went back
    /// to compiled code instead of finishing interpreted.
    #[cfg(test)]
    pub(super) back_edges: std::sync::atomic::AtomicUsize,
    /// Test-only: `Vm::jit_bails` per proto.
    #[cfg(test)]
    pub(super) bails: Vec<AtomicU32>,
    /// Test-only: bodies a compiled caller started. A chain that restarts after a deopt starts them
    /// again.
    #[cfg(test)]
    pub(super) starts: std::sync::atomic::AtomicUsize,
    /// Test-only: times a frame left compiled code for the interpreter, planned or not.
    #[cfg(test)]
    pub(super) exits: std::sync::atomic::AtomicUsize,
}

impl Heat {
    pub(super) fn new(program: &Program, hot: u32) -> Heat {
        let threshold = |proto: &crate::base::op::Proto| {
            let size = (proto.code.len() / SMALL_PROTO).max(1);
            hot.saturating_mul(u32::try_from(size).unwrap_or(u32::MAX))
        };
        Heat {
            counts: program
                .protos
                .iter()
                .map(|p| (AtomicU32::new(0), threshold(p)))
                .collect(),
            #[cfg(test)]
            back_edges: Default::default(),
            #[cfg(test)]
            bails: program.protos.iter().map(|_| AtomicU32::new(0)).collect(),
            #[cfg(test)]
            starts: Default::default(),
            #[cfg(test)]
            exits: Default::default(),
        }
    }

    /// Count one entry or back-edge of `pid`; `true` once the proto is hot.
    pub(super) fn add(&self, pid: ProtoId) -> bool {
        let (count, threshold) = &self.counts[pid];
        count.fetch_add(1, Ordering::Relaxed) >= *threshold
    }
}

/// The run's threshold: `CHEZZI_JIT_HOT=<n>`, a test switch where `0` compiles on the first entry.
/// Unit tests default to `0`, so they test compiled code.
pub(super) fn hot_from_env() -> u32 {
    let default = if cfg!(test) { 0 } else { DEFAULT_HOT };
    match std::env::var("CHEZZI_JIT_HOT") {
        Ok(raw) if !raw.trim().is_empty() => raw.trim().parse().unwrap_or_else(|_| {
            stream::write_err(
                format!(
                    "chezzi: ignoring invalid CHEZZI_JIT_HOT='{raw}' (expected an unsigned 32-bit \
                     integer; 0 = compile on the first entry)\n"
                )
                .as_bytes(),
            );
            default
        }),
        _ => default,
    }
}

impl Vm {
    /// The interpreter took a backward jump to `target` in the top frame. When the proto is
    /// compiled, or hot enough to be, mark where the dispatcher enters compiled code: the loop header,
    /// or the first compiled block after it.
    pub(super) fn jit_heat_loop(&mut self, target: usize) {
        #[cfg(test)]
        if let Some(shared) = &self.jit_shared {
            shared.heat.back_edges.fetch_add(1, Ordering::Relaxed);
        }
        let frame = self.frames.last_mut().unwrap();
        if let Some(jit) = &self.jit {
            frame.jit_resume = jit.loop_resume(frame.proto, target);
        }
    }

    /// An interpreted op (a match arm that does not match, a provided parameter) jumps forward to
    /// `target`. When the jump goes over the frame's resume point, move the point along.
    pub(super) fn jit_follow_jump(&mut self, target: usize) {
        let frame = self.frames.last_mut().unwrap();
        if (frame.ip..target).contains(&frame.jit_resume)
            && let Some(jit) = &self.jit
        {
            frame.jit_resume = jit.resume_at(frame.proto, target);
        }
    }
}
