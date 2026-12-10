//! Shared harness for the "spread cells over N threads, collect the misses" loop: each test file
//! used to copy the loop, each worker taking the next cell index via an atomic counter and
//! collecting the per-cell miss strings. Include it with
//! `#[path = "support/spread.rs"] mod spread;` and use `spread::spread_cells`.
#![allow(dead_code)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Run `f(i)` once for each index `i` in `0..n`, spread over `threads` threads (each thread takes
/// the next index via an atomic counter), and collect the miss strings `f(i)` returns, sorted.
pub fn spread_cells<F>(threads: usize, n: usize, f: F) -> Vec<String>
where
    F: Fn(usize) -> Vec<String> + Sync,
{
    let next = AtomicUsize::new(0);
    let misses: Mutex<Vec<String>> = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    let m = f(i);
                    if !m.is_empty() {
                        misses.lock().unwrap().extend(m);
                    }
                }
            });
        }
    });
    let mut v = misses.into_inner().unwrap();
    v.sort();
    v
}
