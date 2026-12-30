//! VM: the C-ABI helper functions compiled code calls (`feature = "jit"`).
//!
//! Each receives the running `Vm` as a raw pointer. The compiled function was entered from
//! `Vm::try_run_jit`, which passes its own `self`. A helper that can fail restores the operand
//! stack to the op's entry before it returns a deopt status; the lowering in `jit.rs` owns the
//! stack effects around it. The lowering declares each symbol in `Cranelift::build`.

use std::mem;
use std::sync::Arc;

use super::cursor::Step;
use super::jit::{
    BAIL_BASE, CALL_YIELD, CallCache, Effects, HALT, ITER_END, JIT_MAX_NEST, MethodTarget,
    MethodWay, OK, POPPED_FALSE, POPPED_NOT_BOOL,
};
use super::*;
use crate::base::method_table::{MethodEntry, MethodId};
use crate::base::op::Origin;

/// `&mut vm.stack[base]`: the frame's slot 0. A cached pointer is valid only until the next push
/// that can grow the buffer; compiled code re-derives it after every such helper call.
pub(super) extern "C" fn host_slot_base(vm: *mut Vm, base: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let base = base as usize;
    debug_assert!(
        base <= vm.stack.len(),
        "compiled slot base past the operand stack"
    );
    unsafe { vm.stack.as_mut_ptr().add(base) as u64 }
}

pub(super) extern "C" fn host_push_bits(vm: *mut Vm, bits: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    vm.stack.push(Value::from_bits(bits));
    OK
}

pub(super) extern "C" fn host_pop_bits(vm: *mut Vm, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    if vm.stack.len() <= floor as usize {
        return 0; // an `Obj` tag, so the caller's int guard rejects it
    }
    vm.stack.pop().map_or(0, |v| v.to_bits())
}

pub(super) extern "C" fn host_as_bool(vm: *mut Vm) -> u64 {
    let vm = unsafe { &*vm };
    match vm.stack.last().and_then(|v| v.as_bool()) {
        Some(_) => OK,
        None => BAIL_BASE,
    }
}

pub(super) extern "C" fn host_pop_bool(vm: *mut Vm) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(v) = vm.stack.pop() else {
        return POPPED_NOT_BOOL;
    };
    match v.as_bool() {
        Some(true) => OK,
        Some(false) => POPPED_FALSE,
        None => {
            // Put the non-bool back: a deopt resumes at the operator with its entry stack.
            vm.stack.push(v);
            POPPED_NOT_BOOL
        }
    }
}

pub(super) extern "C" fn host_pop_any(vm: *mut Vm, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    if vm.stack.len() <= floor as usize {
        return BAIL_BASE;
    }
    vm.stack.pop();
    OK
}

