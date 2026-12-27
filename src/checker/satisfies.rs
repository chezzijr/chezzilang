//! Checker: protocol satisfaction: `satisfies`, `protocol_provides`, `satisfies_args`, scalar and
//! container bounds.
//! Split out of `src/checker/proto.rs`. `super::*` is the parent module.

use super::proto::Grant;
use super::proto::HookMiss;
use super::proto::ReqMiss;
use super::*;
use crate::base::hooks::Hook;
use std::collections::{HashMap, HashSet};

impl Checker {
    pub(super) fn satisfies(&self, ty: &Ty, protocol: &str) -> Result<(), String> {
        self.satisfies_args(ty, protocol, &[])
    }

    /// The value-slot twin of the generic-bound conformance sentence (`satisfies_args`'s `Err`
    /// string) — TICKET-008 / `docs/contributing/gaps.md` W8-16. Called only from an already-failing
    /// `assignable` branch, so it cannot change what the checker accepts: it only appends WHY a
    /// value slot rejected a type, when that type was rejected because it fails a protocol.
    /// Empty when `expected` is not a protocol, and empty when `actual` DOES satisfy the
    /// protocol — a witness that satisfies but fails another `assignable` conjunct still reaches
    /// the error path, and claiming a missing method there would be false.
    pub(super) fn protocol_note(&self, expected: &Ty, actual: &Ty) -> String {
        // A tuple misfits through its first misfitting element (a `Map[K, V]([(k, v)])` element).
        if let (Ty::Tuple(es), Ty::Tuple(xs)) = (expected, actual)
            && es.len() == xs.len()
        {
            return es
                .iter()
                .zip(xs)
                .map(|(e, x)| self.protocol_note(e, x))
                .find(|n| !n.is_empty())
                .unwrap_or_default();
        }
        let Ty::Protocol(p, pargs) = expected else {
            return String::new();
        };
        match self.satisfies_args(actual, p, pargs) {
            Ok(()) => match self.eq_where_bounds_unsatisfied(actual) {
                // TICKET-053: the third rejection ground `assignable` now checks — conformance and
                // sendability both hold, but the witness's own `eq` carries an unmet `where` bound.
                // Same producer (`eq_where_unsatisfied`) the direct-comparison path already uses, so
                // this never fabricates a reason DEC-008 didn't already prove true.
                Some(why) => format!(" \u{2014} {why}"),
                None => String::new(),
            },
            Err(why) => format!(" \u{2014} {why}"),
        }
    }

    /// M22 — does protocol `p`, with its own type params bound to `pargs`, BE or transitively EMBED
    /// `protocol` with args matching `required`? The ONE yes/no for a declared bound and an
    /// existential alike (TICKET-202): a type param equals only itself, `Unknown` is the only
    /// wildcard. This is what makes `a + b` legal inside a `[T: Arithmetic]` body and lets a
    /// `[T: Arithmetic]` value forward into a `[U: Div]` call. Each embed's args (resolved at the
    /// declaration) are re-spelled through `p`'s own bindings, so `protocol P[T](Container[T])` at
    /// `P[int]` provides `Container[int]` and not `Container[T]`.
    pub(super) fn protocol_provides(
        &self,
        p: &str,
        pargs: &[Ty],
        protocol: &str,
        required: &[Ty],
    ) -> bool {
        self.protocol_provides_d(p, pargs, protocol, required, &mut HashSet::new())
    }

