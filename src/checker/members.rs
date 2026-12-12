//! Checker: what may follow a `.` — the ONE member enumerator behind editor completion (and the
//! member list a hover hit carries). Derived from the tables that already exist: `struct_shape` for
//! a struct/enum, the seeded native method table for a builtin receiver, and a module's published
//! `ModuleSig`. No per-type knowledge lives here beyond picking which table answers.

use super::*;

/// What a [`Member`] is, for the editor to label it. One variant per table a name can come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    /// A struct field.
    Field,
    /// An instance method (a `self` receiver).
    Method,
    /// A static method, reached through the TYPE (`List.from_iter`, `bytes.zeroed`). Also listed on a
    /// value: the two are the same `Ty` for a non-generic type, and the checker's own call rule is
    /// what rejects `value.static_method(...)` with a pointer at the right form.
    Static,
    /// An enum variant.
    Variant,
    /// A module member that is a function value.
    Fn,
    /// A module member that is a plain value (a non-const top-level binding).
    Value,
    /// A module member declared `const`.
    Const,
    /// A type the module declares (struct/enum/protocol/alias).
    Type,
}

/// One name that may follow `.`, as completion shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    /// The rendered signature / type, in the same form hover prints (`fn(x: int) -> int`, `int`).
    pub display: String,
    pub kind: MemberKind,
    /// The member's own doc-comment, when it has one (a fn/method doc, a field has none).
    pub doc: Option<String>,
}

/// The result of a hover probe hit: the type inferred at the cursor, its classification, its doc, and
/// the members of that type (what completion offers after a `.`).
///
/// `members` is computed at the ONE commit site (`Checker::hover_record_at`), so completion costs a
/// hover plus a prefix match — there is no second inference path and no second member table.
#[derive(Clone)]
pub struct HoverHit {
    /// The inferred type rendered for display (`Ty::hover_display`), computed inside the checker:
    /// the renderer is crate-private there, and a caller has no other way to spell a type.
    pub display: String,
    pub kind: HoverKind,
    pub doc: Option<String>,
    pub members: Vec<Member>,
}

