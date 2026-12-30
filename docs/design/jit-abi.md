# The JIT ABI (revision 8)

**Status: frozen 2026-12-05 (DEC-301); revision 2 adds the `CallProto` opcode (2026-12-09); revision 3 puts most floats in the value word (2026-12-25), fixes the layout of `Obj` and `Fields` and keeps a small enum payload in the object (2026-12-26); revision 4 fixes the entry block and the index of a map or set (2026-12-26); revision 5 has `IterInit` and `IterNext` in place of the seven old `for` opcodes, and an `Obj::Iter` that reads its collection (2026-12-26); revision 6 gives the payload of a list three layouts (2026-12-30); revision 7 makes the operand of `ConstStr` a number in the program's literal table (2026-12-30); revision 8 fixes the layout of a string (2026-12-30).**
This document is the contract between the bytecode compiler, the interpreter, and any JIT.
Revision 1 froze four surfaces:

1. the opcode set and the operand-stack invariant of every op;
2. the `Value` and `Obj` layouts, their tags, and what crosses a task;
3. the calling convention (`Proto`, frames, slot allocation, witnesses, defaults, variadics);
4. the GC safepoint and root contract.

It is an **ABI** freeze, not a language freeze. Language surface may still grow while it compiles to the same opcode
set. The one hard rule is: **a new opcode ships with its JIT arm and a parity cell in the same change** (§10). The JIT
is the CLI's default engine since 2026-12-08: the parity gate is green (`tests/chz` and the CPython differential
corpus, default worker count and `CHEZZI_THREADS=2`, DEC-301). `CHEZZI_JIT=0` runs the interpreter on the default
build, `--no-default-features` builds it alone. The interpreter stays the reference; the CPython differential stays
the semantic oracle.

The ABI is **bytecode-level**. A JIT's machine calling convention, register allocation, stack maps and generated-code
layout are its own. What it may not change is any fact here: a compiled function reads and writes the same operand
stack, frames, `Value`, `Obj` and safepoints as `Vm::step`.

## 1. The execution model

A `Program` (`src/base/op.rs`) is immutable once built: `protos`, `proto_home`, the dense
`struct_names`/`structs` and `variants`/`variants_by_id` tables, `methods` (`MethodTable`),
`enum_methods`, `native_methods`, `protocol_defaults`, the `hooks_struct`/`hooks_enum` bits,
`providers`, `task_entry`, `cffi_defs`, the IC site counts and the print defaults.

A `Proto` holds `code: Vec<Op>`, a parallel `lines: Vec<Span>`, `arity`, `min_arity`, `n_slots`, and
`is_generator`/`is_test`. Instructions are typed Rust values, not packed bytes. A jump target is an
**absolute index** into `Proto::code`. There is no separate constant pool: literals live in the op.

One `Vm` runs one task. It owns one operand stack (`Vec<Value>`) shared by every frame, a frame stack
(`Vec<CallFrame>`), the current frame's `base` (`Vm::cur_base`), the program pointer, the run's heap
handle, the module table, the pending task, the handler and defer stacks, and the scheduler context.

The operand stack has three regions, from the bottom:

```text
caller frames' slots … | current frame slots [base .. base+n_slots) | temporaries
```

`n_slots` is the high-water mark of the **local slots** (parameters, hidden witnesses, named locals,
hidden compiler temps). It is not the operand height: temporaries live above `base + n_slots`.

An instruction may change the temporaries, read or write its own slots in
`[base, base+n_slots)`, set `ip`, fault (`RuntimeError`), or park (`suspend`: leave the frame and
stack intact and rewind `ip` so the op re-runs on resume). Every op in §2 keeps its stack invariant
**relative to its own frame**; a frame may not read below its `base`.

`CallFrame` (`src/vm/mod.rs`) is `proto` (`ProtoId`), `ip` (next instruction), `base` (slot 0),
`home` (the module whose globals top-level names resolve against), `closure` (the backing
`Obj::Closure` for `GetCaptured`, or `None`), `counted` (counts toward `MAX_CALL_DEPTH`; module top
levels do not), `is_toplevel` (an unhandled `?` exits the program), `deferred` (this frame's `defer`
calls, LIFO, with their evaluated operands), `defer_markers`, `nursery_len` (`eager_scheds.len()` at
entry), `call_span`, `argc` (values actually arrived, before the `n_slots` nil-fill), and `ret`
(`RetAction`, what the return does with its value).

## 2. Opcodes and their operand-stack invariants

`[a, b] → [r]` means: pop `b`, then `a` (the right operand is on top), push `r`. `[v] → []` pops one
value. `[] → [v]` pushes one. `no change` leaves the operand stack untouched. A `fault` row never
falls through.

"May re-enter" means the op can run user Chezzi code (a hook, a method, a callback, a `str`/`eq`/
`compare` walk) and therefore can allocate, collect, park or fault. A JIT fast path for such an op is
an optimization of the runtime helper, never a second definition: on a guard miss it must call the
same helper (`Vm::arith`, `Vm::compare_op`, `Vm::eq_operator`, `Vm::do_method_call`, …).

"Park/rewind" means the op can return to the scheduler with the frame intact and `ip` rewound; it
re-runs on resume. `ic` fields are **not** ABI state: they are dense per-`Vm` inline-cache ids
(`0..field_ic_sites` / `0..method_ic_sites`; `NO_IC = u32::MAX` means none). A JIT may keep its own
guards, but a miss must resolve through the same table.

### 2.1 Literals and stack

| opcode | stack | contract |
|---|---|---|
| `ConstInt(n)`, `ConstFloat(x)`, `ConstStr(n)`, `ConstBytes(b)` | `[] → [v]` | int: inline ±2^62, else `Obj::BigInt`; float: inline when it fits (§5), else an `Obj::FloatBox`; str: the text `Program::literals[n]`, one object per run (equal texts have one number, and a text of one ASCII character is that character's shared string; but each raised `!"text"` has its own number and string); bytes: a fresh `Obj::Bytes`, not interned |
| `True`, `False`, `Nil` | `[] → [immediate]` | |
| `Pop` | `[v] → []` | |
| `Assert{has_msg,cmp}` | `fault` | failing path only; pops `msg` if `has_msg`, then the two compared values if `cmp`; always faults |
| `LoadBuiltin(b)` | `[] → [fn]` | an `Obj::Builtin` value |

### 2.2 Variables

| opcode | stack | contract |
|---|---|---|
| `GetLocal(i)` | `[] → [slot i]` | reads `base+i` |
| `SetLocal(i)` | `[v] → []` | writes `base+i` |
| `GetGlobalSlot(i)` | `[] → [global]` | the current frame's home module, slot `i`; a `UNINIT` marker faults |
| `DefineGlobalSlot(i)`, `SetGlobalSlot(i)` | `[v] → []` | top-level declare or assign |
| `GetCaptured(i)` | `[] → [v]` | the closure's positional capture `i`; cold home fallback |

### 2.3 Arithmetic, comparison and logic

| opcode | stack | contract |
|---|---|---|
| `Add`, `Sub`, `Mul`, `Div`, `Mod` | `[a, b] → [r]` | may re-enter an operator hook; int overflow/zero divisor fault |
| `Neg` | `[a] → [r]` | may re-enter a `neg` hook |
| `Not` | `[a] → [bool]` | requires a bool |
| `Lt`, `LtEq`, `Gt`, `GtEq` | `[a, b] → [bool]` | may re-enter a `compare` hook |
| `Eq`, `NotEq` | `[a, b] → [bool]` | may re-enter an `eq` hook |
| `BitAnd`, `BitOr`, `BitXor`, `Shl`, `Shr` | `[a, b] → [r]` | int only; a shift outside `0..64` faults |
| `Contains` | `[x, container] → [bool]` | list/set element, map key, str substring; may re-enter `eq` |
| `AsBool`, `AsInt` | `[v] → [v]` | require a bool / an integral value; no conversion |

A struct/enum `add`/`neg`/`eq`/`compare` hook runs as a frame. A JIT that inlines the int/float path
must fall back to the helper for every other tag.

### 2.4 Superinstructions

| opcode | stack | contract |
|---|---|---|
| `BinLocalLocal{a,b,kind}` | `[] → [r]` | `local[a] <kind> local[b]`; int fast path, else the exact unfused helper |
| `BinLocalConst{slot,val,kind}` | `[] → [r]` | `local[slot] <kind> val`; a wide `val` boxes |
| `IncLocal{slot,delta}` | `no change` | in-place `local[slot] += delta` |

A superinstruction is a fused window, not a new semantic: `BinLocalLocal`/`BinLocalConst` fall back
to the exact `arith`/`compare_op` sequence they replaced, so hooks, parking and errors are identical.
`IncLocal`'s non-int fallback also calls `arith`, but synchronously (`flat = false`, because the
result is stored back in place); its reachable non-int cases are a boxed big-int and an error, where
the answer and the fault are the same. A JIT fast path must reproduce the helper's result and faults.