    /// `seen` is keyed on the protocol AND its args, because the same protocol reached along two
    /// paths with different args is a different question (`P[int]` vs `P[str]`). Same reason as
    /// `protocol_method_sig_d`: a depth cap does not terminate a branching walk.
    fn protocol_provides_d(
        &self,
        p: &str,
        pargs: &[Ty],
        protocol: &str,
        required: &[Ty],
        seen: &mut HashSet<String>,
    ) -> bool {
        let key = format!(
            "{p}[{}]",
            pargs
                .iter()
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        if !seen.insert(key) {
            return false;
        }
        let args_match = pargs.len() == required.len()
            && pargs.iter().zip(required).all(|(x, y)| self.join_ty(x, y));
        if self.protocol_key(p) == self.protocol_key(protocol) && args_match {
            return true;
        }
        if is_subsumed(&self.protocol_key(p), protocol) && args_match {
            return true;
        }
        let Some(pinfo) = self.protocol_shape(p) else {
            return false;
        };
        let map: HashMap<String, Ty> = pinfo
            .type_params
            .iter()
            .cloned()
            .zip(pargs.iter().cloned())
            .collect();
        pinfo.embeds.iter().any(|e| {
            let eargs: Vec<Ty> = e.args.iter().map(|t| subst(t, &map)).collect();
            self.protocol_provides_d(&e.name, &eargs, protocol, required, seen)
        })
    }

    /// Does concrete `ty` satisfy `protocol` instantiated with `args` (the bound's type arguments,
    /// e.g. `[int]` for `Container[int]`)? `args` is empty for a bare protocol. For a parameterized
    /// protocol the structural check substitutes the protocol's type params with `args` before
    /// matching method signatures.
    pub(super) fn satisfies_args(
        &self,
        ty: &Ty,
        protocol: &str,
        args: &[Ty],
    ) -> Result<(), String> {
        self.satisfies_args_d(ty, protocol, args, &mut HashSet::new())
            .map(|_| ())
    }

    /// A `where T: <scalar>` bound names a concrete scalar type rather than a protocol, making it an
    /// EQUALITY constraint (`T` must be exactly this type) instead of structural satisfaction. Scoped
    /// to scalars and `()` — the concrete-equality case the surface needs (`Channel[T].trip()`'s
    /// `where T: ()`) without opening generic-struct equality. Returns the scalar `Ty`, or `None` if `name` is not a
    /// scalar type (so the caller falls back to the protocol path / an `unknown protocol` error).
    /// This is the one scalar type-name table: `resolve_type` and `resolve_ty_ro_d` read it.
    pub(super) fn scalar_bound_ty(name: &str) -> Option<Ty> {
        if name == crate::lexer::UNIT {
            return Some(Ty::Nil);
        }
        BuiltinType::from_name(name)?.scalar_ty()
    }

    /// A `where T: List/Map/Set` bound names a container CONSTRUCTOR rather than a protocol, making it
    /// a HEAD-CONSTRUCTOR equality constraint (`T`'s head must be exactly this container, its element/
    /// key/value types free). The constructor-kind generalization of [`scalar_bound_ty`]. Returns
    /// `true` iff `ty`'s builtin type is the one `name` spells (`Ty::Unknown` doesn't cascade —
    /// handled by the caller). Tuple is EXCLUDED (heterogeneous). This is the surface form of the
    /// `RwShared` read-view gate (`expr.rs`); no element binder, so no harvest-scoping change.
    /// Returns `None` if `name` is not a container.
    pub(super) fn container_bound_matches(name: &str, ty: &Ty) -> Option<bool> {
        let b = BuiltinType::from_name(name)?;
        match b {
            BuiltinType::List | BuiltinType::Map | BuiltinType::Set => {
                Some(BuiltinType::of(ty) == Some(b))
            }
            BuiltinType::Int
            | BuiltinType::Float
            | BuiltinType::Bool
            | BuiltinType::Str
            | BuiltinType::Bytes
            | BuiltinType::ByteArray
            | BuiltinType::Iterator
            | BuiltinType::Channel
            | BuiltinType::Range
            | BuiltinType::Socket
            | BuiltinType::Listener
            | BuiltinType::Fd
            | BuiltinType::Child
            | BuiltinType::Ptr
            | BuiltinType::OwnedStr
            | BuiltinType::Shared
            | BuiltinType::RwShared
            | BuiltinType::Atomic
            | BuiltinType::AtomicInt
            | BuiltinType::Never => None,
        }
    }

    /// Visited-set core of [`satisfies_args`]. `seen` guards the embed-flattening recursion (M22):
    /// cycles are rejected at declare time, but a malformed cyclic program still runs the rest of the
    /// checker, so a hard cap (mirroring `resolve_ty_ro_d`) breaks the recursion with a plain failure
    /// instead of overflowing the stack.
    pub(super) fn satisfies_args_d(
        &self,
        ty: &Ty,
        protocol: &str,
        args: &[Ty],
        seen: &mut HashSet<String>,
    ) -> Result<Grant, String> {
        // TICKET-218: a C width satisfies exactly what its scalar does.
        let ty = ty.scalar();
        // TICKET-027: `protocol` may carry a module-qualified KEY (e.g. from a re-keyed stored
        // bound); every user-facing message below renders the BARE name, matching `Ty::Protocol`'s
        // own `Display`.
        let protocol_display = crate::base::words::bare_display(protocol);
        let Some(pinfo) = self.protocol_shape(protocol) else {
            // A `where T: <scalar>` EQUALITY bound: the name is a concrete scalar type, not a
            // protocol, so it constrains `ty` to be EXACTLY that type (e.g. `trip()`'s `where T: ()`).
            if let Some(expected) = Self::scalar_bound_ty(protocol) {
                return match ty {
                    // Don't cascade off an unresolved operand (mirrors the `Ty::Unknown` arm below).
                    Ty::Unknown => Ok(Grant::no_intrinsic_method()),
                    _ if *ty == expected => Ok(Grant::no_intrinsic_method()),
                    Ty::Int
                    | Ty::Float
                    | Ty::Bool
                    | Ty::Str
                    | Ty::Bytes
                    | Ty::ByteArray
                    | Ty::Nil
                    | Ty::Never
                    | Ty::List(_)
                    | Ty::Map(..)
                    | Ty::Set(_)
                    | Ty::Func { .. }
                    | Ty::Tuple(_)
                    | Ty::Struct(..)
                    | Ty::Enum(..)
                    | Ty::Param(_)
                    | Ty::Result(..)
                    | Ty::Option(_)
                    | Ty::Channel(_)
                    | Ty::Shared(_)
                    | Ty::Atomic(_)
                    | Ty::AtomicInt
                    | Ty::RwShared(_)
                    | Ty::Socket
                    | Ty::Listener
                    | Ty::Fd
                    | Ty::Child
                    | Ty::Ptr
                    | Ty::Width(_)
                    | Ty::Protocol(..)
                    | Ty::Module(_)
                    | Ty::Var(_) => Err(format!("expected {expected}, found {ty}")),
                };
            }
            // A `where T: List/Map/Set` constructor-kind bound: `ty`'s HEAD must equal the container.
            if let Some(ok) = Self::container_bound_matches(protocol, ty) {
                return match ty {
                    Ty::Unknown => Ok(Grant::no_intrinsic_method()),
                    _ if ok => Ok(Grant::no_intrinsic_method()),
                    Ty::Int
                    | Ty::Float
                    | Ty::Bool
                    | Ty::Str
                    | Ty::Bytes
                    | Ty::ByteArray
                    | Ty::Nil
                    | Ty::Never
                    | Ty::List(_)
                    | Ty::Map(..)
                    | Ty::Set(_)
                    | Ty::Func { .. }
                    | Ty::Tuple(_)
                    | Ty::Struct(..)
                    | Ty::Enum(..)
                    | Ty::Param(_)
                    | Ty::Result(..)
                    | Ty::Option(_)
                    | Ty::Channel(_)
                    | Ty::Shared(_)
                    | Ty::Atomic(_)
                    | Ty::AtomicInt
                    | Ty::RwShared(_)
                    | Ty::Socket
                    | Ty::Listener
                    | Ty::Fd
                    | Ty::Child
                    | Ty::Ptr
                    | Ty::Width(_)
                    | Ty::Protocol(..)
                    | Ty::Module(_)
                    | Ty::Var(_) => Err(format!("expected {protocol_display}[...], found {ty}")),
                };
            }
            return Err(format!("unknown protocol '{protocol_display}'"));
        };
        if let Ty::Unknown = ty {
            return Ok(Grant::no_intrinsic_method()); // don't cascade
        }
        // TICKET-214: `Num` is SEALED to int and float. Its embeds are only what a `T: Num` body's
        // operators read; a struct or enum with all eight methods satisfies that shape and would reach
        // a native declared `[T: Num]` (`math.abs`), which takes a raw number. A bound `T` falls through
        // to the `Ty::Param` arm, which matches bounds by name (`protocol_provides`), so
        // `[T: Arithmetic + Mod + Neg + Comparable]` is not `Num`. A protocol value passes only if its
        // protocol embeds `Num`, so erasure cannot bypass the seal.
        // TICKET-250: `StructuralEq` is SEALED too. Its body is empty, so without this arm every
        // type would satisfy it through the empty-protocol rule below.
        if protocol == "StructuralEq" {
            return self
                .structural_eq(ty)
                .map(|()| Grant::no_intrinsic_method());
        }
        if protocol == "Num" {
            let admitted = match ty {
                Ty::Int | Ty::Float | Ty::Param(_) => true,
                Ty::Protocol(p, pargs) => self.protocol_provides(p, pargs, protocol, args),
                Ty::Bool
                | Ty::Str
                | Ty::Bytes
                | Ty::ByteArray
                | Ty::Nil
                | Ty::Never
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Func { .. }
                | Ty::Tuple(_)
                | Ty::Struct(..)
                | Ty::Enum(..)
                | Ty::Result(..)
                | Ty::Option(_)
                | Ty::Channel(_)
                | Ty::Shared(_)
                | Ty::Atomic(_)
                | Ty::AtomicInt
                | Ty::RwShared(_)
                | Ty::Socket
                | Ty::Listener
                | Ty::Fd
                | Ty::Child
                | Ty::Ptr
                | Ty::Width(_)
                | Ty::Module(_)
                | Ty::Unknown
                | Ty::Var(_) => false,
            };
            if !admitted {
                return Err(format!(
                    "type {ty} does not satisfy Num (only int and float do)"
                ));
            }
        }
        // The accept-all TOP type `Any` (a global std marker). Every OTHER marker must be listed.
        let want_key = self.protocol_key(protocol);
        if want_key == "Any" {
            return Ok(Grant::no_intrinsic_method());
        }
        // A bundle is satisfied exactly when every part is. A `Ty::Param` / `Ty::Protocol` forwards
        // through its own declared bounds / protocol below.
        if pinfo.is_bundle() && !matches!(ty, Ty::Param(_) | Ty::Protocol(..)) {
            self.satisfies_parents(ty, protocol, args, pinfo, seen)?;
            return Ok(Grant::no_intrinsic_method());
        }
        // A bound type parameter satisfies a protocol if that protocol is among its declared
        // bounds — this is what lets a generic forward its `T: P` value into another `[U: P]`
        // call. For a parameterized protocol the bound's type args must also match the required
        // ones, and an abstract arg matches only by identity.
        if let Ty::Param(name) = ty {
            let matched = self.type_params.get(name).is_some_and(|bs| {
                bs.iter()
                    .any(|b| self.protocol_provides(&b.name, &b.args, protocol, args))
            });
            return if matched {
                Ok(Grant::no_intrinsic_method())
            } else {
                Err(format!(
                    "type {ty} does not satisfy {}",
                    applied_text(protocol, args)
                ))
            };
        }
        // A protocol existential value satisfies a protocol iff it IS that protocol, or EMBEDS it
        // (M22, transitively). A same-shaped method does NOT witness it: `protocol A { fn area }` is
        // not `protocol Shape { fn area }`. Arg matching stays strict (invariance when a Protocol
        // VALUE is the subject). Anything else falls to the built-in hand rows (`Eq`/`Stringable`
        // on a protocol receiver) or the nominal rejection.
        if let Ty::Protocol(p, pargs) = ty
            && self.protocol_provides(p, pargs, protocol, args)
        {
            return Ok(Grant::no_intrinsic_method());
        }
        // A USER struct/enum satisfies P only when its declaration lists P (exact name + args),
        // or it is free `Eq`/`Stringable`, or P is a pure bundle its parts satisfy (above).
        if let Some(verdict) = self.user_nominal_satisfies(ty, &want_key, args, pinfo) {
            // A value of a protocol is a value of each parent (a call of the parent's method, an
            // `Iterator[T]` slot), so this instantiation meets the parents too.
            let grant = verdict?;
            self.satisfies_parents(ty, protocol, args, pinfo, seen)?;
            return Ok(grant);
        }
        // A BUILT-IN satisfies only the std protocols its declaration lists (generated rows), or
        // the hand rows for a decl-less kind. A USER protocol never matches a built-in.
        self.builtin_satisfies(&protocol_display, ty, &want_key, args, pinfo)
    }

    /// Does `ty` satisfy every parent of `protocol[args]`? A miss is reported under `protocol`.
    fn satisfies_parents(
        &self,
        ty: &Ty,
        protocol: &str,
        args: &[Ty],
        pinfo: &ProtocolInfo,
        seen: &mut HashSet<String>,
    ) -> Result<(), String> {
        let omap: HashMap<String, Ty> = pinfo
            .type_params
            .iter()
            .cloned()
            .zip(args.iter().cloned())
            .collect();
        for emb in &pinfo.embeds {
            let eargs: Vec<Ty> = emb.args.iter().map(|t| subst(t, &omap)).collect();
            let key = format!(
                "{}[{}]",
                emb.name,
                eargs
                    .iter()
                    .map(|a| a.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            if !seen.insert(key) {
                continue;
            }
            let _: Grant = self
                .satisfies_args_d(ty, &emb.name, &eargs, seen)
                .map_err(|why| {
                    embed_miss_text(
                        why,
                        ty,
                        &emb.name,
                        &crate::base::words::bare_display(protocol),
                    )
                })?;
        }
        Ok(())
    }

    /// Does `listed`, the owner's resolved protocol list, contain `want` (a protocol key) with
    /// `args`, the owner's type parameters substituted with this instantiation's type arguments?
    pub(super) fn lists_bound(
        &self,
        listed: &[TyBound],
        tps: &[TyParam],
        targs: &[Ty],
        want: &str,
        args: &[Ty],
    ) -> bool {
        let map: HashMap<String, Ty> = tps
            .iter()
            .map(|tp| tp.name.clone())
            .zip(targs.iter().cloned())
            .collect();
        let matching: Vec<&TyBound> = listed
            .iter()
            .filter(|b| self.protocol_key(&b.name) == *want)
            .collect();
        // An inference variable cannot pick between two listed instantiations whose args differ
        // (`struct Rat(From[List[int]], From[List[str]])` with `make([])`): that is ambiguous, not
        // a grant. A concrete arg picks by `arg_matches` below.
        if args.iter().any(|a| super::tyvar::has_var(a) || is_holey(a)) {
            let mut shown: HashSet<String> = HashSet::new();
            for b in &matching {
                // Only entries the holey requirement could actually fit participate: `From[str]`
                // cannot take a `[]`, so `ListFirst(From[List[int]], From[str])` is unambiguous.
                if b.args.len() != args.len()
                    || !b.args.iter().zip(args).all(|(x, y)| {
                        let listed = subst(x, &map);
                        arg_matches(&listed, y, |a, b| self.join_ty(a, b))
                    })
                {
                    continue;
                }
                shown.insert(
                    b.args
                        .iter()
                        .map(|x| subst(x, &map).to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
            if shown.len() > 1 {
                return false;
            }
        }
        matching.iter().any(|b| {
            b.args.len() == args.len()
                && b.args.iter().zip(args).all(|(x, y)| {
                    let listed = subst(x, &map);
                    arg_matches(&listed, y, |a, b| self.join_ty(a, b))
                })
        })
    }

    /// The nominal conformance of a USER struct/enum: its declaration lists `want`, or it is free
    /// `Eq`/`Stringable`. `None` when `ty` is not a user struct/enum (a built-in or a param).
    fn user_nominal_satisfies(
        &self,
        ty: &Ty,
        want: &str,
        args: &[Ty],
        pinfo: &ProtocolInfo,
    ) -> Option<Result<Grant, String>> {
        let (key, targs, tps, listed, methods, is_enum) = match ty {
            Ty::Struct(k, targs) => {
                let info = self.struct_shape(k)?;
                // A native declaration (`field_slots == None`) is a built-in; a Chezzi `struct`
                // (even one declared in a std module, like `std.collections.Heap`) is a user
                // type and follows the declared-list rule.
                info.field_slots.as_ref()?;
                (
                    k.as_str(),
                    targs,
                    &info.type_params[..],
                    &info.listed[..],
                    Some(&info.methods),
                    false,
                )
            }
            Ty::Enum(k, targs) => (
                k.as_str(),
                targs,
                &self.enum_type_params_of(k)?[..],
                &self.enum_listed_of(k)?[..],
                self.enum_methods_of(k),
                true,
            ),
            Ty::Int
            | Ty::Float
            | Ty::Bool
            | Ty::Str
            | Ty::Bytes
            | Ty::ByteArray
            | Ty::Nil
            | Ty::Never
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Func { .. }
            | Ty::Tuple(_)
            | Ty::Param(_)
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Channel(_)
            | Ty::Shared(_)
            | Ty::Atomic(_)
            | Ty::AtomicInt
            | Ty::RwShared(_)
            | Ty::Socket
            | Ty::Listener
            | Ty::Fd
            | Ty::Child
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => return None,
        };
        if self.lists_bound(listed, tps, targs, want, args) {
            // A call through the protocol names the method alone, so it cannot run one of several
            // that differ in their result (`fn get(self) -> int` beside `-> str`).
            for (mname, _) in pinfo.methods.iter() {
                let overloads = self.nominal_overloads(ty).filter(|o| o.contains_key(mname));
                if overloads.is_some_and(|o| {
                    o.slots
                        .get(mname)
                        .is_some_and(|r| r.slot == super::from_overload::OverloadSlot::Ret)
                }) && let Some(Err(why)) = self.witness_overload(ty, mname, &[])
                {
                    return Some(Err(format!(
                        "type {ty} does not satisfy {} ({why} on the {ty} itself)",
                        crate::base::words::bare_display(want)
                    )));
                }
            }
            // A listed conditional `eq` whose `where` bound fails this instantiation revokes the
            // grant (the runtime `==` walk would fault), and its reason is the eq-bound one.
            if matches!(want, "Eq" | "Comparable" | "Hashable")
                && let Some(why) = self.eq_bounds_unsatisfied(ty)
            {
                return Some(Err(format!(
                    "type {ty} does not satisfy {} ({why})",
                    crate::base::words::bare_display(want)
                )));
            }
            // `for`, `s.iter()` and `s.next()` give one element type through the bound or the slot,
            // and `for` runs an own `iter` hook, so this instantiation must meet its `where` too.
            if want == "Iterator" {
                if let Err(why) = self.iterator_bound_elem(ty) {
                    return Some(Err(format!("type {ty} does not satisfy Iterator {why}")));
                }
                if let Err(HookMiss::Bound(why)) = self.hook_verdict(ty, Hook::Iter) {
                    return Some(Err(format!("type {ty} does not satisfy Iterator ({why})")));
                }
            }
            // Conditional conformance: a method whose `where` bound names the owner's type
            // parameter is the hook only for the instantiations that meet it. The declaration
            // check met the signature; here the concrete type arguments decide the bound.
            if let Some(methods) = methods {
                for (mname, _) in pinfo.methods.iter() {
                    if let Err(ReqMiss::Bound { ty, protocol, why }) =
                        self.requirement_matches(ty, want, args, pinfo, mname, methods)
                    {
                        return Some(Err(format!(
                            "type {ty} does not satisfy {protocol} ({why})"
                        )));
                    }
                }
            }
            // Rust's derive rule for the element-derived protocols: `Box[X]` meets P only when
            // `X` does (a concrete `Box[Pt]` is not `Comparable` when `Pt` is not). An abstract
            // argument (`Box[T]` inside its own declaration) defers.
            if is_element_derived(want) {
                for targ in targs {
                    if matches!(targ, Ty::Unknown) {
                        continue;
                    }
                    if self.satisfies_args(targ, want, args).is_err() {
                        return Some(Err(format!(
                            "type {ty} does not satisfy {} \
                             (type argument {targ} does not satisfy it)",
                            crate::base::words::bare_display(want)
                        )));
                    }
                }
            }
            return Some(Ok(Grant::no_intrinsic_method()));
        }
        // Free conformance: every struct/enum is `Eq` and `Stringable` with nothing listed; it
        // lists one only to write its own hook.
        if want == "Eq" {
            // The free grant still revokes when the structural `==` walk reaches a declared `eq`
            // whose `where` bound fails: `==` on the field would fault at runtime. A generic
            // owner still being checked (`X[T]`, its argument a rigid param) defers.
            if !targs.iter().any(|t| matches!(t, Ty::Param(_)))
                && let Some(why) = self.eq_bounds_unsatisfied(ty)
            {
                return Some(Err(format!("type {ty} does not satisfy Eq ({why})")));
            }
            return Some(Ok(Grant::no_intrinsic_method()));
        }
        if want == "Stringable" {
            // The display hook is free too, so an explicit `Stringable` slot must revoke when the
            // instantiation cannot run a CONDITIONAL `str` (the same rule as Eq's `eq`). A generic
            // owner's rigid argument defers, as in the Eq branch above.
            if !targs.iter().any(|t| matches!(t, Ty::Param(_)))
                && let Err(HookMiss::Bound(why)) = self.hook_verdict(ty, Hook::Str)
            {
                return Some(Err(format!(
                    "type {ty} does not satisfy Stringable ({why})"
                )));
            }
            return Some(Ok(Grant::no_intrinsic_method()));
        }
        if is_subsumed("Iterator", want) && self.lists_protocol(ty, "Iterator") {
            // An `Iterator` is `Iterable`, but a conditional `next` still decides the instantiation.
            return Some(match self.satisfies_args(ty, "Iterator", args) {
                Ok(_) => Ok(Grant::no_intrinsic_method()),
                Err(why) => Err(why),
            });
        }
        // A user type that IS iterable but not a cursor gets the migration advice.
        if want == "Iterator" && self.lists_protocol(ty, "Iterable") {
            return Some(Err(format!(
                "type {ty} does not satisfy Iterator — `next` needs a cursor that holds a \
                 position. Iterate it with `for`, take a cursor with `.iter()`, or bound the \
                 parameter `[S: Iterable[T], T]`"
            )));
        }
        // Listed, with other arguments; a hole asks which of two listings is meant.
        let listings = self.protocol_args(ty, want);
        let direct = listed.iter().any(|b| self.protocol_key(&b.name) == *want);
        if direct && !listings.is_empty() {
            let holey = args.iter().any(|a| super::tyvar::has_var(a) || is_holey(a));
            return Some(Err(match self.listing_choice_text(ty, want) {
                Some(why) if holey => why,
                Some(_) | None => format!(
                    "type {ty} does not satisfy {} ({} lists {})",
                    applied_text(want, args),
                    crate::base::words::bare_display(key),
                    listings_text(want, &listings)
                ),
            }));
        }
        Some(Err(missing_list_text(ty, key, want, is_enum)))
    }

    /// The native `struct` declaration name behind a decl-backed built-in (`List`, `str`, `Match`),
    /// or `None` for a decl-less kind (tuple, `T?`, `T!E`, fn, cursor, a handle).
    pub(super) fn builtin_decl_name<'a>(&self, ty: &'a Ty) -> Option<&'a str> {
        match ty.scalar() {
            Ty::Int => Some("int"),
            Ty::Float => Some("float"),
            Ty::Bool => Some("bool"),
            Ty::Str => Some("str"),
            Ty::Bytes => Some("bytes"),
            Ty::ByteArray => Some("bytearray"),
            Ty::List(_) => Some("List"),
            Ty::Map(..) => Some("Map"),
            Ty::Set(_) => Some("Set"),
            Ty::Channel(_) => Some("Channel"),
            Ty::Shared(_) => Some("Shared"),
            Ty::RwShared(_) => Some("RwShared"),
            Ty::Atomic(_) => Some("Atomic"),
            Ty::AtomicInt => Some("AtomicInt"),
            Ty::Socket => Some("Socket"),
            Ty::Struct(k, _) => {
                let info = self.struct_shape(k)?;
                info.field_slots.is_none().then_some(k.as_str())
            }
            Ty::Enum(..)
            | Ty::Nil
            | Ty::Never
            | Ty::Func { .. }
            | Ty::Tuple(_)
            | Ty::Param(_)
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Fd
            | Ty::Listener
            | Ty::Child
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => None,
        }
    }

    /// True when the built-in's conformance is owned by its std `native struct` list (the generated
    /// rows); false for a decl-less kind that keeps the hand rows (tuple, `T?`, `T!E`, fn, cursor).
    /// A field-backed native struct (`Match`, `ClientResponse`, `FileInfo`, `ProcResult`) has a decl even
    /// though it has no generated receiver row, so `builtin_decl_name` names it: its own empty list
    /// decides, and the coarse `RecvKind::Struct` hand rows must not grant it `Iterable`/`Iterator`.
    fn builtin_has_decl_list(&self, ty: &Ty) -> bool {
        matches!(
            ty.scalar(),
            Ty::Int
                | Ty::Float
                | Ty::Bool
                | Ty::Str
                | Ty::Bytes
                | Ty::ByteArray
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Channel(_)
                | Ty::Shared(_)
                | Ty::RwShared(_)
                | Ty::Atomic(_)
                | Ty::AtomicInt
        ) || self.builtin_decl_name(ty).is_some()
    }

    /// The conformance of a BUILT-IN: its std declared list (decl-backed kinds) or the hand rows
    /// (decl-less kinds). A user protocol never matches a built-in.
    fn builtin_satisfies(
        &self,
        protocol_display: &str,
        ty: &Ty,
        want: &str,
        args: &[Ty],
        pinfo: &ProtocolInfo,
    ) -> Result<Grant, String> {
        if !is_std_protocol(want) {
            // A protocol-typed (existential) value conforms only to its own protocol and the
            // parents that protocol lists; say that, not the built-in rule.
            if let Ty::Protocol(p, _) = ty {
                let wanted = applied_text(want, args);
                return Err(if p == want {
                    // Same protocol, different type arguments.
                    format!("type {ty} does not satisfy {wanted}")
                } else {
                    format!(
                        "type {ty} does not satisfy {wanted} ({} does not list it)",
                        crate::base::words::bare_display(p)
                    )
                });
            }
            return Err(format!(
                "type {ty} does not satisfy {protocol_display} \
                 (a built-in type satisfies only the std protocols it lists)"
            ));
        }
        // A receiver that IS iterable (a raw collection) but not a cursor gets the migration
        // advice the old `Iterator` arm gave: `next` needs a position.
        if want == "Iterator"
            && !Self::has_intrinsic_row("Iterator", ty)
            && Self::has_intrinsic_row("Iterable", ty)
        {
            return Err(format!(
                "type {ty} does not satisfy Iterator — `next` needs a cursor that holds a \
                 position. Iterate it with `for`, take a cursor with `.iter()`, or bound the \
                 parameter `[S: Iterable[T], T]`"
            ));
        }
        // Element-derived protocols: every element type must satisfy it too (tuple `Hashable`/
        // `Comparable`, a container's `Comparable`), before either the list or the hand rows grant.
        if is_element_derived(want)
            && let Some(elems) = element_tys(ty)
        {
            for e in elems {
                if matches!(e, Ty::Unknown) {
                    continue;
                }
                // A protocol VALUE whose protocol takes `Self` is not orderable: ordering pairs
                // two witnesses, which may be different concrete types at runtime.
                if want == "Comparable"
                    && let Ty::Protocol(p, _) = &e
                    && self.protocol_self_param_method(p).is_some()
                {
                    return Err(format!("type {ty} does not satisfy {protocol_display}"));
                }
                if let Err(why) = self.satisfies_args(&e, want, args) {
                    return Err(format!(
                        "type {ty} does not satisfy {protocol_display} (element {e}: {why})"
                    ));
                }
            }
        }
        let grant = || {
            if Self::has_intrinsic_row(want, ty) {
                self.grant_intrinsic(want, ty)
            } else {
                Ok(Grant::no_intrinsic_method())
            }
        };
        // Free conformance for every struct, native or user: `Eq`/`Stringable` with nothing
        // listed. A field-backed native struct (`Match`, `ClientResponse`, `ProcResult`) is compared by
        // the runtime's structural `==` and displayed like any struct, so its empty list must not
        // revoke the hand row; a USER struct reached this far was refused above.
        if matches!(want, "Eq" | "Stringable")
            && matches!(ty.scalar(), Ty::Struct(..))
            && Self::has_intrinsic_row(want, ty)
        {
            return self.grant_intrinsic(want, ty);
        }
        if self.builtin_has_decl_list(ty) {
            let targs = own_type_args(ty);
            let Some(name) = self.builtin_decl_name(ty) else {
                return Err(format!("type {ty} does not satisfy {protocol_display}"));
            };
            let Some(info) = self.struct_shape(name) else {
                return Err(format!("type {ty} does not satisfy {protocol_display}"));
            };
            if self.lists_bound(&info.listed, &info.type_params, &targs, want, args) {
                return grant();
            }
            return Err(format!("type {ty} does not satisfy {protocol_display}"));
        }
        // A decl-less kind: the hand rows. A one-parameter protocol (`Iterable[E]` on a cursor)
        // must also agree with the kind's own element argument.
        if Self::has_intrinsic_row(want, ty) {
            if pinfo.type_params.len() == 1
                && let (Some(have), Some(want_arg)) =
                    (own_type_args(ty).first().cloned(), args.first())
                && !want_arg.is_unknown()
                && !have.is_unknown()
                && !self.join_ty(want_arg, &have)
            {
                return Err(format!("type {ty} does not satisfy {protocol_display}"));
            }
            return self.grant_intrinsic(want, ty);
        }
        Err(format!("type {ty} does not satisfy {protocol_display}"))
    }
}

/// An embed's rejection, reported under the protocol the user asked for: `type T does not satisfy
/// <embed> (<reason>)` reads `type T does not satisfy <protocol> (<reason>)`, so the reason names
/// the first missing method across the protocol's embeds and its own methods. Any other text (a
/// sealed protocol, a bad type argument) is kept as it is.
fn embed_miss_text(why: String, ty: &Ty, embed: &str, protocol: &str) -> String {
    let prefix = format!(
        "type {ty} does not satisfy {}",
        crate::base::words::bare_display(embed)
    );
    match why.strip_prefix(&prefix) {
        Some(rest) if rest.is_empty() || rest.starts_with(' ') => {
            format!("type {ty} does not satisfy {protocol}{rest}")
        }
        Some(_) | None => why,
    }
}

/// Does `t` contain an unconstrained `Unknown` anywhere? A holey arg cannot choose between two
/// listed instantiations (`From[List[?]]` against `From[List[int]]` and `From[List[str]]`).
fn is_holey(t: &Ty) -> bool {
    if t.is_unknown() {
        return true;
    }
    match t {
        Ty::List(e)
        | Ty::Set(e)
        | Ty::Channel(e)
        | Ty::Shared(e)
        | Ty::RwShared(e)
        | Ty::Atomic(e)
        | Ty::Option(e) => is_holey(e),
        Ty::Map(a, b) | Ty::Result(a, b) => is_holey(a) || is_holey(b),
        Ty::Tuple(es) => es.iter().any(is_holey),
        Ty::Func { params, ret, .. } => params.iter().any(is_holey) || is_holey(ret),
        Ty::Struct(_, a) | Ty::Enum(_, a) | Ty::Protocol(_, a) => a.iter().any(is_holey),
        Ty::Int
        | Ty::Float
        | Ty::Bool
        | Ty::Str
        | Ty::Bytes
        | Ty::ByteArray
        | Ty::Nil
        | Ty::Never
        | Ty::Param(_)
        | Ty::AtomicInt
        | Ty::Socket
        | Ty::Listener
        | Ty::Fd
        | Ty::Child
        | Ty::Ptr
        | Ty::Width(_)
        | Ty::Module(_)
        | Ty::Unknown
        | Ty::Var(_) => false,
    }
}

/// Does a listed type argument meet a required one? `Unknown`/an inference var match anything; a
/// rigid `Ty::Param` matches only itself (an abstract arg, not a concrete one); otherwise the two
/// join (`join_ty`).
fn arg_matches(listed: &Ty, required: &Ty, join: impl Fn(&Ty, &Ty) -> bool) -> bool {
    match required {
        Ty::Unknown | Ty::Var(_) => true,
        Ty::Param(p) => matches!(listed, Ty::Param(q) if p == q),
        Ty::Int
        | Ty::Float
        | Ty::Bool
        | Ty::Str
        | Ty::Bytes
        | Ty::ByteArray
        | Ty::Nil
        | Ty::Never
        | Ty::List(_)
        | Ty::Map(..)
        | Ty::Set(_)
        | Ty::Func { .. }
        | Ty::Tuple(_)
        | Ty::Struct(..)
        | Ty::Enum(..)
        | Ty::Result(..)
        | Ty::Option(_)
        | Ty::Channel(_)
        | Ty::Shared(_)
        | Ty::Atomic(_)
        | Ty::AtomicInt
        | Ty::RwShared(_)
        | Ty::Socket
        | Ty::Listener
        | Ty::Fd
        | Ty::Child
        | Ty::Ptr
        | Ty::Width(_)
        | Ty::Protocol(..)
        | Ty::Module(_) => join(listed, required),
    }
}

/// The protocols whose conformance a container or generic derives from its element/type arguments:
/// `Box[X]` is `Comparable` exactly when `X` is, `List[X]` likewise. Deliberately NARROW: not
/// `Iterable`/`Sized`/`Contains`/`Index`, which a container meets regardless of its element
/// (`List[int]` is `Iterable[int]` though `int` is not iterable). A blanket derive would make
/// `Heap[T](Sized, Iterable[T])` unsatisfiable for `Heap[int]` and `List[int]` non-iterable.
fn is_element_derived(protocol: &str) -> bool {
    matches!(protocol, "Comparable" | "Eq" | "Hashable")
}

/// The element types an element-derived protocol is derived from: `List`/`Set`/`T?` yield one,
/// `Map`/`T!E` two, a tuple each of its parts. `None` for a kind with no element — including
/// `Channel[T]`, which compares by identity (like `Shared[T]`), so `Channel[X]` is `Eq` even when
/// `X` is not.
fn element_tys(ty: &Ty) -> Option<Vec<Ty>> {
    match ty {
        Ty::List(e) | Ty::Set(e) => Some(vec![(**e).clone()]),
        Ty::Map(k, v) => Some(vec![(**k).clone(), (**v).clone()]),
        Ty::Tuple(es) => Some(es.clone()),
        Ty::Option(e) => Some(vec![(**e).clone()]),
        Ty::Result(a, b) => Some(vec![(**a).clone(), (**b).clone()]),
        Ty::Int
        | Ty::Float
        | Ty::Bool
        | Ty::Str
        | Ty::Bytes
        | Ty::ByteArray
        | Ty::Nil
        | Ty::Never
        | Ty::Func { .. }
        | Ty::Struct(..)
        | Ty::Enum(..)
        | Ty::Param(_)
        | Ty::Channel(_)
        | Ty::Shared(_)
        | Ty::Atomic(_)
        | Ty::AtomicInt
        | Ty::RwShared(_)
        | Ty::Socket
        | Ty::Listener
        | Ty::Fd
        | Ty::Child
        | Ty::Ptr
        | Ty::Width(_)
        | Ty::Protocol(..)
        | Ty::Module(_)
        | Ty::Unknown
        | Ty::Var(_) => None,
    }
}

/// A type's own type arguments as written: `List[int]` -> `[int]`, `Map[K, V]` -> `[K, V]`,
/// `Box[int, str]` -> `[int, str]`. Empty for a kind with none.
pub(super) fn own_type_args(ty: &Ty) -> Vec<Ty> {
    match ty {
        Ty::List(e)
        | Ty::Set(e)
        | Ty::Channel(e)
        | Ty::Shared(e)
        | Ty::RwShared(e)
        | Ty::Atomic(e) => vec![(**e).clone()],
        Ty::Map(k, v) => vec![(**k).clone(), (**v).clone()],
        Ty::Struct(_, args) | Ty::Enum(_, args) | Ty::Protocol(_, args) => args.clone(),
        Ty::Option(e) => vec![(**e).clone()],
        Ty::Result(a, b) => vec![(**a).clone(), (**b).clone()],
        Ty::Int
        | Ty::Float
        | Ty::Bool
        | Ty::Str
        | Ty::Bytes
        | Ty::ByteArray
        | Ty::Nil
        | Ty::Never
        | Ty::Func { .. }
        | Ty::Tuple(_)
        | Ty::Param(_)
        | Ty::AtomicInt
        | Ty::Socket
        | Ty::Listener
        | Ty::Fd
        | Ty::Child
        | Ty::Ptr
        | Ty::Width(_)
        | Ty::Module(_)
        | Ty::Unknown
        | Ty::Var(_) => Vec::new(),
    }
}

/// Is every `protocol` value a `want` with no parent in its declaration? Every `Iterator[T]` is an
/// `Iterable[T]`: its `iter()` returns itself.
pub(super) fn is_subsumed(protocol: &str, want: &str) -> bool {
    want == "Iterable" && protocol == "Iterator"
}

/// A protocol with its arguments as a program spells it: `P[int]`, or `P` when it has none or one is
/// not known.
pub(super) fn applied_text(protocol: &str, args: &[Ty]) -> String {
    let name = crate::base::words::bare_display(protocol);
    if args.is_empty() || args.iter().any(is_holey) {
        return name.to_string();
    }
    let shown: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    format!("{name}[{}]", shown.join(", "))
}

/// The listings of one protocol, `P[int], P[str]`.
pub(super) fn listings_text(protocol: &str, all: &[Vec<Ty>]) -> String {
    let shown: Vec<String> = all.iter().map(|a| applied_text(protocol, a)).collect();
    shown.join(", ")
}

/// The nominal rejection of a user type that does not list `want`: the reason and the fix (as Rust
/// names the missing `impl P for T`).
fn missing_list_text(ty: &Ty, key: &str, want: &str, is_enum: bool) -> String {
    let name = crate::base::words::bare_display(key);
    let proto = crate::base::words::bare_display(want);
    let kw = if is_enum { "enum" } else { "struct" };
    format!(
        "type {ty} does not satisfy {proto} \
         ({name} does not list {proto}; add it: `{kw} {name}({proto})`)"
    )
}