/// `CallPrint`: only arguments with a hook-free render (inline int, bool, nil) reach the interpreter's
/// print routine; anything else bails *before* writing. `flat = false` so a render can never park
/// this compiled Rust frame. A dead stdout returns the halt the interpreter would raise.
pub(super) extern "C" fn host_call_print(
    vm: *mut Vm,
    argc: u64,
    line: u64,
    col: u64,
    file: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let argc = argc as usize;
    if vm.stack.len() < argc {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    if !vm.stack[at..]
        .iter()
        .all(|v| v.as_int_inline().is_some() || v.as_bool().is_some() || v.is_nil())
    {
        return BAIL_BASE;
    }
    let span = crate::lexer::Span {
        line: line as u32,
        col: col as u32,
        file: file as u32,
    };
    let program = Arc::clone(&vm.program);
    let [sep, end] = &program.print_defaults;
    match vm.do_print_sep(argc, false, sep, end, false, span) {
        Ok(()) => OK,
        Err(e) => {
            vm.jit_halt = Some(e);
            HALT
        }
    }
}

/// The loop back-edge checkpoint. Runs the interpreter's own rungs and leaves a fault in
/// `Vm::jit_halt` (or a resume point in `Vm::jit_resume_ip`) for [`Vm::try_run_jit`]. `ip` is the
/// backward jump itself: a nested compiled frame deopts there when its budget is spent.
pub(super) extern "C" fn host_poll(
    vm: *mut Vm,
    line: u64,
    col: u64,
    file: u64,
    target: u64,
    ip: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let span = crate::lexer::Span {
        line: line as u32,
        col: col as u32,
        file: file as u32,
    };
    #[cfg(test)]
    if let Some(shared) = &vm.jit_shared {
        shared.poll_calls.fetch_add(1, Ordering::Relaxed);
    }
    vm.jit_back_edge(span, target as usize, ip as usize)
}

/// Count a call of an access helper, for the tests that prove an access is a plain load or store.
fn count_access(vm: &Vm) {
    #[cfg(test)]
    if let Some(shared) = &vm.jit_shared {
        shared.access_calls.fetch_add(1, Ordering::Relaxed);
    }
    #[cfg(not(test))]
    let _ = vm;
}

pub(super) extern "C" fn host_get_global(vm: *mut Vm, home: u64, slot: u64, out: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    let span = vm.frames.last().map_or(Span::RUNTIME, |f| f.call_span);
    match vm.read_slot(GcRef(home as u32), slot as u32, span) {
        Ok(v) => {
            write_out(out, v);
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// `SetGlobalSlot` / `DefineGlobalSlot`: cannot fail.
pub(super) extern "C" fn host_set_global(vm: *mut Vm, home: u64, slot: u64, word: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    vm.set_global_slot(GcRef(home as u32), slot as u32, Value::from_bits(word));
    OK
}

/// `GetCaptured`. The top frame is this body's own: `Effects::needs_frame` refuses a direct call. A
/// fault deopts, and the interpreter raises it.
pub(super) extern "C" fn host_get_captured(vm: *mut Vm, slot: u64, out: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    match vm.captured_value(slot as u32, Span::RUNTIME) {
        Ok(v) => {
            write_out(out, v);
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// The word of a float result (`f64` bits in, `Value` word out), boxed when it does not fit inline. It
/// never collects: the lowering keeps other words in SSA here. The next safepoint counts the box.
pub(super) extern "C" fn host_make_float(vm: *mut Vm, bits: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    vm.make_float(f64::from_bits(bits)).to_bits()
}

/// The int of a boxed int word. Any other word gives 0, which no box holds.
pub(super) extern "C" fn host_unbox_int(vm: *mut Vm, word: u64) -> u64 {
    let vm = unsafe { &*vm };
    vm.int_val(Value::from_bits(word)).unwrap_or(0) as u64
}

/// The `f64` bits of a boxed float word.
pub(super) extern "C" fn host_unbox_float(vm: *mut Vm, word: u64) -> u64 {
    let vm = unsafe { &*vm };
    vm.float_of(Value::from_bits(word)).to_bits()
}

/// `Eq` / `NotEq` on operands that are not two inline ints or two inline floats: the interpreter's own compare, when no
/// `eq` hook can run. That needs a side with nothing inside to compare (a flat scalar, or an enum
/// value with no payload, such as `None`) and no hook on the pair itself. Any other pair deopts
/// before it starts.
pub(super) extern "C" fn host_eq(vm: *mut Vm, l: u64, r: u64, negate: u64, out: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let (l, r) = (Value::from_bits(l), Value::from_bits(r));
    // Two strings compare by their text and have no hook.
    if let (Some(a), Some(b)) = (l.as_obj(), r.as_obj())
        && let (Obj::Str(a), Obj::Str(b)) = (vm.heap.get(a), vm.heap.get(b))
    {
        write_out(out, Value::bool((a == b) ^ (negate != 0)));
        return OK;
    }
    let is_leaf = |v: Value| {
        vm.is_flat_hash_key(v)
            || v.as_obj()
                .and_then(|h| vm.heap.get(h).as_enum())
                .is_some_and(|(_, payload)| payload.is_empty())
    };
    if !(is_leaf(l) || is_leaf(r)) || vm.eq_hook_applies(l, r) {
        return BAIL_BASE;
    }
    match vm.eq_run(l, r, 0, None, Span::RUNTIME) {
        Ok(Some(eq)) => {
            write_out(out, Value::bool(eq ^ (negate != 0)));
            OK
        }
        Ok(None) | Err(_) => BAIL_BASE,
    }
}

/// Rebuild a name the compiler embedded as `(ptr, len)`. The bytes belong to an op in the
/// `Arc<Program>` the compiled code runs against; see `Lower::name_const`.
fn embedded_str(ptr: u64, len: u64) -> &'static str {
    // SAFETY: the pointer/len pair is a live `String` in `Arc<Program>`, which outlives every
    // compiled call; it was a Rust `String`, so the bytes are UTF-8.
    unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr as *const u8, len as usize))
    }
}

/// `NewStruct`: its arguments are on `vm.stack`. On any failure (an unknown type, a wrong arity, a
/// field width, a `Range` step of 0) the helper puts them back and deopts; the interpreter re-runs
/// the op and raises the fault. The checker owns the static validity of a constructor; a program
/// compiled without the checker still gets that fault from the interpreter, not a JIT refusal.
pub(super) extern "C" fn host_new_struct(
    vm: *mut Vm,
    name_ptr: u64,
    name_len: u64,
    argc: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let argc = argc as usize;
    if vm.stack.len() < argc {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    // `new_struct` may split the arguments off before it fails; keep a GC-rooted copy
    // so the deopt hands the interpreter its entry stack.
    let mark = vm.jit_saved_args.len();
    vm.jit_saved_args.extend_from_slice(&vm.stack[at..]);
    let name = embedded_str(name_ptr, name_len);
    if vm.new_struct(name, argc, Span::RUNTIME).is_ok() {
        vm.jit_saved_args.truncate(mark);
        OK
    } else {
        vm.stack.truncate(at);
        for i in 0..argc {
            vm.stack.push(vm.jit_saved_args[mark + i]);
        }
        vm.jit_saved_args.truncate(mark);
        BAIL_BASE
    }
}

/// `NewEnum`: its `argc` payload words are at `args`, in the caller's frame, and the value goes to `out`, so
/// `vm.stack` is untouched. An allocation never collects. A wrong arity deopts, and the interpreter raises
/// the fault.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn host_new_enum(
    vm: *mut Vm,
    name_ptr: u64,
    name_len: u64,
    variant_id: u64,
    args: u64,
    argc: u64,
    origin: u64,
    line: u64,
    col: u64,
    file: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    // SAFETY: the lowering stored `argc` `Value` words there; a `Value` is one word.
    let args = unsafe { std::slice::from_raw_parts(args as *const Value, argc as usize) };
    match vm.build_enum(
        embedded_str(name_ptr, name_len),
        variant_id as u32,
        Fields::from_slice(args),
        match origin {
            0 => Origin::None,
            1 => Origin::Own,
            _ => Origin::Shared,
        },
        span_of(line, col, file),
    ) {
        Ok(v) => {
            write_out(out, v);
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// `NewTuple`: its `n` items are at `args`, in the caller's frame. Gives the tuple; it cannot fail.
pub(super) extern "C" fn host_new_tuple(vm: *mut Vm, args: u64, n: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    // SAFETY: the lowering stored `n` `Value` words there; a `Value` is one word.
    let items = unsafe { std::slice::from_raw_parts(args as *const Value, n as usize) };
    Value::obj(vm.heap.alloc(Obj::Tuple(items.to_vec()))).to_bits()
}

/// `NewList`: its items are on `vm.stack`. The helper copies them into a list, truncates the
/// operands and pushes the list, exactly as the interpreter's `Op::NewList` arm does. A push that
/// cannot happen (too few operands) deopts before any effect.
pub(super) extern "C" fn host_new_list(vm: *mut Vm, n: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let n = n as usize;
    if vm.stack.len() < n {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - n;
    // The items stay rooted on `vm.stack` across the poll; allocation itself never collects.
    vm.gc_poll();
    vm.jit_gc_check();
    let items = Items::from_slice(&vm.stack[at..]);
    vm.stack.truncate(at);
    let h = vm.heap.alloc(Obj::List(items));
    vm.stack.push(Value::obj(h));
    OK
}

/// `CallMethod` / `CallHook`: the receiver and arguments are on `vm.stack`. A user method is
/// resolved through the ONE method table (`Vm::method_entry`, the arm `do_method_call` falls back
/// to) and run through [`resolve_compiled`] + [`run_compiled`], so only a compiled
/// body that needs no frame of its own is entered; anything else deopts BEFORE it runs. A builtin
/// keeps the narrow `jit_native_method` seam. A body that deopts keeps its frame, and the interpreter
/// raises its fault at the same span. `hook_bit` is `Op::CallHook`'s hook bit, or 0 for a
/// plain `CallMethod`.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn host_method(
    vm: *mut Vm,
    method: u64,
    argc: u64,
    site: u64,
    hook_bit: u64,
    line: u64,
    col: u64,
    file: u64,
    ip: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let argc = argc as usize;
    if vm.stack.len() < argc + 1 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc - 1;
    let recv = vm.stack[at];
    let method = MethodId(method as u32);
    let span = span_of(line, col, file);
    // `Vm::call_hook` runs the ordinary method path only when the receiver is not a declared
    // struct/enum, or is one whose type HAS the hook. Every other shape (a builtin grant, an
    // intrinsic, an iterator that is its own cursor) belongs to the interpreter.
    if hook_bit != 0 {
        let declared = recv
            .as_obj()
            .is_some_and(|h| matches!(vm.heap.get(h), Obj::Struct { .. } | Obj::Enum { .. }));
        if declared && !vm.hook_of_bit(recv, hook_bit as u32) {
            return BAIL_BASE;
        }
    }
    // A site caches one entry per receiver shape. The method table is immutable per program, so a
    // `(shape, method)` pair cannot go stale; a hit skips `method_entry`, the arity check, the
    // entry lookup and the effects read.
    let shape = vm.method_shape(recv);
    let hit = vm
        .jit
        .as_ref()
        .and_then(|j| j.method_sites.get(site as usize))
        .and_then(|ways| {
            ways.iter()
                .flatten()
                .find(|w| w.shape == shape && w.method == method)
                .copied()
        });
    if let Some(way) = hit {
        return match way.target {
            MethodTarget::Proto {
                home,
                pid,
                ptr,
                n_slots,
                effects,
            } => {
                if ptr == 0 {
                    return BAIL_BASE;
                }
                let total = argc + 1;
                let status = run_compiled(
                    vm,
                    pid,
                    span,
                    vm.module_obj(home as usize),
                    at,
                    total,
                    at,
                    ptr as *const u8,
                    n_slots as usize,
                    effects,
                );
                if status == CALL_YIELD {
                    vm.jit_resume_ip = ip as usize;
                }
                if status == OK {
                    match vm.stack.pop() {
                        Some(v) => write_out(out, v),
                        None => return BAIL_BASE,
                    }
                }
                status
            }
            MethodTarget::Native(arm) => {
                count_access(vm);
                let args: Vec<Value> = vm.stack[at + 1..].to_vec();
                // `push` grows a list and `join` allocates; poll with the operands rooted on `vm.stack`.
                vm.gc_poll();
                vm.jit_gc_check();
                match vm.jit_native_method(recv, arm, &args, span) {
                    Some(Ok(v)) => {
                        vm.stack.truncate(at);
                        write_out(out, v);
                        OK
                    }
                    Some(Err(_)) | None => BAIL_BASE,
                }
            }
        };
    }
    match vm.method_entry(recv, method) {
        MethodEntry::Proto { proto, home } => {
            let total = argc + 1;
            let pid = proto as ProtoId;
            // A generator method allocates and yields; it has no body to enter here.
            if vm.program.protos[pid].is_generator {
                return BAIL_BASE;
            }
            let Some((ptr, n_slots, effects)) = resolve_compiled(vm, pid, total) else {
                return BAIL_BASE;
            };
            fill_method_site(
                vm,
                site as usize,
                MethodWay {
                    shape,
                    method,
                    target: MethodTarget::Proto {
                        home,
                        pid,
                        ptr: ptr as usize,
                        n_slots: n_slots as u32,
                        effects,
                    },
                },
            );
            let status = run_compiled(
                vm,
                pid,
                span,
                vm.module_obj(home as usize),
                at,
                total,
                at,
                ptr,
                n_slots,
                effects,
            );
            if status == CALL_YIELD {
                vm.jit_resume_ip = ip as usize;
            }
            if status == OK {
                // A compiled `Return` always pushes exactly one value.
                match vm.stack.pop() {
                    Some(v) => write_out(out, v),
                    None => return BAIL_BASE,
                }
            }
            status
        }
        MethodEntry::Native(arm) => {
            count_access(vm);
            fill_method_site(
                vm,
                site as usize,
                MethodWay {
                    shape,
                    method,
                    target: MethodTarget::Native(arm),
                },
            );
            let args: Vec<Value> = vm.stack[at + 1..].to_vec();
            // `push` grows a list and `join` allocates; poll with the operands rooted on `vm.stack`.
            vm.gc_poll();
            vm.jit_gc_check();
            match vm.jit_native_method(recv, arm, &args, span) {
                Some(Ok(v)) => {
                    vm.stack.truncate(at);
                    write_out(out, v);
                    OK
                }
                Some(Err(_)) | None => BAIL_BASE,
            }
        }
        MethodEntry::Field(_)
        | MethodEntry::FieldOr { .. }
        | MethodEntry::Intrinsic(_)
        | MethodEntry::Miss => BAIL_BASE,
    }
}

/// The lean half of a `CallMethod` whose body the caller lowers inline. It resolves the
/// runtime receiver's method entry exactly as [`host_method`] does (site cache, else the method
/// table; a compiled, non-generator proto with the exact arity), applies the same one-runner budget
/// charge (`CALL_YIELD` parks at the call) and the GC poll ([`inlined_call_checks`]), then writes the
/// matched proto id and the receiver's stack index (`at`) to the 16-byte out slot. It does not run a
/// body, bump `jit_nest` or `call_depth`; the caller's inlined ops produce the result.
#[allow(clippy::too_many_arguments)]
pub(super) extern "C" fn host_method_dispatch(
    vm: *mut Vm,
    method: u64,
    argc: u64,
    site: u64,
    line: u64,
    col: u64,
    file: u64,
    ip: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let argc = argc as usize;
    if vm.stack.len() < argc + 1 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc - 1;
    let recv = vm.stack[at];
    let method = MethodId(method as u32);
    let shape = vm.method_shape(recv);
    let hit = vm
        .jit
        .as_ref()
        .and_then(|j| j.method_sites.get(site as usize))
        .and_then(|ways| {
            ways.iter()
                .flatten()
                .find(|w| w.shape == shape && w.method == method)
                .copied()
        });
    let pid = if let Some(way) = hit {
        match way.target {
            MethodTarget::Proto { pid, ptr, .. } => {
                if ptr == 0 {
                    return BAIL_BASE;
                }
                pid
            }
            MethodTarget::Native(_) => return BAIL_BASE,
        }
    } else {
        match vm.method_entry(recv, method) {
            MethodEntry::Proto { proto, home } => {
                let pid = proto as ProtoId;
                // A generator method allocates rather than running; it has no body to enter.
                if vm.program.protos[pid].is_generator {
                    return BAIL_BASE;
                }
                let total = argc + 1;
                let Some((ptr, n_slots, effects)) = resolve_compiled(vm, pid, total) else {
                    return BAIL_BASE;
                };
                fill_method_site(
                    vm,
                    site as usize,
                    MethodWay {
                        shape,
                        method,
                        target: MethodTarget::Proto {
                            home,
                            pid,
                            ptr: ptr as usize,
                            n_slots: n_slots as u32,
                            effects,
                        },
                    },
                );
                pid
            }
            MethodEntry::Native(_)
            | MethodEntry::Field(_)
            | MethodEntry::FieldOr { .. }
            | MethodEntry::Intrinsic(_)
            | MethodEntry::Miss => return BAIL_BASE,
        }
    };
    // The inline arms were compiled for the call's exact arity; a body with another arity (or one
    // that allocates as a generator) is the interpreter's.
    let proto = &vm.program.protos[pid];
    if proto.arity != argc + 1 || proto.is_generator {
        return BAIL_BASE;
    }
    let status = inlined_call_checks(vm, span_of(line, col, file), ip);
    if status != OK {
        return status;
    }
    #[cfg(test)]
    vm.inline_method_calls
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    write_out(out, Value::from_bits(pid as u64));
    write_out(out.wrapping_add(8), Value::from_bits(at as u64));
    OK
}

/// What [`run_compiled`] checks before a callee's body, for a body that is lowered at the call at `ip`.
/// The call's operands are on `vm.stack`, so a collection finds them.
fn inlined_call_checks(vm: &mut Vm, span: Span, ip: u64) -> u64 {
    // The one-runner budget: a spent budget parks this frame at the call op so the dispatcher
    // yields the fiber; the next slice goes on at the same call.
    let cost = vm.jit_call_cost();
    if vm.reds < cost {
        vm.jit_resume_ip = ip as usize;
        return CALL_YIELD;
    }
    vm.reds -= cost;
    // No callee frame exists (an inlined body contains no call), so the probe must leave `call_depth`
    // unchanged: a refusal bails and the interpreter re-runs the call and raises the identical fault at
    // the same span. Run only when the cheap predicate says it may refuse.
    if vm.quiesce.run_halt_hint() || vm.call_depth >= MAX_CALL_DEPTH {
        if vm.frame_depth_guard(true, span).is_err() {
            return BAIL_BASE;
        }
        vm.call_depth -= 1;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    if let Some(e) = vm.jit_over_cap(span) {
        vm.jit_halt = Some(e);
        return HALT;
    }
    OK
}

/// The slow path of `call_poll` (`jit_poll.rs`): a check of an inlined call may be due.
pub(super) extern "C" fn host_inline_call(
    vm: *mut Vm,
    line: u64,
    col: u64,
    file: u64,
    ip: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    #[cfg(test)]
    if let Some(shared) = &vm.jit_shared {
        shared.poll_calls.fetch_add(1, Ordering::Relaxed);
    }
    inlined_call_checks(vm, span_of(line, col, file), ip)
}

/// Drop the receiver and the arguments of an inlined method call: `vm.stack` ends at `len` again.
pub(super) extern "C" fn host_truncate(vm: *mut Vm, len: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    vm.stack.truncate(len as usize);
    OK
}

/// Record one resolved method entry at `site`: the first empty way, or way 0 once all four are
/// taken (a site with more than four shapes thrashes, like the interpreter's four-way IC).
fn fill_method_site(vm: &mut Vm, site: usize, way: MethodWay) {
    let Some(ways) = vm.jit.as_mut().and_then(|j| j.method_sites.get_mut(site)) else {
        return;
    };
    let slot = ways.iter().position(Option::is_none).unwrap_or(0);
    ways[slot] = Some(way);
}

/// Rebuild a span from the three words a lowering embeds.
fn span_of(line: u64, col: u64, file: u64) -> crate::lexer::Span {
    crate::lexer::Span {
        line: line as u32,
        col: col as u32,
        file: file as u32,
    }
}

/// Write one `Value` word to the 8-byte stack slot the lowering reserved.
///
/// SAFETY: `out` is an 8-byte, 8-aligned stack slot the compiled function passed with `out_slot`;
/// it lives on the Rust stack for this call and nothing can move it.
fn write_out(out: u64, v: Value) {
    unsafe { (out as *mut u64).write_unaligned(v.to_bits()) };
}

/// `IterInit`: the operand is the top of `vm.stack`, and its iterator replaces it. An `iter` hook is user
/// code and a value that does not iterate faults: both deopt with the stack untouched.
pub(super) extern "C" fn host_iter_init(vm: *mut Vm) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(&v) = vm.stack.last() else {
        return BAIL_BASE;
    };
    if vm.hook_of(v, crate::base::hooks::Hook::Iter) {
        return BAIL_BASE;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    let Some(it) = vm.iterator_of(v) else {
        return BAIL_BASE;
    };
    *vm.stack.last_mut().expect("the operand") = it;
    OK
}

/// `IterNext` on a cursor: [`OK`] with the item in `out`, or [`ITER_END`]. A step that needs a frame (a
/// generator, a `next` hook, a channel) deopts.
pub(super) extern "C" fn host_iter_next(vm: *mut Vm, word: u64, out: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    let Some(h) = Value::from_bits(word).as_obj() else {
        return BAIL_BASE;
    };
    if !matches!(vm.heap.get(h), Obj::Iter { .. }) {
        return BAIL_BASE;
    }
    match vm.cursor_step(h) {
        Step::Item(v) => {
            write_out(out, v);
            OK
        }
        Step::End => ITER_END,
        Step::Recv(_) => BAIL_BASE,
    }
}

/// `NewMap`: the literal's `2n` operands are on `vm.stack` (the lowering synced them) and stay
/// rooted across every phase-1 hash. Only a literal whose keys are all plain ([`Vm::is_plain_key`]) is
/// admitted here: a struct/enum key's `hash`/`eq` is user code that may print or mutate, so it
/// deopts before any hook runs and the interpreter builds that literal once. The one
/// [`Vm::new_map`] core consumes the operands and pushes the map; a fault leaves the stack as it
/// found it so the interpreter re-runs the op at its own span and raises the identical error.
pub(super) extern "C" fn host_new_map(vm: *mut Vm, n: u64, line: u64, col: u64, file: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let n = n as usize;
    if vm.stack.len() / 2 < n {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - 2 * n;
    for j in 0..n {
        if !vm.is_plain_key(vm.stack[at + 2 * j]) {
            return BAIL_BASE;
        }
    }
    vm.gc_poll();
    vm.jit_gc_check();
    match vm.new_map(n, span_of(line, col, file)) {
        Ok(()) => OK,
        Err(_) => BAIL_BASE,
    }
}

/// Whether `get_index` on this receiver and key stays free of user code. A list/str/bytes/
/// bytearray read is pure; a map read is pure only for a plain key ([`Vm::is_plain_key`]). A struct/enum receiver
/// (its `index` hook) or a struct/enum key (its `hash`/`eq` hook) may print or mutate, so the
/// helper deopts BEFORE the hook runs — the interpreter then runs the op once, so no effect can
/// replay.
fn is_pure_index_read(vm: &Vm, obj: Value, key: Value) -> bool {
    match obj.as_obj() {
        Some(h) => match vm.heap.get(h) {
            Obj::List(_) | Obj::Bytes(_) | Obj::ByteArray(_) | Obj::Str(_) => true,
            Obj::Map(_) => vm.is_plain_key(key),
            Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::Tuple(_)
            | Obj::Set(_)
            | Obj::Struct { .. }
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Func { .. }
            | Obj::Closure { .. }
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Channel(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Fd(_)
            | Obj::Generator(_) => false,
        },
        None => false,
    }
}

/// The write sibling of [`is_pure_index_read`]: a list or bytearray store is pure, and a map store
/// is pure only for a plain key (no user `hash`/`eq`).
fn is_pure_index_write(vm: &Vm, obj: Value, key: Value) -> bool {
    match obj.as_obj() {
        Some(h) => match vm.heap.get(h) {
            Obj::List(_) | Obj::ByteArray(_) => true,
            Obj::Map(_) => vm.is_plain_key(key),
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::Tuple(_)
            | Obj::Set(_)
            | Obj::Struct { .. }
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Func { .. }
            | Obj::Closure { .. }
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Channel(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Fd(_)
            | Obj::Generator(_) => false,
        },
        None => false,
    }
}

/// `GetIndex`: the receiver and key are the top two `vm.stack` slots (the lowering synced them,
/// so every operand below is rooted too). The one [`Vm::get_index`] core pops both and pushes the
/// value; on a fault the helper restores the entry stack and deopts, so the interpreter raises
/// its own fault at this span. Only a pure receiver/key shape is admitted (see
/// [`is_pure_index_read`]).
pub(super) extern "C" fn host_get_index(
    vm: *mut Vm,
    line: u64,
    col: u64,
    file: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    if vm.stack.len() < 2 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - 2;
    let (obj, key) = (vm.stack[at], vm.stack[at + 1]);
    if !is_pure_index_read(vm, obj, key) {
        return BAIL_BASE;
    }
    // A flat-key map read needs none of the generic index dispatch: the same probe core the
    // interpreter's map arm calls, with the receiver and key already on the stack (rooted). A miss
    // or a fault bails untouched, so the interpreter raises the identical fault.
    if let Some(h) = obj.as_obj()
        && matches!(vm.heap.get(h), Obj::Map(_))
        && vm.is_flat_hash_key(key)
    {
        let hk = vm.scalar_hash(key);
        if let Ok(Some(v)) = vm.map_lookup(h, hk, key, span_of(line, col, file)) {
            vm.stack.truncate(at);
            write_out(out, v);
            return OK;
        }
        return BAIL_BASE;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    let run = vm.get_index(false, span_of(line, col, file));
    finish_pair(vm, at, [obj, key], run, out)
}

/// `GetIndex` in an inlined body: [`host_get_index`] with the operands as words, for a receiver and key that
/// the plain loads did not take. It does not collect, because the body's words are no GC roots, and it leaves
/// `vm.stack` at its length.
pub(super) extern "C" fn host_body_index(vm: *mut Vm, obj: u64, key: u64, out: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    let pair = [Value::from_bits(obj), Value::from_bits(key)];
    if !is_pure_index_read(vm, pair[0], pair[1]) {
        return BAIL_BASE;
    }
    let at = vm.stack.len();
    vm.stack.extend_from_slice(&pair);
    let run = vm.get_index(false, Span::RUNTIME);
    let status = finish_pair(vm, at, pair, run, out);
    vm.stack.truncate(at);
    status
}

/// `x.len()` in an inlined body, for a receiver that is no list. It collects nothing.
pub(super) extern "C" fn host_body_len(vm: *mut Vm, recv: u64, method: u64, out: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    let recv = Value::from_bits(recv);
    let MethodEntry::Native(arm) = vm.method_entry(recv, MethodId(method as u32)) else {
        return BAIL_BASE;
    };
    match vm.jit_native_method(recv, arm, &[], Span::RUNTIME) {
        Some(Ok(v)) => {
            write_out(out, v);
            OK
        }
        Some(Err(_)) | None => BAIL_BASE,
    }
}

/// The hash of the string `word`, which keeps it from now on. It collects nothing.
pub(super) extern "C" fn host_str_hash(vm: *mut Vm, word: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    vm.scalar_hash(Value::from_bits(word))
}

/// End an op that popped the `pair` at `at` and pushed one value: move the value to `out`. After a
/// fault, put the pair back, so the interpreter runs the op again and raises the fault.
fn finish_pair(
    vm: &mut Vm,
    at: usize,
    pair: [Value; 2],
    run: Result<(), RuntimeError>,
    out: u64,
) -> u64 {
    if run.is_ok()
        && let Some(v) = vm.stack.pop()
    {
        write_out(out, v);
        return OK;
    }
    vm.stack.truncate(at);
    vm.stack.extend_from_slice(&pair);
    BAIL_BASE
}

/// `Contains`: the needle and the container are the top two `vm.stack` slots. A plain needle ([`Vm::is_plain_key`]) in a list,
/// str, map or set runs the interpreter's own [`Vm::op_contains`]: no `hash`, `eq` or `contains` hook can
/// run, and nothing allocates. Any other pair deopts before it starts.
pub(super) extern "C" fn host_contains(
    vm: *mut Vm,
    line: u64,
    col: u64,
    file: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    if vm.stack.len() < 2 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - 2;
    let (needle, container) = (vm.stack[at], vm.stack[at + 1]);
    let builtin = container.as_obj().is_some_and(|h| {
        let obj = vm.heap.get(h);
        matches!(obj, Obj::List(_) | Obj::Str(_) | Obj::Map(_) | Obj::Set(_))
    });
    if !builtin || !vm.is_plain_key(needle) {
        return BAIL_BASE;
    }
    let run = vm.op_contains(false, span_of(line, col, file));
    finish_pair(vm, at, [needle, container], run, out)
}

/// `SetIndex`: the receiver, key and value are the top three `vm.stack` slots. The one
/// [`Vm::set_index`] core consumes them; a fault restores the entry stack and deopts, so the
/// interpreter re-runs the identical store and raises its own fault. Only a pure receiver/key
/// shape is admitted (see [`is_pure_index_write`]).
pub(super) extern "C" fn host_set_index(vm: *mut Vm, line: u64, col: u64, file: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    if vm.stack.len() < 3 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - 3;
    let (obj, key, val) = (vm.stack[at], vm.stack[at + 1], vm.stack[at + 2]);
    if !is_pure_index_write(vm, obj, key) {
        return BAIL_BASE;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    match vm.set_index(false, span_of(line, col, file)) {
        Ok(()) => OK,
        Err(_) => {
            vm.stack.truncate(at);
            vm.stack.extend_from_slice(&[obj, key, val]);
            BAIL_BASE
        }
    }
}

/// `ConstStr` at the first push of literal `n`. It cannot fail, and it collects nothing.
pub(super) extern "C" fn host_const_str(vm: *mut Vm, n: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    vm.const_str(n as u32).to_bits()
}

/// `ToStr`: renders the stack top in place. Only a hook-free scalar (`render_scalar`) is admitted;
/// any other value deopts before rendering, so a `str` hook never runs from a compiled frame and
/// any side effect it has runs exactly once, in the interpreter.
pub(super) extern "C" fn host_to_str(vm: *mut Vm, line: u64, col: u64, file: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(&v) = vm.stack.last() else {
        return BAIL_BASE;
    };
    let mut out = String::new();
    if !vm.render_scalar(&mut out, v) {
        return BAIL_BASE;
    }
    // The rendered value is rooted at the stack top across the poll; the alloc itself never
    // collects.
    vm.gc_poll();
    vm.jit_gc_check();
    match vm.str_finish(StrThen::ToStr, out, span_of(line, col, file)) {
        Ok(()) => OK,
        Err(e) => {
            vm.jit_halt = Some(e);
            HALT
        }
    }
}

/// `BuildStr`: one buffer over hook-free parts, exactly as the interpreter's fast path. A part that
/// needs the walk deopts with the stack untouched, so the interpreter renders the whole op.
pub(super) extern "C" fn host_build_str(vm: *mut Vm, n: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let n = n as usize;
    if vm.stack.len() < n {
        return BAIL_BASE;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    match vm.build_str_scalars(n) {
        Some(()) => OK,
        None => BAIL_BASE,
    }
}

/// `GetField`: takes the object as a word and writes the value to the caller's stack slot
/// (`out`), so the operand stack is untouched. Any failure is a deopt; the interpreter re-runs
/// the op and builds the fault (and its span) itself.
pub(super) extern "C" fn host_get_field(
    vm: *mut Vm,
    obj: u64,
    ic: u64,
    name_ptr: u64,
    name_len: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    let name = embedded_str(name_ptr, name_len);
    match vm.get_field_value(Value::from_bits(obj), name, ic as u32, Span::RUNTIME) {
        Ok(v) => {
            write_out(out, v);
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// `SetField`: stack-neutral, so a failed write only has to deopt (the caller restores the two
/// words it popped from SSA or the operand stack).
pub(super) extern "C" fn host_set_field(
    vm: *mut Vm,
    obj: u64,
    val: u64,
    ic: u64,
    name_ptr: u64,
    name_len: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    count_access(vm);
    let name = embedded_str(name_ptr, name_len);
    match vm.set_field_value(
        Value::from_bits(obj),
        Value::from_bits(val),
        name,
        ic as u32,
        Span::RUNTIME,
    ) {
        Ok(()) => OK,
        Err(_) => BAIL_BASE,
    }
}

/// The guard-and-call half of a direct call, with the callee's entry and effects already resolved
/// (freshly, or from a call site's cache). Runs the body, then leaves its result on the stack.
/// `pid`/`call_span` name the callee frame that a stopped chain materializes (below); the caller passes its own call site's span.
#[allow(clippy::too_many_arguments)]
fn run_compiled(
    vm: &mut Vm,
    pid: ProtoId,
    call_span: Span,
    home: GcRef,
    at: usize,
    argc: usize,
    operands_at: usize,
    ptr: *const u8,
    n_slots: usize,
    effects: Effects,
) -> u64 {
    // The callee reads its own `CallFrame`, and here it would read its caller's: the interpreter makes
    // the call. A callee that prints or changes data runs here: a deopt keeps its frame (below), so
    // nothing it did runs again.
    if effects.needs_frame {
        return BAIL_BASE;
    }
    // A compiled direct call is a host Rust frame. Deep plain recursion relies on the interpreter's
    // call flattening (heap frames) to run on a small host stack, so past the cap the chain moves to
    // interpreter frames (`CALL_YIELD`), and the pending call goes on compiled at nest 0. No helper runs
    // the dispatcher, so `try_run_jit` always starts at nest 0 and the call makes progress.
    if vm.jit_nest >= JIT_MAX_NEST {
        return CALL_YIELD;
    }
    // The interpreter charges one reduction unit per dispatched op and the dispatcher yields when
    // the budget hits zero. A compiled call chain has no back-edge and dispatches nothing, so a
    // loop-free recursion would never pay the budget and would never relinquish its runner: at one
    // runner, a sibling that was queued (an `Executor` job) or woken (a timer) would wait for the
    // recursion to return, and its `os.exit` or heap-cap halt would land after the work it should
    // have stopped. Charge the call here, and at zero yield the chain (`CALL_YIELD`): the compiled
    // callers propagate it and each materializes its frame at its pending call (below), so the
    // dispatcher's next slice sees `reds == 0`, yields the fiber with every frame intact, and the
    // deepest pending call re-enters compiled code when the fiber next runs. No completed subcall
    // replays — the frames keep the slots and operand stacks the compiled code already wrote.
    //
    // Only at ONE runner: with more, an idle worker picks the queued or woken work up directly
    // (`notify_woken`'s `wake_idle`), so a yield here is pure overhead — measured on `fib`, charging
    // unconditionally cost 2.77×→1.56× because every budget slice ended in a handover.
    // Only where the dispatcher maintains a budget at all: a `Vm` with no M:N sched (`mn` is `None`)
    // never charges `reds` and never refills it, so treating its permanent 0 as an exhausted budget
    // would disable every compiled direct call there forever.
    let cost = vm.jit_call_cost();
    if vm.reds < cost {
        return CALL_YIELD;
    }
    vm.reds -= cost;
    // Charge and bound the call through the interpreter's own entry guard: it bumps
    // `call_depth`, reads the run-wide halt (`os.exit`, `--max-heap`, a deadlock verdict) and
    // raises the one depth error. A refused entry bails to the interpreter, which re-runs the
    // proto and raises the same fault at the same point. The common case is one hint load, a
    // compare and the bump; the span and the full guard run only when it may refuse.
    if vm.quiesce.run_halt_hint() || vm.call_depth >= MAX_CALL_DEPTH {
        let span = vm.frames.last().map_or(Span::RUNTIME, |f| f.call_span);
        if vm.frame_depth_guard(true, span).is_err() {
            return BAIL_BASE;
        }
    } else {
        vm.call_depth += 1;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    // A call chain with no loop meets no other `--max-heap` check until it returns.
    if vm.jit_collected
        && let Some(e) = vm.jit_over_cap(call_span)
    {
        vm.call_depth -= 1;
        vm.jit_halt = Some(e);
        return HALT;
    }
    // The callee's slots above the arguments start empty. One bulk fill (the loop it replaces
    // measured flat, Task 1); `fib` has no slots beyond its one argument.
    if vm.stack.len() < at + n_slots {
        vm.stack.resize(at + n_slots, Value::nil());
    }
    // SAFETY: `ptr` is a finalised function of `vm.jit`'s module with this exact signature.
    let f: extern "C" fn(*mut Vm, u64, u64, u64, u64) -> u64 = unsafe { mem::transmute(ptr) };
    #[cfg(test)]
    if let Some(shared) = &vm.jit_shared {
        shared.heat.starts.fetch_add(1, Ordering::Relaxed);
    }
    vm.jit_nest += 1;
    let status = f(vm as *mut Vm, at as u64, argc as u64, 0, home.0 as u64);
    vm.jit_nest -= 1;
    if status == CALL_YIELD || status >= BAIL_BASE {
        // The chain stops here: at a call inside this callee that did not run (a spent budget, the nest
        // cap), at a call whose callee stopped, or at an op of its own that deopted. Materialize the
        // callee as an interpreter frame with its slots and operand stack exactly as the compiled code
        // left them, so nothing runs twice. `call_depth` keeps this frame's bump: it is a counted frame
        // now, and `return_finish` releases it when the frame returns. Every caller does the same, up
        // to `try_run_jit`.
        let (ip, jit_resume) = if status >= BAIL_BASE {
            // The interpreter runs the op that deopted, so the frame must not go back in at `ip`.
            let ip = (status - BAIL_BASE) as usize;
            vm.jit_count_bail(pid, ip);
            (ip, vm.jit_resume_after(pid, ip))
        } else if vm.jit_yield_frames.is_empty() {
            // The deepest frame: its pending call or loop header runs compiled.
            (vm.jit_resume_ip, vm.jit_resume_ip)
        } else {
            (vm.jit_resume_ip, NO_RESUME)
        };
        // A `Call`'s callee word sits just below the slots (`operands_at == at - 1`) and is
        // the caller's pending operand, so it stays: the frame's `callee_below` tells
        // `return_finish` to truncate there when the result lands. A method call's receiver
        // IS slot 0 (`operands_at == at`), so no word sits below. Buffer, not `vm.frames`:
        // the unwind meets this callee before its callers, but the frames Vec wants call
        // order (deepest last). `try_run_jit` drains reversed.
        vm.jit_yield_frames.push(CallFrame {
            proto: pid,
            ip,
            base: at,
            callee_below: operands_at < at,
            yield_parked: true,
            jit_resume,
            home,
            closure: None,
            counted: true,
            is_toplevel: false,
            deferred: Vec::new(),
            defer_markers: Vec::new(),
            nursery_len: vm.eager_scheds.len(),
            call_span,
            argc,
            ret: RetAction::Push,
        });
        return CALL_YIELD;
    }
    vm.call_depth -= 1;
    if status == OK
        && let Some(result) = vm.stack.pop()
    {
        vm.stack.truncate(operands_at);
        vm.stack.push(result);
    }
    status
}

/// Resolve a callee proto to its compiled entry: the arity check, the lazy compile and the
/// effects read. One resolver for both call paths (a direct `Call` and a method body).
fn resolve_compiled(
    vm: &mut Vm,
    callee_pid: ProtoId,
    argc: usize,
) -> Option<(*const u8, usize, Effects)> {
    if !vm.program.protos[callee_pid].accepts(argc) {
        return None;
    }
    // The callee may not have been compiled yet: `entry` compiles it lazily against this VM's
    // module. A refusal (ineligible) bails the caller; the interpreter then enters the callee's
    // frame at `ip == 0` and compiles it on a later attempt.
    let ptr = vm.jit.as_mut().and_then(|j| j.entry(callee_pid))?;
    let effects = vm
        .jit
        .as_ref()
        .map_or_else(Effects::default, |j| j.effects(callee_pid));
    Some((ptr, vm.program.protos[callee_pid].n_slots, effects))
}

/// `Call` — run the callee directly when it is an eligible proto. The callee is the
/// value under the arguments; `site` keys the per-run resolved-callee cache. A hit skips the heap
/// walk, the arity check, the entry lookup and the effects scan; the guards in [`run_compiled`] and
/// the depth/reduction/GC checks still run. A swept callee slot can be reused, so a word match is
/// re-validated against the live heap object's `(proto, home)` before the cached entry is trusted.
pub(super) extern "C" fn host_call(
    vm: *mut Vm,
    argc: u64,
    floor: u64,
    site: u64,
    ip: u64,
    line: u64,
    col: u64,
    file: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let (argc, floor, site) = (argc as usize, floor as usize, site as usize);
    let call_span = span_of(line, col, file);
    if vm.stack.len() < floor + argc + 1 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    let callee_idx = at - 1;
    let callee = vm.stack[callee_idx];
    let word = callee.to_bits();

    let mut hit = None;
    if let Some(jit) = vm.jit.as_mut()
        && let Some(cell) = jit.call_sites.get(site)
        && cell.word == word
        && let Some(h) = callee.as_obj()
        && let Some(Obj::Func { proto, home }) = vm.heap.try_get(h)
        && *proto == cell.pid
        && home.0 == cell.home
    {
        hit = Some((
            *home,
            cell.pid,
            cell.ptr as *const u8,
            cell.n_slots as usize,
            cell.effects,
        ));
    }
    if let Some((home, pid, ptr, n_slots, effects)) = hit {
        let status = run_compiled(
            vm, pid, call_span, home, at, argc, callee_idx, ptr, n_slots, effects,
        );
        if status == CALL_YIELD {
            vm.jit_resume_ip = ip as usize;
        }
        return status;
    }

    let callee = match callee.as_obj() {
        Some(h) => match vm.heap.get(h) {
            Obj::Func { proto, home } => Some((*proto, *home)),
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
            | Obj::Struct { .. }
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Closure { .. }
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Channel(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Fd(_)
            | Obj::Generator(_) => None,
        },
        None => None,
    };
    let Some((callee_pid, home)) = callee else {
        return BAIL_BASE;
    };
    let Some((ptr, n_slots, effects)) = resolve_compiled(vm, callee_pid, argc) else {
        return BAIL_BASE;
    };
    // Publish the resolved callee for the next call at this site. Even a refused
    // (`needs_frame`) callee is cached: the hit path runs the same guard in `run_compiled`.
    if let Some(jit) = vm.jit.as_mut()
        && let Some(cell) = jit.call_sites.get_mut(site)
    {
        *cell = CallCache {
            word,
            pid: callee_pid,
            home: home.0,
            ptr: ptr as usize,
            n_slots: n_slots as u32,
            effects,
        };
    }
    let status = run_compiled(
        vm, callee_pid, call_span, home, at, argc, callee_idx, ptr, n_slots, effects,
    );
    if status == CALL_YIELD {
        vm.jit_resume_ip = ip as usize;
    }
    status
}

/// `CallProto` — a statically resolved callee. The op carries the proto id, so there is no callee
/// value to validate and no per-site cache; the entry is compiled lazily on the first call
/// (`Jit::entry`), and a refusal (an ineligible callee, a count [`Proto::accepts`] rejects) bails to the interpreter,
/// which enters the same proto. The stack is `[args…]` with no callee word, so `run_compiled`'s
/// `operands_at` is the args' own base (`callee_below` is false).
pub(super) extern "C" fn host_call_proto(
    vm: *mut Vm,
    proto: u64,
    argc: u64,
    floor: u64,
    ip: u64,
    line: u64,
    col: u64,
    file: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let (proto, argc, floor) = (proto as ProtoId, argc as usize, floor as usize);
    if vm.stack.len() < floor + argc {
        return BAIL_BASE;
    }
    if !vm.program.protos[proto].accepts(argc) {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    // One borrow proves the `Jit` exists: `entry` compiled the callee (or found it compiled), so
    // the effects and home reads below cannot miss.
    let (ptr, effects, home_idx) = {
        let Some(jit) = vm.jit.as_mut() else {
            return BAIL_BASE;
        };
        let Some(ptr) = jit.entry(proto) else {
            return BAIL_BASE;
        };
        (ptr, jit.effects(proto), jit.home(proto) as usize)
    };
    let n_slots = vm.program.protos[proto].n_slots;
    let home = vm.module_obj(home_idx);
    let status = run_compiled(
        vm,
        proto,
        span_of(line, col, file),
        home,
        at,
        argc,
        at,
        ptr,
        n_slots,
        effects,
    );
    if status == CALL_YIELD {
        vm.jit_resume_ip = ip as usize;
    }
    status
}

pub(super) extern "C" fn host_return(vm: *mut Vm, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    if let Some(value) = vm.stack.pop() {
        vm.stack.truncate(floor as usize);
        vm.stack.push(value);
    }
    vm.jit_gc_check();
    OK
}

/// What [`Vm::run_callback`] did.
pub(super) enum CallbackRun {
    /// The callback returned this value.
    Done(Value),
    /// The callback stopped in compiled code and is on `Vm::frames` now; its return applies the
    /// caller's `RetAction`.
    Pushed,
    /// Nothing ran: the caller uses `Vm::push_callback_frame`.
    NotRun,
}

impl Vm {
    /// The compiled body of the callback `f`, for a loop that calls it many times. `None` when it is
    /// not compiled yet (its first frame does that), needs a frame of its own or does not take `argc`
    /// arguments.
    pub(super) fn callback_target(&self, f: Value, argc: usize) -> Option<CallCache> {
        let jit = self.jit.as_ref()?;
        let (pid, home) = match self.callable(f)? {
            Callee::Func { proto, home } | Callee::Closure { proto, home } => (proto, home),
            Callee::Native { .. } | Callee::Builtin(_) | Callee::Cffi(_) => return None,
        };
        let (ptr, effects) = jit.compiled(pid)?;
        let proto = &self.program.protos[pid];
        (!effects.needs_frame && proto.accepts(argc)).then_some(CallCache {
            word: f.to_bits(),
            pid,
            home: home.0,
            ptr: ptr as usize,
            n_slots: proto.n_slots as u32,
            effects,
        })
    }

    /// Call the compiled callback `t` ([`Vm::callback_target`]) from an interpreted loop, without a
    /// frame. The loop has no op per element, so each call charges the reduction budget (at one runner
    /// [`run_compiled`] does it); when it is spent nothing runs, and the frame the caller then pushes brings the dispatcher to its own yield.
    pub(super) fn run_callback(
        &mut self,
        t: &CallCache,
        args: &[Value],
        ret: RetAction,
        span: Span,
    ) -> Result<CallbackRun, RuntimeError> {
        if self.mn.is_some() && !self.jit_one_runner {
            if self.reds == 0 {
                return Ok(CallbackRun::NotRun);
            }
            self.reds -= 1;
        }
        let at = self.stack.len();
        self.stack.extend_from_slice(args);
        // An entry from the interpreter, like `try_run_jit`'s.
        self.jit_run = self.jit_run_state();
        let status = run_compiled(
            self,
            t.pid,
            span,
            GcRef(t.home),
            at,
            args.len(),
            at,
            t.ptr as *const u8,
            t.n_slots as usize,
            t.effects,
        );
        let run = if status == OK {
            CallbackRun::Done(self.pop())
        } else if status == HALT {
            return Err(self
                .jit_halt
                .take()
                .expect("HALT status carries a captured fault"));
        } else if self.jit_yield_frames.is_empty() {
            // Refused before the body ran: the depth cap, a halt or the one-runner budget.
            self.stack.truncate(at);
            return Ok(CallbackRun::NotRun);
        } else {
            let first = self.frames.len();
            self.jit_push_yielded();
            let closure = Value::from_bits(t.word)
                .as_obj()
                .filter(|&h| matches!(self.heap.get(h), Obj::Closure { .. }));
            // The interpreter's loop called this frame, not a compiled caller.
            let frame = &mut self.frames[first];
            frame.closure = closure;
            frame.yield_parked = false;
            frame.ret = ret;
            CallbackRun::Pushed
        };
        match self.jit_over_cap(span) {
            None => Ok(run),
            Some(e) => Err(e),
        }
    }
}