### 2.5 Control flow

| opcode | stack | contract |
|---|---|---|
| `Jump(t)` | `no change` | `t` is absolute; a backward jump is a loop back-edge (safepoint and cancel checkpoint) |
| `JumpIfFalse(t)` | `[bool] → []` | |
| `JumpIfFalseKeep(t)`, `JumpIfTrueKeep(t)` | `[bool] → [bool]` | `and`/`or` short-circuit; leaves the bool |

The interpreter stores `ip` pre-incremented before dispatch; a jump writes the absolute target; a
park rewinds to the op.

### 2.6 Panic recovery

| opcode | stack | contract |
|---|---|---|
| `PushHandler(t)` | `no change` | installs a handler over the following region; on a fault the VM truncates to `stack_len`, pushes `Err(message)` (the message is a stamped `str`), jumps to `t` |
| `PopHandler` | `no change` | removes the innermost handler |

A handler records the operand-stack length, frame length, call depth, defer length, defer-marker
length and nursery length at installation, so the catch restores all of them.

### 2.7 Calls and returns

| opcode | stack | contract |
|---|---|---|
| `Call(argc)` | `[callee, arg0..argN] → [result]` | the callee is dropped from under the args; the args become the callee's slots |
| `CallMethod{method,argc,ic}`, `CallHook{hook,method,argc,ic}` | `[recv, arg0..argN] → [result]` | a proto/`self` row binds slot 0 to the receiver; a module member or a fn-typed field drops the receiver and is a plain call with slot 0 = `arg0` |
| `CallStatic{type_key,method,argc}` | `[arg0..argN] → [result]` | no receiver; the type is named in the op |
| `CallStaticDyn{method,argc}` | `[arg0..argN, witness] → [result]` | pops the `<type key>\u{1}<method>` witness on top |
| `CallBuiltin(b,argc)`, `CallNativeStatic(which,argc)` | `[arg0..argN] → [result]` | |
| `CallPrint(argc)` | `[arg0..argN] → [nil]` | joins with `Program.print_defaults` |
| `CallPrintSep{argc}` | `[arg0..argN, sep, end] → [nil]` | |
| `Return` | `[v] → caller [v]` | runs the frame's `defer`s LIFO, truncates to `base`, pushes `v`, applies `RetAction` |
| `Yield` | `[v] → [Some(v)]` at the driver | generator body only; saves the frame and stack |
| `DeferCall(argc)`, `DeferMethod{method,argc,ic}` | `[callee/recv, arg0..argN] → []` | records the call on the current frame; arguments are evaluated now |
| `EnterDeferScope`, `LeaveDeferScope`, `DrainHandlerDefers` | `no change` | lexical defer scope, recover-boundary drain |
| `Drain(Call)` | `[callee/recv, arg0..argN] → [result]` | the trampoline loads the record's callee and args, then runs it like `Call`/`CallMethod` |
| `Drain(Next)` | `no change` | truncates to the trampoline base and drops the finished record |
| `Try` | `[carrier] → [ok]` | `Ok`/`Some` pushes its payload; `Err`/`None` propagates (a return-like unwind) |
| `JsonDecode(desc)` | `[Result[Json]] → [Result[T]]` | may run field default thunks and `Schema` types' `read`, each in a frame |
| `Json(op)` | `[v] → [result]`; `Encode`: `[v, fill] → [str]` | the runtime half of `json.parse`, `stringify`, `escape` and `encode` (`JsonOp`); `Encode` of a value with a `Schema` type inside ends as a call of `fill` |
| `ErrorOrigin` | `[recv] → [Location?]` | `Error.origin`'s runtime seam |

