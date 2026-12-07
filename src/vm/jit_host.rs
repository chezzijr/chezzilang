//! VM: the C-ABI helper functions compiled code calls (`feature = "jit"`).
//!
//! Each receives the running `Vm` as a raw pointer. The compiled function was entered from
//! `Vm::try_run_jit`, which passes its own `self`. A helper that can fail restores the operand
//! stack to the op's entry before it returns a deopt status; the lowering in `jit.rs` owns the
//! stack effects around it. The lowering declares each symbol in `Cranelift::build`.

use std::mem;
use std::sync::Arc;

use super::jit::{BAIL_BASE, Effects, HALT, JIT_MAX_NEST, OK, POPPED_FALSE, POPPED_NOT_BOOL};
use super::*;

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
    vm.jit_back_edge(span, target as usize, ip as usize)
}

pub(super) extern "C" fn host_get_global(vm: *mut Vm, home: u64, slot: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let span = vm.frames.last().map_or(Span::RUNTIME, |f| f.call_span);
    match vm.read_slot(GcRef(home as u32), slot as u32, span) {
        Ok(v) => {
            vm.stack.push(v);
            OK
        }
        Err(_) => BAIL_BASE,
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
    // `new_struct` may split the arguments off before it fails; keep a GC-rooted copy (the same
    // buffer a direct call uses) so the deopt hands the interpreter its entry stack.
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
    let items = RVec::from_slice(&vm.stack[at..]);
    vm.stack.truncate(at);
    let h = vm.heap.alloc(Obj::List(items));
    vm.stack.push(Value::obj(h));
    OK
}

/// `CallMethod` through [`Vm::jit_native_method`]: the receiver and arguments are on `vm.stack`.
/// Only the narrow builtin seam is admitted; anything else deopts at the call, and so does a
/// method fault, because every admitted method faults before it mutates and the interpreter
/// re-raises the same fault (with the op's own span) when it re-runs the instruction.
pub(super) extern "C" fn host_method(
    vm: *mut Vm,
    method: u64,
    argc: u64,
    line: u64,
    col: u64,
    file: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let argc = argc as usize;
    if vm.stack.len() < argc + 1 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc - 1;
    let recv = vm.stack[at];
    let args: Vec<Value> = vm.stack[at + 1..].to_vec();
    let span = crate::lexer::Span {
        line: line as u32,
        col: col as u32,
        file: file as u32,
    };
    // `push` grows a list and `join` allocates; poll with the operands rooted on `vm.stack`.
    vm.gc_poll();
    vm.jit_gc_check();
    let method = crate::base::method_table::MethodId(method as u32);
    match vm.jit_native_method(recv, method, &args, span) {
        Some(Ok(v)) => {
            vm.stack.truncate(at);
            write_out(out, v);
            OK
        }
        Some(Err(_)) | None => BAIL_BASE,
    }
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

/// Whether `v` is a heap list. The `for`-sequence helpers admit only a list; every other iterand
/// deopts to the interpreter (a str/set/map snapshot, a cursor, a user `iter`/`next` hook or a
/// channel).
fn is_list(vm: &Vm, v: Value) -> bool {
    matches!(v.as_obj(), Some(h) if matches!(vm.heap.get(h), Obj::List(_)))
}

/// `IterableToCursor` on a list: a list has no `iter` hook, so the conversion is the identity.
/// Any other value may run user code or produce a cursor, so it deopts at this op.
pub(super) extern "C" fn host_iterable_to_cursor(vm: *mut Vm, word: u64, out: u64) -> u64 {
    let vm = unsafe { &*vm };
    if !is_list(vm, Value::from_bits(word)) {
        return BAIL_BASE;
    }
    write_out(out, Value::from_bits(word));
    OK
}

pub(super) extern "C" fn host_is_channel(vm: *mut Vm, word: u64, out: u64) -> u64 {
    let vm = unsafe { &*vm };
    let v = Value::from_bits(word);
    if !is_list(vm, v) {
        return BAIL_BASE;
    }
    write_out(out, Value::bool(vm.value_is_channel(v)));
    OK
}

pub(super) extern "C" fn host_has_next_hook(vm: *mut Vm, word: u64, out: u64) -> u64 {
    let vm = unsafe { &*vm };
    let v = Value::from_bits(word);
    if !is_list(vm, v) {
        return BAIL_BASE;
    }
    write_out(
        out,
        Value::bool(vm.hook_of(v, crate::base::hooks::Hook::Next)),
    );
    OK
}

pub(super) extern "C" fn host_is_generator(vm: *mut Vm, word: u64, out: u64) -> u64 {
    let vm = unsafe { &*vm };
    let v = Value::from_bits(word);
    if !is_list(vm, v) {
        return BAIL_BASE;
    }
    write_out(out, Value::bool(vm.value_is_generator(v)));
    OK
}

pub(super) extern "C" fn host_is_cursor(vm: *mut Vm, word: u64, out: u64) -> u64 {
    let vm = unsafe { &*vm };
    let v = Value::from_bits(word);
    if !is_list(vm, v) {
        return BAIL_BASE;
    }
    write_out(out, Value::bool(vm.value_is_cursor(v)));
    OK
}

/// `ArrLen`: a list's length as an inline int. A non-list deopts (the interpreter's `ArrLen` treats
/// one as a compiler-invariant break, so it must not be reached here).
pub(super) extern "C" fn host_arr_len(vm: *mut Vm, word: u64, out: u64) -> u64 {
    let vm = unsafe { &*vm };
    match vm.list_len(Value::from_bits(word)) {
        Some(n) => {
            write_out(out, Value::int(n));
            OK
        }
        None => BAIL_BASE,
    }
}

/// `ListClone`: the operand is the top of `vm.stack` (the lowering synced it), so it stays rooted
/// across the poll. The helper replaces that slot with the snapshot; any non-list deopts with the
/// stack untouched.
pub(super) extern "C" fn host_list_clone(vm: *mut Vm, line: u64, col: u64, file: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(&v) = vm.stack.last() else {
        return BAIL_BASE;
    };
    if !is_list(vm, v) {
        return BAIL_BASE;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    match vm.list_clone(v, span_of(line, col, file)) {
        Ok(clone) => {
            if let Some(top) = vm.stack.last_mut() {
                *top = clone;
            }
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// `GetIndex` on a list: the one `list_index` rule. Any error (a non-list receiver, a non-int key,
/// an out-of-bounds index) deopts so the interpreter raises its own fault at this span.
pub(super) extern "C" fn host_get_index(
    vm: *mut Vm,
    obj: u64,
    key: u64,
    line: u64,
    col: u64,
    file: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    match vm.list_index(
        Value::from_bits(obj),
        Value::from_bits(key),
        span_of(line, col, file),
    ) {
        Ok(v) => {
            write_out(out, v);
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// `ConstStr`: the lowering embeds the address of the op's own `String` in the `Arc<Program>` the
/// compiled code runs against, so the helper interns on the exact key the interpreter uses and
/// pushes the shareable handle.
pub(super) extern "C" fn host_const_str(vm: *mut Vm, key: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    // SAFETY: the key is a live `&String` inside `Arc<Program>`, which outlives every compiled
    // call; the pointer does not move and the literal is never mutated.
    let s = unsafe { &*(key as *const String) };
    let v = vm.const_str(s);
    vm.stack.push(v);
    OK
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

/// `Call` — run the callee directly when it is an eligible, print-free proto. The callee is the
/// value under the arguments, so only the argument count and the caller's operand floor are needed.
pub(super) extern "C" fn host_call(vm: *mut Vm, argc: u64, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let (argc, floor) = (argc as usize, floor as usize);
    if vm.stack.len() < floor + argc + 1 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    let callee_idx = at - 1;
    let callee = vm.stack[callee_idx];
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
            | Obj::Socket(_)
            | Obj::Listener(_)
            | Obj::Writer(_)
            | Obj::Reader(_)
            | Obj::Generator(_) => None,
        },
        None => None,
    };
    let Some((callee_pid, home)) = callee else {
        return BAIL_BASE;
    };
    if vm.program.protos[callee_pid].arity != argc {
        return BAIL_BASE;
    }
    // Any `Value` word may cross; the callee's arithmetic deopts on a non-int operand.
    // The callee may not have been compiled yet: `entry` compiles it lazily against this VM's
    // module. A refusal (ineligible) bails the caller; the interpreter then enters the callee's
    // frame at `ip == 0` and compiles it on a later attempt.
    let Some(ptr) = vm.jit.as_mut().and_then(|j| j.entry(callee_pid)) else {
        return BAIL_BASE;
    };
    let effects = vm
        .jit
        .as_ref()
        .map_or_else(Effects::default, |j| j.effects(callee_pid));
    // A callee that prints is never run in this virtual frame: if it deopted, the interpreter would
    // replay that output when it re-runs the call. Refusing here makes the interpreter perform the
    // call, so the callee gets its own frame and resumes at its failing op. `fib`/`is_prime` print
    // nothing, and a safe callee that calls a printing one deopts before that call runs.
    // `prints` covers replayed output; `mutates_heap` covers a replayed field write (and any
    // future heap mutation arm must set it). Both are refused for the same reason: a deopt here
    // sends the interpreter back to the caller's `Call`, which runs the callee again.
    if effects.prints || effects.mutates_heap {
        return BAIL_BASE;
    }
    // A compiled direct call is a host Rust frame. Deep plain recursion relies on the interpreter's
    // call flattening (heap frames) to run on a small host stack, so past the cap the interpreter
    // takes the call: its own frame, and every deeper call, costs no host stack.
    if vm.jit_nest >= JIT_MAX_NEST {
        return BAIL_BASE;
    }
    // The interpreter charges one reduction unit per dispatched op and the dispatcher yields when
    // the budget hits zero. A compiled call chain has no back-edge and dispatches nothing, so a
    // loop-free recursion would never pay the budget and would never relinquish its runner: at one
    // runner, a sibling that was queued (an `Executor` job) or woken (a timer) would wait for the
    // recursion to return, and its `os.exit` or heap-cap halt would land after the work it should
    // have stopped. Charge the call here, and at zero deopt at this `Call`: the interpreter's next
    // dispatch sees `reds == 0` and takes the same yield path an interpreted call chain takes.
    //
    // Only at ONE runner: with more, an idle worker picks the queued or woken work up directly
    // (`notify_woken`'s `wake_idle`), so a yield here is pure overhead — measured on `fib`, charging
    // unconditionally cost 2.77×→1.56× because every budget slice ended in a handover.
    // Only where the dispatcher maintains a budget at all: a `Vm` with no M:N sched (`mn` is `None`)
    // never charges `reds` and never refills it, so treating its permanent 0 as an exhausted budget
    // would disable every compiled direct call there forever.
    if vm.jit_one_runner && vm.mn.is_some() {
        if vm.reds == 0 {
            return BAIL_BASE;
        }
        vm.reds -= 1;
    }
    // Charge and bound the call through the interpreter's own entry guard: it bumps
    // `call_depth`, reads the run-wide halt (`os.exit`, `--max-heap`, a deadlock verdict) and
    // raises the one depth error. A refused entry bails to the interpreter, which re-runs the
    // proto and raises the same fault at the same point.
    let span = vm.frames.last().map_or(Span::RUNTIME, |f| f.call_span);
    if vm.frame_depth_guard(true, span).is_err() {
        return BAIL_BASE;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    let n_slots = vm.program.protos[callee_pid].n_slots;
    while vm.stack.len() < at + n_slots {
        vm.stack.push(Value::nil());
    }
    // The callee's slots are the argument values themselves, so a callee that writes a parameter
    // would leave the mutated value where the interpreter re-reads the arguments on a deopt. Copy
    // the values aside (the root walker roots this buffer) and put them back at `at..at + argc`.
    let saved = if effects.writes_param {
        let mark = vm.jit_saved_args.len();
        for i in 0..argc {
            let v = vm.stack[at + i];
            vm.jit_saved_args.push(v);
        }
        Some(mark)
    } else {
        None
    };
    // SAFETY: `ptr` is a finalised function of `vm.jit`'s module with this exact signature.
    let f: extern "C" fn(*mut Vm, u64, u64, u64, u64) -> u64 = unsafe { mem::transmute(ptr) };
    vm.jit_nest += 1;
    let status = f(vm as *mut Vm, at as u64, argc as u64, 0, home.0 as u64);
    vm.jit_nest -= 1;
    vm.call_depth -= 1;
    if let Some(mark) = saved {
        if status >= BAIL_BASE {
            for i in 0..argc {
                vm.stack[at + i] = vm.jit_saved_args[mark + i];
            }
        }
        vm.jit_saved_args.truncate(mark);
    }
    if status == OK
        && let Some(result) = vm.stack.pop()
    {
        vm.stack.truncate(callee_idx);
        vm.stack.push(result);
    } else if status >= BAIL_BASE {
        // The callee deopted at its own op. Its slots and operand stack are discarded; the
        // caller deopts at the `Call` op and the interpreter redoes the call.
        vm.stack.truncate(at + argc);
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