impl Checker {
    /// Every name that may follow `.` on a value of type `ty`, sorted by name (the tables are
    /// `HashMap`s, so the order would otherwise be random and completion would shuffle per keystroke).
    ///
    /// `_`-prefixed names are omitted (module-private, [`is_module_private`]). An empty result is the
    /// honest answer for a type with no members (a scalar without a table, `T?`, a closure) — a
    /// caller must not read it as an error.
    ///
    /// Known limit: display is the DECLARED signature, so a generic receiver's element type reads as
    /// the table's parameter (`fn(v: T)` for `List[int].push`). Hover on the actual call shows the
    /// substituted type; substituting here would need a per-`Ty`-variant element extractor, which is
    /// the per-type knowledge this function deliberately does not carry.
    pub(super) fn members_of_ty(&self, ty: &Ty) -> Vec<Member> {
        let mut out = Vec::new();
        match ty {
            Ty::Module(name) => self.module_members(name, &mut out),
            Ty::Struct(key, targs) => {
                let Some(info) = self.struct_shape(key) else {
                    return Vec::new();
                };
                // A generic struct's fields and methods name its own params (`T`); substitute the
                // receiver's args so completion reads `xs: int`, not `xs: T`.
                let map = struct_param_map(info, targs);
                for (fname, fty) in &info.fields {
                    if is_module_private(fname) {
                        continue;
                    }
                    out.push(Member {
                        name: fname.clone(),
                        display: subst(fty, &map).hover_display(),
                        kind: MemberKind::Field,
                        doc: None,
                    });
                }
                push_methods(
                    &info.methods,
                    &map,
                    info.origin == StructOrigin::User,
                    &mut out,
                );
            }
            Ty::Enum(key, _) => {
                for v in self.enums.get(key).into_iter().flatten() {
                    if is_module_private(v) {
                        continue;
                    }
                    out.push(Member {
                        name: v.clone(),
                        display: String::new(),
                        kind: MemberKind::Variant,
                        doc: None,
                    });
                }
                if let Some(methods) = self.enum_methods_of(key) {
                    // A user enum's methods are ordinary `fn m(self, …)` sigs (receiver present).
                    push_methods(methods, &HashMap::new(), true, &mut out);
                }
            }
            // A builtin receiver's method surface is its seeded `native struct` table, the same one
            // the `Ty::List`/`Ty::Map`/… dispatch arms read (`seed_stdlib_structs`). A C width reads
            // as its scalar (`BuiltinType::of` goes through `Ty::scalar`).
            Ty::Int
            | Ty::Float
            | Ty::Bool
            | Ty::Str
            | Ty::Bytes
            | Ty::ByteArray
            | Ty::List(_)
            | Ty::Map(_, _)
            | Ty::Set(_)
            | Ty::Channel(_)
            | Ty::Shared(_)
            | Ty::RwShared(_)
            | Ty::Atomic(_)
            | Ty::AtomicInt
            | Ty::Socket
            | Ty::Udp
            | Ty::Listener
            | Ty::Writer
            | Ty::Reader
            | Ty::Child
            | Ty::Ptr
            | Ty::Width(_) => {
                if let Some(info) = BuiltinType::of(ty).and_then(|b| self.struct_shape(b.name())) {
                    // A builtin table is harvested with the receiver already stripped.
                    push_methods(&info.methods, &HashMap::new(), false, &mut out);
                }
            }
            // No member table: a carrier's surface is its operators/patterns, a tuple has no names,
            // and a closure/protocol/type variable has no declared members to offer.
            Ty::Func { .. }
            | Ty::Tuple(_)
            | Ty::Param(_)
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Protocol(..)
            | Ty::Nil
            | Ty::Unknown
            | Ty::Var(_) => {}
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        out
    }

    /// A module's published surface: every exported slot (fn / value / const) and type.
    fn module_members(&self, name: &str, out: &mut Vec<Member>) {
        let Some(sig) = self
            .imported_modules
            .get(name)
            .and_then(|id| self.module_sigs.get(id))
        else {
            return;
        };
        for (n, m) in &sig.members {
            if is_module_private(n) {
                continue;
            }
            let kind = if m.certain_fn.is_some() {
                MemberKind::Fn
            } else if m.is_const {
                MemberKind::Const
            } else {
                MemberKind::Value
            };
            out.push(Member {
                name: n.clone(),
                display: m.ty.hover_display(),
                kind,
                doc: m.doc.clone(),
            });
        }
        for n in &sig.types {
            if is_module_private(n) {
                continue;
            }
            out.push(Member {
                name: n.clone(),
                display: n.clone(),
                kind: MemberKind::Type,
                doc: None,
            });
        }
    }
}

/// Append a method table's rows. `map` substitutes the enclosing type's params (empty for a builtin
/// table, whose sig is already concrete). `keeps_receiver` says whether each sig still carries its
/// `self` slot: true for a USER struct/enum method (`fn m(self, …)`, the shape `method_call` strips
/// for hover), false for a `native struct` method, which the harvest stores receiverless
/// (`harvest_native_fn_sig`'s `skip_self`). The two shapes coexist in one `structs` table, so the
/// flag comes from the declaring kind, not from the sig.
fn push_methods(
    methods: &HashMap<String, FnSig>,
    map: &HashMap<String, Ty>,
    keeps_receiver: bool,
    out: &mut Vec<Member>,
) {
    for (name, sig) in methods {
        if is_module_private(name) {
            continue;
        }
        let inst = instantiate_method(sig, map);
        let ty = if keeps_receiver && !sig.is_static && !inst.params.is_empty() {
            fn_value_ty(&inst.receiverless())
        } else {
            fn_value_ty(&inst)
        };
        out.push(Member {
            name: name.clone(),
            display: ty.hover_display(),
            kind: if sig.is_static {
                MemberKind::Static
            } else {
                MemberKind::Method
            },
            doc: sig.hover_doc(),
        });
    }
}