An *interpreted* call does not recurse the host Rust stack on the normal path: it installs a frame and
the dispatch loop executes it. A native call, a hook, a HOF callback and a `defer` drain re-enter
through Rust; a wait there parks the fiber. A compiled direct call is a host frame (§10's nest cap).

### 2.8 Construction

| opcode | stack | contract |
|---|---|---|
| `NewList(n)`, `NewTuple(n)`, `NewSet(n)` | `[v × n] → [collection]` | tuple `n ≥ 2`; set dedupes, insertion order kept |
| `NewMap(n)` | `[k0, v0 … k(n-1), v(n-1)] → [map]` | last key wins; struct/enum keys are snapshotted |
| `NewStruct(name,argc)` | `[v × argc] → [struct]` | positional fields; stamps `tid` |
| `NewEnum{variant,variant_id,argc,origin}` | `[v × argc] → [enum]` | stamps `variant_id`; `origin` says how an `Err`'s payload records the span: not at all, in place, or on a copy when it is a shared `str` |
| `NewCell` | `[v] → [cell]` | `Obj::Cell(v)` |
| `CellLoad` / `CellStore` | `[cell] → [v]` / `[v, cell] → []` | `CellStore`'s handle is on top, the value below |
| `MakeFunc(proto)`, `MakeFuncIn(id)`, `MakeMethodFunc{type_key,method}`, `MakeCffi(id)` | `[] → [fn]` | a `Func` homed in the current module, a cross-module default provider, a method value, or a `dlopen`ed FFI symbol |
| `JumpIfProvided(slot,t)` | `no change` | `if frame.argc > slot { ip = t }`; the only callee-side default branch |
| `MakeClosure(proto,entries)` | `[] → [closure]` | snapshots each `CapEntry` positionally; captures the current home |

### 2.9 Access

| opcode | stack | contract |
|---|---|---|
| `GetField{name,ic}` | `[obj] → [field]` | struct field, tuple `.N`, or a native-handle read |
| `GetIndex` | `[obj, index] → [value]` | the index is a `Value`: a list/str arm requires an int, a map accepts str/bool keys |
| `SliceRange` | `[obj, range] → [slice]` | a `Range` slice; may re-enter a `slice` hook |
| `SetField{name,ic}` | `[obj, value] → []` | field write through `Heap::write`, or a direct store (§10) |
| `SetIndex` | `[obj, index, value] → []` | element write |
| `Dup` / `Dup2` | `[a] → [a, a]` / `[a, b] → [a, b, a, b]` | compound assignment |

### 2.10 Strings

| opcode | stack | contract |
|---|---|---|
| `ToStr` | `[v] → [str]` | may run a `str` hook |
| `ToStrFmt(spec)` | `[v]`, `[v, width]`, `[v, precision]`, or `[v, width, precision] → [str]` | the nested fields follow the value in expression order (width first) and are popped before it |
| `BuildStr(n)` | `[str × n] → [str]` | concatenates an interpolation's parts |

### 2.11 Iteration helpers

| opcode | stack | contract |
|---|---|---|
| `IterInit` | `[v] → [iterator]` | a new cursor for a collection or a channel; a cursor, a generator and a value with a `next` hook pass through; an `iter` hook runs once, as a frame; any other value faults |
| `IterNext{slot,exit,next}` | `[] → [item]`, or `[]` and a jump to `exit` | one step of the iterator in `slot`, with no `Option` for a cursor. A cursor over a channel receives: it parks on an empty open channel and the op runs again. A generator and a `next` hook (method id `next`) run as a frame (`RetAction::ForStep`) |
| `ChanRecvOrClosed` | `[chan] → [Option[T]]` | only in the step trampoline (`step_proto`); `None` when closed-and-drained; park/rewind on an empty open channel |

### 2.12 Match

| opcode | stack | contract |
|---|---|---|
| `EnsureEnum(slot)` | `no change` | the scrutinee in `slot` must be an enum, else "cannot match on …" |
| `MatchArm{scrut,variant,variant_id,enum_name,nbind,bind_start,next}` | `no change` | on a variant-id match, binds `nbind` payload values into `bind_start..` and falls through; else jumps to `next` |
| `MatchNoArm(slot)` | `fault` | no arm matched |

`variant_id` is the primary dispatch key (`VID_OK=0`, `VID_ERR=1`, `VID_SOME=2`,
`VID_NONE_VARIANT=3`; user variants from `4`). `enum_name` is the scrutinee-driven fallback key.

### 2.13 Concurrency

| opcode | stack | contract |
|---|---|---|
| `EnterNursery`, `JoinNursery`, `ReclaimNursery` | `no change` | open a `parallel` scope; wait for every task (may park/collect; the first fault propagates); cancel one escaped level |
| `SpawnCall(argc,entry,where)`, `SpawnRecv(argc,entry,where)` | `[head, arg0..argN] → []` | start a task; values pass by handle |
| `SpawnBlock(proto,entries,where)` | `[] → []` | builds a zero-arg closure over the captured cells |
| `WaitPoll(meta)` | `[arm slots] → [recv result]` or `[]` | see below |
| `NewChannel(has_cap)` | `[] → [chan]` or `[cap] → [chan]` | `cap < 0` faults; `0` is a rendezvous channel |
| `NewShared`, `NewRwShared`, `NewAtomic` | `[v] → [handle]` | |
| `NewAtomicInt` | `[int] → [AtomicInt]` | |

`WaitPoll`'s arm slots are source order, arm 0 deepest; a recv arm is one slot (the channel), a send
arm two (channel then value). A ready recv arm pops every arm slot and pushes its `T!RecvError`
result; a ready send arm and an `else` target pop every arm slot and push nothing. With nothing
ready and no `else`, the op parks with the arm slots still on the stack and re-polls on resume.

## 3. Frozen operand types

`BinKind` — `Add`, `Sub`, `Mul`, `Div`, `Mod`, `Lt`, `LtEq`, `Gt`, `GtEq` (arith + ordered compare;
`Eq`/`NotEq` are excluded). `AssertCmp` — `Lt`, `LtEq`, `Gt`, `GtEq`, `Eq`, `NotEq` (the operator in
a failed assert). `SpawnWhere` — `Nursery` (a `parallel` joins it) or `Daemon` (nothing joins it).
`DrainStep` — `Call` or `Next`. `CapSrc` — `Slot(i)` or `Captured(parent_slot)`; `CapEntry { name,
src }`. `WaitMeta { n, arm_targets, else_target, is_send }`. `ProtoId = usize`; `MethodId` is the
method table's id. Sentinels: `NO_IC = u32::MAX`, `TID_NONE = u32::MAX`, `VID_NONE = u32::MAX`.

The `Op` enum has no declared discriminants (a Rust enum with typed operands). The freeze is the
**set** of variants and their stack effects, not a numeric encoding.

## 4. The calling convention

### 4.1 Slots and arguments

A call's argument values are pushed in source/plan order and are contiguous at the call. On entry the
frame's `base` is the first argument's slot:

- `Call`: `[callee, a0 … aN]`; the callee is dropped, the args shift down one, and `base` is the
  callee's old slot. Slot 0 is `a0`.
- `CallMethod` / `CallHook`: slot 0 is the receiver **only for a proto/`self` row**. A module
  member or a fn-typed field drops the receiver and is a plain call; slot 0 is the first argument.
- `CallStatic` / `CallStaticDyn`: no receiver; slot 0 is the first declared argument.

`argc` is `stack.len() - base` **before** the missing local slots are nil-filled; `finish_frame`
records it and `JumpIfProvided` reads it. The remaining slots up to `n_slots` are reserved with
`Value::nil()`, and `ip = 0`. The runtime arity check accepts `min_arity..=arity`; `arity` counts the
declared parameters **plus** the hidden trailing witness parameters.

### 4.2 Defaults

Defaults are **callee-side**. For each trailing defaulted parameter `i`, the top of the compiled body
is `JumpIfProvided(i, after)`, the default expression, `SetLocal(i)`, `after:`. The jump is taken
when `argc > i`. A caller may omit only a trailing run of **callee-filled** defaults; a hole before a
supplied argument is a hard error (`the default for 'x' is filled by the callee and can only be
omitted from the END`). A provider/inline/literal default is not a hole: the call site fills it, so
the runtime always sees a positional prefix. The default expression is evaluated in **module scope**
(the declaring module's globals), not in the callee's locals.
`min_arity` is the first defaulted slot when every fill was emitted; it stays `arity` when short
entry would misplace a value — a proto with hidden trailing witnesses, or a variadic whose pack the
callee cannot reconstruct.

A default declared in another module is served by `Op::MakeFuncIn` (the provider table) or, when the
definer is already in the caller's import closure, by the ordinary global path. The runtime value is
the same either way.

### 4.3 Witnesses

A generic function or member whose body needs a type argument carries one hidden trailing parameter
per needed witness (`$w:T`), after every declared parameter. `arity` includes them; `Proto` has no
separate witness count. The caller emits the witness arguments last (`Call`, `CallMethod`,
`CallStatic`, `CallHook`, `CallStaticDyn`); the callee reads them through `GetLocal` at their slot.
A witness value is always the `<type key>\u{1}<method>` pair (a `str`), even for an instance call;
`CallStaticDyn` is the consumer that splits it into type key and method.

- A defaulted slot is never short-entered when the proto carries a witness; `min_arity == arity`.
- A nested `fn`, closure, `spawn` block or `defer` block reaches the enclosing witness through a
  positional capture (`GetCaptured`), not a second hidden parameter.
- A type parameter of an enclosing **type** has no witness; only a function or member parameter does.

### 4.4 Variadics and keyword arguments

A variadic parameter is **one slot** holding a `List`: the call site packs the surplus arguments
(`ArgFill::Pack`) and pushes the list; the callee never reconstructs the pack. Trailing defaulted
parameters after the pack still fill in the prologue `min_arity` allows.

Keyword arguments have no runtime representation. The checker's call plan lowers
`positional ++ named` into declaration slot order (`Arg`), a `Pack`, or a default fill (`Provider`,
`Inline`, `Literal`); the runtime call stays positional. A trailing run the callee fills is absent
from the plan.

### 4.5 Return

`Return` runs the frame's registered `defer`s LIFO (a defer fault wins over the return value), then
`return_finish` pops the value, pops the frame and decrements the call depth if `counted`, truncates
the operand stack to `frame.base`, sets the new `cur_base`, pushes the value, reclaims any escaped
nursery and pops the frame's `recover` handlers. `RetAction` then applies: `Push`, `Discard`,
`ToBool`, `EqBool`, `CmpOp`, `StringifyWalk`, `Hof`, `Drain`, `Sort`, `MinMax`, `Box`, `Gen`,
`EqWalk`, `CmpWalk`, `JsonDefault`, `JsonRead`. A JIT must produce the same `RetAction` outcome; it never bypasses
this path.

### 4.6 Eligibility

Each op has one class (`op_class`, `src/vm/jit_ops.rs`, an exhaustive `match`). **Native**: lowered; it may still deopt on an operand it does not take. **Interpreted**: a planned exit; the interpreter runs this one op, then the frame goes back into compiled code. **Refused**: keeps the whole proto interpreted; only `Yield`, because a generator's frame leaves and comes back by value. A backward conditional jump also refuses the proto: the compiler patches each one forward, so a resume at a backward one would land on its target with the condition already popped.

`resume_points` gives, per compiled proto, where an interpreted frame goes back in: the block that starts after an interpreted op, past further interpreted ops. When such an op jumps forward over that block (a match arm that does not match), the point moves to the jump's target. At a block start every operand is on `vm.stack`, so an entry there is always valid.

A body with a `defer` or a `parallel` block returns through the interpreter: the compiled return (`return_finish`) does not run them. A body that reads its own `CallFrame`, or that a direct call would leave at an interpreted op, is never direct-called (`needs_frame`); the interpreter makes the call, and the callee runs compiled in its own frame.

A proto is compiled only when it is **hot**. Each function entry and each interpreted loop back-edge adds one to its counter (`src/vm/jit_heat.rs`); the counters are the run's, so many short tasks heat one proto together. The threshold grows with the size of the body, because the cost of a compile does. Until then the interpreter runs the proto, and a compiled caller deopts at a call to it.

The interpreter enters compiled code at `ip == 0` and at `CallFrame::jit_resume`. A backward jump in a compiled (or now hot) proto sets it to the loop header, so a loop that deopted, or that became hot while it ran, goes on compiled at its next iteration. A reduction yield sets it to the parked `ip`. It is a field of the frame, so a callee entry or another fiber on the same `Vm` does not lose it.

## 5. `Value` layout

`Value` (`src/vm/value.rs`) is exactly one aligned 8-byte word (`size_of::<Value>() == 8`,
`align_of::<Value>() == 8`), so a racy slot read/write never tears.

```text
bit0 = 1                  → Int   : (n << 1) | 1; recover (v as i64) >> 1; inline ±2^62
bit0 = 0, low 3 bits =
  000                     → Obj   : (gcref as u64) << 3
  x10                     → Float : rotl(bits, 3) with its low two bits replaced by 0b10
  100                     → bits 3-5 say what:
                            0b000_100 → NIL
                            0b001_100 → FALSE
                            0b010_100 → TRUE
                            0b011_100 → UNINIT (a not-yet-run top-level `let`; bits 6.. carry its line)
                            0b100_100 → boxed Float (bits 6.. carry the `Obj::FloatBox` handle)
```

- The inline `Int` range is `INT_MIN_INLINE = -(1 << 62)` through `INT_MAX_INLINE = (1 << 62) - 1`. Outside it: an `Obj::BigInt`.
- A `float` is inline when bits 60-62 of the double are 011 or 100: a magnitude from about 1.73e-77 to 2.31e77
  (`Value::float_inline`, Ruby's "flonum"). `+0.0` has the word `0x8000000000000002`, so the one double that would
  encode to it (`0x3000000000000000`) is boxed, as are NaN, both infinities, `-0.0` and every other magnitude
  (`Obj::FloatBox`). Decode: `0.0` for that one word, else `rotr((2 - (w >> 63)) | (w & !3), 3)`.
- Canonical representation: a given i64 or f64 is inline iff it fits, boxed otherwise — never both. An inline `Int(n)`
  and a boxed `BigInt(n)` are never value-equal; `0.0` (inline) and `-0.0` (boxed) are. A NaN's word is an identity,
  so one stored `nan` is found by `in`.
- `UNINIT` is a module-slot marker only. `GetGlobalSlot` and the `GetCaptured` home fallback fault on it.
- `GcRef` is a `u32` slot index into the run's one heap. `Value::obj(r)` stores `r << 3`; `as_gcref()` recovers it for
  an Obj only, `boxed_float_ref()` for a boxed float. `child_gcref()` (GC tracing) answers for both.
- The derived `PartialEq` compares the **raw word**. It is not the language `==`: two independently boxed equal floats
  have different words. Language equality is `Vm::values_equal_guarded`.
- `Value::view()` classifies inline Int, inline Float, Bool, Nil, or `Obj(gcref)`; a boxed float and a big-int both
  surface as `Obj`, and the concrete kind is resolved through the heap.

## 6. `Obj` layout

`Obj` (`src/vm/heap.rs`) is the reference half of the value space. `size_of::<Obj>() == 40` today,
pinned by a unit test; the design cap is 64 bytes. A variant whose payload would exceed the cap is
boxed (`Box<ModuleData>`, `Box<GeneratorCore>`).

| variant | payload | GC edges | identity |
|---|---|---|---|
| `Str(ChzStr)` | string | none (leaf) | content |
| `Bytes(Box<[u8]>)` | immutable bytes | none (leaf) | content |
| `ByteArray(RVec<u8>)` | mutable bytes | none (leaf) | content |
| `BigInt(i64)` | a boxed wide int | none (leaf) | content |
| `FloatBox(f64)` | a float that does not fit inline | none (leaf) | content |
| `Iter { src, pos, last, limit }` | a cursor over a collection or channel (`src/vm/cursor.rs`) | `src` | slot |
| `List(Items)` | growable list, in one of three layouts (below) | elements; none when packed | content |
| `Tuple(Vec<Value>)` | fixed tuple | elements | content |
| `Map(MapData)` | insertion-ordered map | keys and values | content |
| `Set(SetData)` | insertion-ordered set | elements | content |
| `Struct { tid, fields }` | positional fields | field values | content |
| `Enum { variant_id, payload }` | variant payload, a `Fields` | payload values | content |
| `Cell(RCell<Value>)` | a boxed local | inner value | slot |
| `Func { proto, home }` | a named fn + home | `home` | slot |
| `Closure { proto, captured, home }` | a closure | `captured` + `home` | slot |
| `Module(Box<ModuleData>)` | a namespace | global slots | slot |
| `Native { name, func, kind, defaults }` | a Rust fn | none (leaf) | slot |
| `Builtin(Builtin)` | a universe fn by id | none (leaf) | content (by name) |
| `Cffi(Arc<Cffi>)` | an FFI symbol | none (leaf) | slot |
| `Ptr(usize)` | a raw C pointer | none (leaf) | core (address) |
| `Channel(Arc<ChannelCore>)` | a mailbox handle | queue values | core |
| `Shared(Arc<SharedCore>)` | a cross-task box | boxed value | core |
| `RwShared(Arc<RwSharedCore>)` | a read/write box | boxed value | core |
| `Atomic(Arc<AtomicCore>)` | an atomic box | boxed value | core |
| `AtomicInt(Arc<AtomicIntCore>)` | a lock-free int | none | core |
| `Fd` | an open file, a socket, a pipe or a child process | none (leaf) | core |
| `Generator(Box<GeneratorCore>)` | a suspended body | `home`, `closure`, pending start args, parked frames/stack | slot |

"Content" means structural equality (`Vm::values_equal_guarded`); "core" means two slots wrapping the same
outside-heap core are the same value (`Identity::Core(CoreKey)`); "slot" means equal only to its own heap slot
(`Identity::Slot`). The classification is exhaustive with no `_` arm: a new variant must choose one before the crate
builds.

`Obj::Struct.fields` is a `Fields`: at most 3 fields inline (three `RCell<Value>`, 24 B, inside the `Obj` slot), more
in a fixed-length `RVec<Value>` spill. Fields are fixed at construction and never grow; a write is one atomic slot
store. An enum's `payload` is a `Fields` too. `tid` is the dense struct type id (`TID_NONE` for an unregistered type).
`Obj::Enum.variant_id` is the dense variant id (`VID_NONE` for an unregistered variant). Both are pure-int dispatch
keys — the JIT's field and variant guards read them. `Obj::Closure.captured` is positional: `captured[slot]` is what
`GetCaptured(slot)` reads; `capture_names` on the proto is cold-path metadata only.

**Fixed layout.** `Obj` and `Fields` are `#[repr(u8)]`: a tag byte first, then each variant's data at fixed offsets.
`ObjLayout::probe` (`src/vm/jit_layout.rs`) measures the tags and offsets from real values, once per run. A swept slot
has its own tag, so a tag test rejects it.
A map or a set is a `Table` (`src/vm/map_data.rs`, whose module doc describes the entry block and the index); a change
to either layout is a revision of this ABI. `TableLayout` holds the offsets. **A string.** A `ChzStr` (`src/vm/chzstr.rs`) keeps its hash + 1 in one word, 0 when it is not computed, and its text in three words, at the same offsets for every length (`StrLayout`). A text of at most 22 bytes is in those words, with zeros after it, so two such strings are equal exactly when the words are; a longer text is a box, and two boxes never have the same words. **A list's block.** An `Items` (`src/vm/items.rs`, the one owner of the layouts) is one pointer to a block, never null: an empty list with no block of its own points to one shared block. The top two bits of the header's `cap` word say what the block holds: words (0, one `Value` per item from byte 16, their number in the header's `len`), bytes (1, `bool`: the count at byte 16, then one byte per item from byte 32) or units (2, `()`: the count at byte 16). Byte 24 of a packed block holds its side table: null, or a word block with one slot per item. A set by index of a value that does not fit puts it there, so a set never moves the list and never touches another item. A byte is 0 or 1 for a `bool`, and 2 when the value is in the table, which sends compiled code to the helper; in a unit block with a table every item is in the table. A packed block (1 or 2) keeps `len` at 0, so the bounds test of a word list rejects it, and compiled code reads the layout only after that test. A block never changes its layout: an op that adds or removes an item gives a list that must change a new block, as in a grow.

## 7. What crosses a task boundary

A Chezzi task shares the parent's values by handle, the Go rule. Nothing a task gets is a copy.

- A captured local is one cell the task and the parent share; a `spawn f(xs)` argument, a
  `spawn obj.m()` receiver and a job's captures are the parent's objects.
- A module global is the run's one copy. A module namespace is **not** a value:
  `spawn take(math)` is `module 'math' is not a value`, as Go rejects `go take(math)`.
- The concurrency handles (`Channel`, `Shared`, `RwShared`, `Atomic`, `AtomicInt`) and the I/O handle
  (`Fd`, under `File`, `Socket`, `Listener`, `UdpSocket` and `Child`) carry one core in an `Arc` outside every heap. The heap
  slot is the handle; copying the slot copies the handle, not the core.
- Every other value is an object of the run's **one** heap. A `GcRef` is a slot of that heap, valid
  in every task of the run and invalid across runs. Two `Value`s with the same `GcRef` are the same
  object.
- A live generator is an object like any other: a task that gets one drives the parent's generator.
  Two tasks driving one generator at once fault `generator already running`.
- Two tasks that write one value without a join, a `Channel` or a box race. The race is memory-safe
  (one heap, atomic slot stores, `RVec` retire lists): a wrong value, a missed map hit or an
  out-of-range task fault, never a host crash.

## 8. GC safepoints and the root contract

### 8.1 The cycle

The run has one heap, shared by every task. Collection is stop-the-world:

1. A task calls `Vm::gc_collect` when `heap.should_collect()` is true (object count, allocated bytes, or retired
   `RVec` bytes crossed the run-wide threshold).
2. `GcCoord` requests a stop. Every **attached** thread parks at its next safepoint (`gc_poll` hands in its roots); a
   **detached** thread is not waited for and must not touch the heap.
3. The requester sweeps the union of every attached context's roots, the roots every detached thread published when it
   detached (`gc_door.rs`), and the `RootRegistry`'s parked fibers.
4. The world restarts; a thread with a stale stop flag finds the stop ended.

`Heap::alloc` **never collects**. It charges the allocation and returns a slot; the next safepoint decides whether a
collection is due. `Heap::write` is the one write door for a reachable object and settles its byte charge at the next
safepoint. Only compiled code that replaces the word in an existing field, list slot or map value skips it (§10): the object
cannot grow, and there is no write barrier.

### 8.2 The roots

`RootView::walk` (`src/vm/root_registry.rs`) walks one execution context; `Vm::gc_roots` adds the
run's fn-value table and `collect_from` adds every parked `FiberCtx`. A live `Vm` roots:

- the whole operand stack (every frame's slots and every temporary);
- each frame's `home`, backing `closure`, and every `deferred` call's operands;
- a not-yet-started task's pending call arguments;
- the run's module namespace objects;
- the run's shared strings: its `str` literals (`Vm::literals`) and its ASCII characters;
- the run's fn-value table (`Vm::fn_values`).

A parked fiber's `FiberCtx` is walked through `RootRegistry`. A generator's home, backing closure,
pending start arguments and parked frames/stack are traced through `Obj::Generator`'s `gc_roots`;
its handlers hold no `GcRef`s. A `Shared`/`RwShared` value is not listed separately: the collector
reaches it through the box object that holds it, so a dropped box's value dies in the same collection
as the box.

### 8.3 The contract for compiled code

A compiled function **must** keep every live `Value` where the root walker can see it. A `Value` in a
machine register, a vector outside the frame, or a Rust local is invisible to the collector.

1. **Spill before a safepoint.** Before any poll, and before any call that can run user code or collect, every live
   value must be in the operand stack or a frame slot (`stack[0..]`, `base+i`, `frame.home`, `frame.closure`, a defer
   record). A compiled function's locals use the frame's `base+i` slots, exactly as `GetLocal`/`SetLocal` define them. A register may hold a second copy of a local's number (`src/vm/jit_plain.rs`): every write stores the slot too.
2. **Poll at bounded intervals.** The interpreter polls once per dispatched instruction. A compiled function must poll
   at every loop back-edge and at every call and return; a straight-line basic block may run to its end without one. A
   back-edge tests the cancel and stop flags, the GC counter and the budget inline, and calls `Vm::jit_back_edge` for
   the whole check when one is due, on every 1024th step and on an entry's first step (`src/vm/jit_poll.rs`).
3. **Check collection at the same safepoints.** At each poll, do the interpreter's `gc_stress || should_collect()`
   check (or call the shared combined helper). Collection remains invisible to a correct program; the poll interval
   only bounds stop latency and `--max-heap` overshoot.
4. **Allocate only through `Heap::alloc`**, which never collects. Any allocation site is safe; the next safepoint
   collects if due.
5. **Do not hold a heap borrow across a safepoint.** Never hold `&mut Obj` across a call, a poll, a user callback or a
   GC door; mutate through `Heap::write`'s `&self` methods, or replace one existing slot with a direct store (§8.1). A
   borrow of a container's elements is valid only until the next safepoint.
6. **Go through the GC door for a wait.** A blocking native publishes its roots and pins, detaches
   (`Vm::gc_blocking`), runs without the heap, and reattaches; it must not block while attached. A re-entry from the
   door reattaches for that span.
7. **Under `CHEZZI_GC_STRESS=1`, collect at every compiled safepoint** — the mode that exposes a missing root; a proto
   whose roots are wrong must fail it.
8. **Under a live `--max-heap` cap, the over-cap check runs after a collection.** A back-edge poll is what bounds the
   overshoot; a long compiled loop without one delays the abort.

A runtime helper called from compiled code is an ordinary `Vm` entry: it polls as the interpreter does, and the
compiled frame below it must already satisfy 1 and 5.

## 9. Faults, parks and unwinding

A fault is a `RuntimeError` (a message and a `Span`). The VM's fault funnel (1) runs the current frame's `defer`s LIFO (a defer fault replaces the original); (2) catches at the nearest `recover` handler whose `frame_len` is still live — truncate the operand stack to the handler's `stack_len`, push `Err(message)`, jump to the catch target; (3) otherwise pops frames (running their defers) until a frame with a handler, or the top level.

`?` (`Op::Try`) on `Err`/`None` pushes the carrier back and performs a return-like escape; a same-frame `recover` catches it as the recover's result.

A **park** is not a fault. The op leaves the frame and stack intact, sets its park marker (the scheduler's suspend flag for that wait kind), rewinds `ip`, and returns; on resume the op re-runs, so every park site must be idempotent up to its commit point. Compiled code never parks holding state.

The call-depth guard (`MAX_CALL_DEPTH`) runs at every counted frame entry, and a JIT that inlines a call must still charge it at the same point, so the infinite-recursion fault is identical.

## 10. The parity gate and growth

**Implementation status (Tasks 4–6 2026-12-06; direct slot access, second-gate Tasks 1–3a; wave 1b list methods, list `for` and string interpolation 2026-12-07; CLI default 2026-12-08; wave 2 maps, method calls and the call cache 2026-12-08; `CALL_YIELD` call-chain resume and `CallProto` 2026-12-09; pure method-body inlining 2026-12-09).** The optional `jit` feature (off by default in the `chezzi-vm` library; the `chezzi` CLI's default feature turns it on) lowers: mutable locals, constants (`ConstInt` and `ConstStr`, a load from the run's literal table that calls `host_const_str` only for an empty slot), `ConstFloat`, `Add`/`Sub`/`Mul`/`Div` and `Neg` (two inline ints or two inline floats, `src/vm/jit_float.rs`; a float result that does not fit is boxed by `host_make_float`, which never collects), `Mod` (ints), `Not`, `BitAnd`/`BitOr`/`BitXor`/`Shr`, ordered compares, `Eq`/`NotEq` (two inline ints or two inline floats natively; any other pair through the interpreter's compare, unless an `eq` hook could run), `AsBool`/`AsInt`, `Dup`/`Dup2`, forward/backward jumps and the two keep jumps of `and`/`or`, `JumpIfProvided` (a direct call may leave out trailing defaults: `Proto::accepts`), `GetGlobalSlot` and the two global writes, `GetCaptured`, `NewStruct`/`NewEnum`/`NewTuple`/`NewList`/`NewMap`/`GetField`/`SetField`/`SetIndex`, `match` (`EnsureEnum`, `MatchArm`), `Try` (an `Ok` or a `Some`; any other value deopts at the op), a `for` (`IterInit`, `IterNext`), string interpolation (`ToStr`, `BuildStr`), any `CallMethod`/`CallHook` site (user methods, protocol-dispatched methods and a narrow builtin seam), `Call`, `CallProto` (a bare module `fn` the checker resolved statically: the proto id rides in the op, so there is no callee value to load and no per-site cache to validate; the home module comes from a dense `pid → home` table, and an ineligible callee bails to the interpreter), `CallPrint`/`Pop`, `Return`; any other op is run by the interpreter and the frame goes back into compiled code (§4.6, 2026-12-25).
A local read or write is a native load or store through `&mut stack[base]`, re-derived after any push that can grow the buffer; a straight-line span keeps its operands in SSA until its safepoint or deopt (still the one operand stack the GC walks, §8.3). Arguments, locals and returns carry any `Value` word (the prologue has no int gate; arithmetic deopts on a boxed number and on an int with a float). `NewStruct`, and a field access that the direct path below does not take, is a helper that takes its operands as words (a field write never round-trips through `vm.stack`) and calls the interpreter's one implementation (`get_field_value`/`set_field_value`/`new_struct`); the struct inline cache is that implementation's, and a helper failure (a bad field write, a constructor fault) deopts so the interpreter raises the identical fault at its own span. A map lowers the same way: `NewMap`/`SetIndex`/map `GetIndex` are helper arms over `Vm::new_map`, `Vm::set_index` and `Vm::get_index`, with every operand synced to `vm.stack` first (a map write allocates and a read may probe, so the operands are GC roots; a deopted literal allocates a fresh map again, which is harmless); a struct/enum receiver or key — whose `hash`/`eq`/index hook is user code — deopts **before** the hook runs, and a fault restores the entry stack so the interpreter raises the identical error. `Contains` lowers like an index read: a plain needle (`Vm::is_plain_key`: a scalar, `str`, `bytes`, or a tuple of up to 16 of them) in a list, str, map or set runs `Vm::op_contains`, and any other pair deopts before a hook runs. `CallMethod`/`CallHook` is general: the helper resolves the receiver through the one method table (`Vm::method_entry`, the arm `do_method_call` falls back to) and runs a user body through `run_compiled` unless it needs its own `CallFrame` (§4.6). A body that prints or changes data runs there too (2026-12-25): a deopt keeps its frame, so no output or write replays. Builtins keep the narrow `jit_native_method` seam (`List.push`/`List.len`, `Str.len`/`Str.join`, `len` of `bytes` and `bytearray`, and `len`, `contains`, `insert`, `remove` of `Map` and `Set` and `Map.get` with a plain key, 2026-12-26; any other native deopts). A written `.next()` call lowers to a plain deopt: the interpreter makes the call. Every other site keeps the `host_method` path. `heap.try_get` validates a cached callee handle without assuming it is reachable. A `for` over a list steps by plain loads and stores on x86-64 (`lower_iter_next`, `src/vm/jit_access.rs`): the cursor's `pos` and `limit`, the list's length and the item. A cursor over another collection calls `host_iter_next`, which runs `Vm::cursor_step`. A generator, a `next` hook or a channel step, and an `iter` hook at `IterInit`, deopt: the interpreter runs that one op and the frame goes back into compiled code after it, or at the loop's exit (§4.6). The string helpers admit only a hook-free scalar render (`Vm::render_scalar`: int, float, bool, `None`, `str`, the same inline answer `str_walk` gives); `ToStr`/`BuildStr` deopt *before* rendering a value whose `str` hook would run user code, so a side-effecting hook never runs twice. `CHEZZI_JIT=0` runs the interpreter on the default build. `jit::tests` proves `fib`, every lowered op family (including a list push/len loop, a list `for`, interpolation, an int-key map loop, protocol-dispatched method calls and an alternating-callee call site), the mutable-local loop, `map`/`map_str`/`poly_method`/`loop`/`list`/`primes`/`str`/`struct` compiling, a struct loop with zero deopts, a map miss and a struct-method fault that deopt to the same fault, a printing method that prints once across a deopt, a rejected field write that deopts to the same fault, a mutated parameter and a print across a deopt, non-int (float/str/`None`/boxed-int) arguments, and the defer trampoline; `cargo test -p chezzi-vm` compiles the gate out, while the CLI's default `cargo test` runs it. **One module per run:** the Cranelift module and the authoritative eligibility/entry table live in a `SharedJit` that the root `Vm` makes and every worker clones (`Vm::spawn_worker`); compiled code takes `*mut Vm`, so one module serves every `Vm`, the table is written only under the shared mutex (the cold path), and each `Vm` caches entries in a plain `Vec`, so `entry` on the per-call path never locks. A spawn-heavy program therefore compiles and scans each proto once per run: 200k daemons at `CHEZZI_THREADS=1` (`chezzi test --max-heap=8000000`) run within ~1% of `CHEZZI_JIT=0` in release (old `ab02c8e7` JIT on 2.524±0.046 s, new JIT on 2.268±0.029 s, off 2.252±0.031 s; debug 5.71±0.22 s against 5.62±0.16 s), where the per-task module was 20% over in debug and 12% in release.
**Inlined bodies (2026-12-09 for methods, 2026-12-27 for functions and for branches; `src/vm/jit_inline.rs`).** A `CallProto`, and a plain `CallMethod` (never a `CallHook`), is lowered as its callee's body when `inline_body` takes the callee: no generator, a call with each parameter given, at most 24 reachable ops, no loop, no call, no op that can collect or that reads its frame. Forward jumps, locals, `EnsureEnum`, `MatchArm`, `SetField` and the ops that only fault (`MatchNoArm`, `Assert`) are allowed. Since 2026-12-29 so are a `Some`, `None`, `Ok` or `Err`, a constant text, `x[i]`, and `x.len()` when no struct or enum of the program has a `len` (such a receiver would leave at every call). `body_effect` lists the ops: a carrier with its right arity and a constant cannot fail, so they may follow a write (`self.n += 1`, then `return ?v`; `return ?self.n` reads after the write, and a read can fail). The slow case of `x[i]` and `x.len()` has a helper that takes words and does not collect (`host_body_index`, `host_body_len`); it can move `vm.stack`, so the slot base goes with the result. The walk takes each path of the body, and no path has an op that can fail after a write, so the whole call can run again. A method site needs at most four implementors, each with such a body, and a native, intrinsic or field row for the name keeps the site on `host_method`. **Where the values are.** The slots and the operands of an inlined body are SSA values, and jumps carry them as block parameters. `vm.stack` never holds them, so no op of a body may collect. An assignment to a parameter does not touch the argument. **A check that fails** leaves at the **call**, with the operands the call had. The interpreter runs the whole call, so the fault, its line and its stack trace (with the callee's name) are its own. **The checks of a call stay** (`inlined_call_checks`, `src/vm/jit_host.rs`): the one-runner budget, the run-wide halt, the depth limit, the GC and `--max-heap`. A function call tests them inline (`call_poll`, `src/vm/jit_poll.rs`) and calls `host_inline_call` when one may be due. A method call does them in `host_method_dispatch`, which also resolves the receiver and names the matched proto. `jit_nest` and `call_depth` do not change: there is no frame. The frame goes back into compiled code right after an inlined call that the interpreter made (`Lower::rejoin`): the operands below the call come off `vm.stack` again. A spent budget at an inlined function call also makes the interpreter run that one call.

**Known number types (2026-12-27; `src/vm/jit_facts.rs`, `src/vm/jit_plain.rs`).** In a proto with a loop, one forward pass finds the locals that hold an int, or a float, on every compiled path to a block. Their arithmetic, compares and branches have no tag test; overflow, range and zero-divisor tests stay. An entry in the middle of the body tests each such local that is read later, and hands the frame back at that op when one fails; a boxed number is unboxed, so a known int is any `i64`. Starts with the same facts share one such test. A function keeps at most `MAX_FACTS` facts: over it, the locals get theirs in the order of their reads in loops, while they fit. A type is claimed only where the program's types prove it: both operands are known, or a local is updated from itself (`t += x`). `x * 2` with an unknown `x` proves nothing, because it is a float for a float `x`. An int and a float that are both known give a native float; an ordered compare of the two deopts, for it is exact. **Direct access (2026-12-26, x86-64 only; `src/vm/jit_access.rs`).** `GetField`/`SetField`, `GetIndex`/`SetIndex` on a list, a `for` step over a list and `GetGlobalSlot` are plain loads and stores behind a test of the object's tag, then of the struct's type id (at most 4 types that declare the field name) or the list's bounds. A failed test calls the helper, the one implementation of every slow case and fault. A list's block pointer is loaded again at each access, so none is kept over a safepoint. An index that fails the bounds test of a word list is tried on a block of bytes before the helper is called (2026-12-30): a `List[bool]` is read, written with a `bool` and stepped inline, and a write of another type, or a read of an item that got one, goes to the helper. A `List[()]` uses the helper, except for `len()`. `MatchArm` compares the variant id with each id that `arm_matches` accepts, the interpreter's own test, and copies the payload into the arm's slots; a wrong bind count and a value that is no enum deopt. On another target the helpers stay and the interpreter runs `match`: Cranelift has no Release store. **An `int` or `str` key (`int` 2026-12-26, `str` 2026-12-30, x86-64 only; `src/vm/jit_map.rs`).** `m[k]`, `m[k] = v` on a key that is there, `x in c`, `contains` on a map or set, and `m.get` search the table inline (§6) when the key is an inline int or a string. A string gives the hash it keeps; `host_str_hash` computes it the first time. A stored key is the key when it is the same word, or a string with the same three text words. A key that is not there gives `False` for `in` and `contains`, and `None` for an `m.get` with a virtual result. The helper answers for every other key, for a key that is not there in the other ops, and for an entry with the same hash and another key, so also for a string over 22 bytes that is another object. A site that knows its key is an int emits no string part. So an insert, a growth, a fault and every `eq` keep one implementation. A probe takes at most one turn of the index, and a position is tested against the length of the entry block that was read first, so a race gives a wrong or a missed hit and no bad access. The value is read before the removed mark, so an entry removed before the read is a miss, and the mark before the stored key is followed, because a collection does not trace a removed key. A remove writes the mark and no other word. An `m.get` whose result is not read at once then calls the helper that builds an enum value. `xs.len()` of a list is a load too (2026-12-29), and it does not end its block. **Virtual objects (2026-12-28, x86-64 only; `src/vm/jit_virtual.rs`).** An enum, struct or tuple that is only read near where it is made has no heap object: its variant and fields are Cranelift variables. `virtual_objects` follows each object from the op that makes it (`NewEnum`, `NewStruct`, `NewTuple`, or a call whose result is stored or tried by the next op: an `m.get(k)`, or since 2026-12-29 an inlined call whose bodies each make a `T?`, or each a `T!`, as `read_at_once` says) through slots and operands. The object may be copied to another local, matched, tried, and have its fields read and written. It is a real object when any other op takes it, when a safepoint can run before its last read (§8.3: the collector does not see a register), when it is an operand at the end of a block, when a join can give a read another value, when it has more than 8 fields, a field with a C width, or an error's origin, and when it is alive over too many ops (`MAX_BUILT`: each op can have a way out that builds it, so the code would grow with both). A real one is always right, so the pass refuses when it is unsure. Three rules keep it unseen. A way out of compiled code first builds each object that is still read, once for all its names, so two names stay one object. The words for the helper go through one stack buffer per function: a buffer per way out made the native frame so big that a deep recursion ran out of stack. The interpreter does not enter compiled code at an op where one is live. After a call that the interpreter or a helper ran, the real result is taken apart into the variables (`Lower::rejoin`, `take_apart`); it can be any value, so one that is not one of the two variants leaves right after the call. An inlined body sets the variables at a `return` of a new carrier. An `!e` makes its object first, because that records the error's line on the payload, and then takes it apart. A test build puts an uninitialised word in the slot of a virtual object, so a read of the old word shows.

A **deopt** is not a restart. A failing lowering leaves the operand stack at that op's entry and
returns `BAIL_BASE | ip`; the interpreter runs that instruction with the slots the compiled code
already wrote, so a compiled loop can re-enter at its header (§4.6) after a deopt or a reduction `YIELD`, and a later
failure never replays an earlier side effect. A **direct call** has no interpreter frame: its `home` is a compiled-function parameter, and a deopt inside it (2026-12-25) turns it and every compiled caller into interpreter frames (`CALL_YIELD`, below): the interpreter runs the failing op in the callee's new frame, and no call runs again. A callee that needs its own `CallFrame` (`Effects::needs_frame`, §4.6) or is refused is never direct-called — the `Call` deopts before it runs. Each compiled `Op::Call` site carries a resolved-callee cache in its `Vm`'s `Jit` (the cached `(word, proto, home, entry, n_slots, effects)`); a hit skips the callee's heap walk, arity check, entry lookup and effects scan, while the depth, reduction and GC guards still run. The cached word is only a fast reject — a swept slot can be reused — so a hit re-reads the live object via `Heap::try_get` and requires the same `(proto, home)`; a stale match falls back to resolution. A loop back-edge charges its body's op count (the interpreter charges each op): the outermost frame `YIELD`s at the header, a nested frame **yields the whole chain in place** (`CALL_YIELD`, parked at the header — the jump's target, operands already synced), exactly like a spent call charge. With ONE runner a direct call is charged one reduction unit and at zero yields the same way: each frame on the way out materializes parked at its pending call (deepest at the `Call`, callers just past theirs), the dispatcher yields the fiber with slots and operand stack as the compiled code left them, and the deepest pending call re-enters
compiled code next slice; no completed subcall replays. A call chain has no back-edge, so loop-free recursion would otherwise never relinquish its only runner (a queued `Executor` job's halt would wait for it).
A `Call`-materialized frame keeps its callee word just below slot 0, so its return truncates there
and the result lands on that slot exactly as `do_call`'s dropped callee would. Compiled calls nest on
the host Rust stack, so at `JIT_MAX_NEST` (256) the chain moves to
interpreter frames (`CALL_YIELD`) and the pending call goes on compiled at nest 0; heap frames carry deep
recursion. A **list callback** (`map`, `filter`, `fold` and the other loops of `hof_step`) that has a compiled body is called the same way, from the interpreter's loop at nest 0 (`Vm::run_callback`, 2026-12-25). When it stops, its outermost frame gets the loop's `RetAction::Hof`, so its return runs the loop on. Each element charges one reduction unit; at zero the loop pushes a plain frame and the dispatcher yields at its own check.

A **parity cell** is a Chezzi program (a `tests/chz/**/*_test.chz` test or a golden) that reaches the opcode and whose
output is deterministic under the suite's rule (order-dependent output is compared under a fixed scheduler seed, not a
second engine). `tests/jit_parity.rs` (feature-gated) runs `tests/chz` and the CPython corpus on both engines and
compares raw stdout, stderr and exit status at the default worker count and at `CHEZZI_THREADS=2`.

- A new opcode ships with its interpreter arm, its JIT arm and a parity cell in the same change; the
  lowering and `op_class` are exhaustive `match`es with no `_` arm. An op without a lowering is
  `Interpreted`: deterministic, and no output changes.
- Growth is by opcode family in benchmark order (`loop`, `fib`, `primes` first); every step adds a
  parity cell, a `benches/run.chz` measurement and a `benchmarks.md` delta. A step that changes
  output is a bug. The JIT became the CLI's default after the parity gate went green (2026-12-08):
  every op in a compiled proto has an arm and a parity cell.

## 11. Revising this ABI

This document is **revision 8**: revision 1, plus the `CallProto` opcode (revision 2, 2026-12-09), plus inline floats (2026-12-25), the fixed
layout of `Obj` and `Fields` and the enum payload as a `Fields` (revision 3, 2026-12-26), plus the entry block and index of a map or set (revision
4, §6, 2026-12-26), plus `IterInit`, `IterNext` and the lazy `Obj::Iter` (revision 5, §2.11, 2026-12-26), plus the layouts of a list's block
(revision 6, §6, 2026-12-30), plus the operand of `ConstStr`, a number in `Program::literals`, the three kinds of a `NewEnum`'s `origin`, and the run's literal table as a root (revision 7,
§2.1, §8.2, 2026-12-30), plus the layout of a string (revision 8, §6, 2026-12-30). A change to the opcode set, a `Value` tag, the inline int or float range, the `UNINIT` encoding, an `Obj` variant
(payload, GC edges, `Identity`, or the 64-byte cap), a `Proto` field the calling convention reads, the frame layout, the witness/default/variadic
rules, the root set, the safepoint semantics or the GC door is a revision. The revision number and this document change in the same commit.

**A new opcode.** Add the interpreter arm, the JIT arm and a parity cell in the same change (§10). The JIT arm is at
least its class in `op_class` (§4.6); `Interpreted` needs no lowering.

**A new `Obj` variant.** Every exhaustive reader must answer: `identity`, `children`, `handle_kind`, `as_list` /
`as_map` / `as_enum` / `as_set`, the write/display/hash/equality paths, and the size table. That is why the variant is
a revision: a JIT that has already compiled a struct or list layout must be rebuilt against the new layout.

**Userdata is not shipped.** Rust interop is parked (2026-12-05). There is no `Obj::Userdata` in this revision and no
reserved variant slot: a Rust enum cannot reserve a hole without a dummy variant, and a dummy variant would force a
no-op arm in every exhaustive reader (and a lie in `children`). Adding userdata later is therefore a **new revision**,
with its own `Obj` variant, `Identity`, GC edges and JIT guard. Do not model userdata as a `Ptr`: a `Ptr` is a raw
address with no GC edges and no type.

**Language surface that adds no opcode is allowed** in the JIT window. A checker or compiler change that reuses the
frozen set (a better diagnostic, a new type alias, a nominal conformance rule) is not an ABI change. A change that
alters the meaning of an existing opcode, or adds one, is.

The code is the implementation; this document is the contract. If they disagree, one of them is wrong: fix it in the
same change, never let a second copy of the fact live here.

## 12. Where each fact lives

| fact | owner |
|---|---|
| `Op`, `Proto`, `Program`, `BinKind`, `AssertCmp`, `SpawnWhere`, `DrainStep`, `WaitMeta`, `CapSrc`, `VID_*`, `TID_NONE`, `NO_IC` | `src/base/op.rs` |
| `Value`, tags, `GcRef`, `ValueView` | `src/vm/value.rs` |
| `Obj`, `Fields`, `Identity`, `children`, `alloc`, `write`, `should_collect` | `src/vm/heap.rs` |
| the offsets and tags that compiled code reads | `src/vm/jit_layout.rs` |
| `CallFrame`, frame entry/return, `gc_roots` | `src/vm/mod.rs`, `src/vm/frames.rs`, `src/vm/call.rs` |
| the interpreter's opcode arms | `src/vm/step.rs` (hot arms are also inlined in `run_until`) |
| arithmetic, comparison, equality | `src/vm/arith.rs`, `src/vm/compare.rs`, `src/vm/equality.rs` |
| method/static/hook dispatch, ICs | `src/vm/method_call.rs`, `src/base/method_table.rs` |
| hooks and protocol defaults | `src/base/hooks.rs`, `Program::protocol_defaults` |
| GC stop/coordination, root walker, GC door | `src/vm/gc_coord.rs`, `src/vm/root_registry.rs`, `src/vm/gc_door.rs` |
| scheduler, parks, waits, nurseries | `src/vm/sched*.rs`, `src/vm/blocking.rs`, `src/vm/nursery.rs` |
| opcode semantics in the language reference | `docs/reference/` (the chapter that owns the construct) |
| this ABI | this document |
