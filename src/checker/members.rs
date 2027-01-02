//! Checker: what may follow a `.`, for editor completion: `members_of_ty` for a value and
//! `members_of_type_head` for a type. Derived from the tables that already exist: `struct_shape` for
//! a struct/enum, the seeded native method table for a builtin receiver, and a module's published
//! `ModuleSig`. No per-type knowledge lives here beyond picking which table answers.

use super::resolve_type::{GenericArm, NamedArm};
use super::setup::{HeadBinding, TypeHead, TypeHeadKind};
use super::*;

/// What a [`Member`] is, for the editor to label it. One variant per table a name can come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    /// A struct field.
    Field,
    /// An instance method (a `self` receiver).
    Method,
    /// A static method, reached through the TYPE only (`List.from_iter`, `bytes.zeroed`).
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
    /// A module that a front file passes on.
    Module,
}

/// The placeholder name the editor's completion probes write at the cursor (see
/// [`crate::editor`]'s completion module): a member name after a dot, or a binder for a bare name. It
/// is the ONE name hidden from the probe's own list: a user binding that merely starts with the same
/// prefix is legal and must be offered.
pub const PROBE_BINDER: &str = "chezzi_completion";

/// One name that may follow `.`, as completion shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member<D = String> {
    pub name: String,
    /// The rendered signature / type, in the same form hover prints (`fn(x: int) -> int`, `int`).
    /// While the check runs, `D` is [`Shown`].
    pub display: D,
    pub kind: MemberKind,
    /// The member's own doc-comment, when it has one (a fn/method doc, a field has none).
    pub doc: Option<String>,
}

/// What an editor probe shows for a symbol, until the check ends. A later statement can complete a
/// local's type (`xs := []`, then `xs.push(1)`), so a probe keeps the type and only
/// [`Checker::shown_text`] makes its text.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Shown {
    Ty(Ty),
    /// A text that is not a type: a type's own name, or nothing.
    Text(String),
}

/// What the hover probe recorded; [`Checker::hover_hit`] makes the [`HoverHit`] once the check ends.
#[derive(Clone)]
pub(super) struct HoverRecord {
    pub(super) ty: Ty,
    pub(super) kind: HoverKind,
    pub(super) doc: Option<String>,
}

/// The result of a hover probe hit: the type inferred at the cursor, its classification and its doc.
#[derive(Clone)]
pub struct HoverHit {
    /// The inferred type rendered for display (`Ty::hover_display`), computed inside the checker:
    /// the renderer is crate-private there, and a caller has no other way to spell a type.
    pub display: String,
    pub kind: HoverKind,
    pub doc: Option<String>,
    /// The call structure when the hit is a function value (signature help), `None` otherwise.
    pub call: Option<CallSig>,
}

/// A function type's parameters split for signature help: each parameter rendered `name: type` (the
/// declaration's surface name when it has one), plus the return type. Built from the SAME `Ty` the
/// hover display renders, so the two can never disagree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSig {
    /// One entry per parameter, in declaration order.
    pub params: Vec<String>,
    /// The return type, rendered for display.
    pub ret: String,
}

impl CallSig {
    /// The signature of a bare `Ty::Func`, or `None` for anything else (a non-callable value).
    pub(super) fn of(ty: &Ty) -> Option<CallSig> {
        let Ty::Func {
            params,
            ret,
            labels,
            ..
        } = ty
        else {
            return None;
        };
        Some(CallSig {
            params: params
                .iter()
                .enumerate()
                .map(
                    |(i, p)| match labels.names.get(i).and_then(Option::as_ref) {
                        Some(name) => format!("{name}: {}", p.hover_display()),
                        None => p.hover_display(),
                    },
                )
                .collect(),
            ret: ret.hover_display(),
        })
    }
}

/// One parameter-name inlay hint: the argument's source position (1-based, as the checker records
/// spans) and the label (`name:`) the editor inserts before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamHint {
    pub line: u32,
    pub col: u32,
    pub label: String,
}

impl Checker {
    /// `t` as an editor shows it when the check ends: each variable is its type, or `?` if nothing
    /// bound it.
    fn shown_ty(&self, t: &Ty) -> Ty {
        super::tyvar::map_ty(&self.zonk(t), &mut |x| {
            matches!(x, Ty::Var(_)).then_some(Ty::Unknown)
        })
    }

    /// The one place a probe's type becomes text, called when the check ends.
    fn shown_text(&self, shown: Shown) -> String {
        match shown {
            Shown::Ty(t) => self.shown_ty(&t).hover_display(),
            Shown::Text(s) => s,
        }
    }

    pub(super) fn hover_hit(&self, r: HoverRecord) -> HoverHit {
        let ty = self.shown_ty(&r.ty);
        HoverHit {
            display: ty.hover_display(),
            kind: r.kind,
            doc: r.doc,
            call: CallSig::of(&ty),
        }
    }

    pub(super) fn shown_member(&self, m: Member<Shown>) -> Member {
        Member {
            name: m.name,
            display: self.shown_text(m.display),
            kind: m.kind,
            doc: m.doc,
        }
    }

    pub(super) fn shown_name(&self, n: NameHit<Shown>) -> NameHit {
        NameHit {
            name: n.name,
            kind: n.kind,
            display: self.shown_text(n.display),
        }
    }

    /// Every name that may follow `.` on a value of type `ty`, sorted by name (the tables are
    /// `HashMap`s, so the order would otherwise be random and completion would shuffle per keystroke).
    ///
    /// `_`-prefixed names are omitted (module-private, [`is_module_private`]). An empty result is the
    /// honest answer for a type with no members (a scalar without a table, a closure) — a
    /// caller must not read it as an error.
    ///
    /// Known limit: display is the DECLARED signature, so a generic receiver's element type reads as
    /// the table's parameter (`fn(v: T)` for `List[int].push`). Hover on the actual call shows the
    /// substituted type; substituting here would need a per-`Ty`-variant element extractor, which is
    /// the per-type knowledge this function deliberately does not carry.
    pub(super) fn members_of_ty(&self, ty: &Ty) -> Vec<Member<Shown>> {
        let mut out = Vec::new();
        match ty {
            Ty::Module(name) => {
                let mid = self.imported_modules.get(name);
                if let Some(sig) = mid.and_then(|id| self.module_sigs.get(id)) {
                    module_members(sig, &mut out);
                    let passed_on = sig.modules.iter().filter(|(_, m)| m.passed_on);
                    out.extend(passed_on.map(|(name, _)| Member {
                        name: name.clone(),
                        display: Shown::Text(String::new()),
                        kind: MemberKind::Module,
                        doc: None,
                    }));
                }
            }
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
                        display: Shown::Ty(subst(fty, &map)),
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
                // After the type's own members: the first of a name wins below.
                push_methods(&self.inherited_methods(ty), &map, true, &mut out);
            }
            // A variant is reached through the TYPE ([`Checker::members_of_type_head`]).
            Ty::Enum(key, _) => {
                if let Some(methods) = self.enum_methods_of(key) {
                    // A user enum's methods are ordinary `fn m(self, …)` sigs (receiver present).
                    push_methods(methods, &HashMap::new(), true, &mut out);
                }
                push_methods(&self.inherited_methods(ty), &HashMap::new(), true, &mut out);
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
            | Ty::Fd
            | Ty::Ptr
            | Ty::Width(_) => {
                if let Some(info) = BuiltinType::of(ty).and_then(|b| self.struct_shape(b.name())) {
                    // A builtin table is harvested with the receiver already stripped.
                    push_methods(&info.methods, &HashMap::new(), false, &mut out);
                }
            }
            // A carrier's methods (`unwrap`, `expect`); its variants are not user syntax.
            Ty::Option(_) | Ty::Result(..) => {
                if let Some(methods) = self.nominal_method_table(ty) {
                    push_methods(methods, &self.nominal_param_map(ty), true, &mut out);
                }
            }
            Ty::Protocol(key, args) => {
                let params = self
                    .protocol_shape(key)
                    .map(|p| p.type_params.clone())
                    .unwrap_or_default();
                let map = params.into_iter().zip(args.iter().cloned()).collect();
                push_methods(&self.protocol_methods(key), &map, true, &mut out);
            }
            Ty::Param(tname) => return self.members_of_type_param(tname, true),
            // No member table: a tuple has no names, and a closure has no declared members to offer.
            Ty::Func { .. } | Ty::Tuple(_) | Ty::Nil | Ty::Never | Ty::Unknown | Ty::Var(_) => {}
        }
        // `value.static_method()` is a type error.
        out.retain(|m| m.kind != MemberKind::Static);
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        out
    }

    /// Every name that may follow `.` on the TYPE `head` (`Shape.`, `Bx[int].`, `util.Config.`): an
    /// enum's variants, and each method, which a type path reads with its receiver first. A native
    /// type has static methods only, a protocol instance methods only (the checker rejects the other
    /// kind). Sorted and `_`-free like [`Checker::members_of_ty`].
    pub(super) fn members_of_type_head(&self, head: &TypeHead) -> Vec<Member<Shown>> {
        let mut out = Vec::new();
        let none = HashMap::new();
        match head.kind {
            TypeHeadKind::Struct => {
                if let Some(info) = self.struct_shape(&head.key) {
                    push_methods(&info.methods, &none, false, &mut out);
                    if info.origin == StructOrigin::User {
                        let ty = Ty::Struct(head.key.clone(), Vec::new());
                        push_methods(&self.inherited_methods(&ty), &none, false, &mut out);
                    } else {
                        out.retain(|m| m.kind == MemberKind::Static);
                    }
                }
            }
            TypeHeadKind::Enum => {
                for v in self.enums.get(&head.key).into_iter().flatten() {
                    if !is_module_private(v) {
                        out.push(Member {
                            name: v.clone(),
                            display: Shown::Text(String::new()),
                            kind: MemberKind::Variant,
                            doc: None,
                        });
                    }
                }
                if let Some(methods) = self.enum_methods_of(&head.key) {
                    push_methods(methods, &none, false, &mut out);
                }
                let ty = Ty::enum_ty(head.key.clone(), Vec::new());
                push_methods(&self.inherited_methods(&ty), &none, false, &mut out);
            }
            TypeHeadKind::Protocol => {
                push_methods(&self.protocol_methods(&head.key), &none, false, &mut out);
                out.retain(|m| m.kind != MemberKind::Static);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        out
    }

    /// The protocol defaults the struct or enum `ty` inherits.
    fn inherited_methods(&self, ty: &Ty) -> HashMap<String, FnSig> {
        self.protocols
            .values()
            .flat_map(|p| p.defaults.iter())
            .filter_map(|d| Some((d.name.clone(), self.default_method(ty, &d.name)?)))
            .collect()
    }

    /// Every method of the protocol `key`: its own, its defaults, and those of its parents.
    fn protocol_methods(&self, key: &str) -> HashMap<String, FnSig> {
        self.protocol_method_names(key)
            .into_iter()
            .filter_map(|n| self.protocol_method_sig(key, &n).map(|sig| (n, sig)))
            .collect()
    }

    /// The methods the bounds of the type parameter `tname` give it. A value (`x.`) has the instance
    /// methods; the parameter itself (`T.`) has the static ones too.
    fn members_of_type_param(&self, tname: &str, on_value: bool) -> Vec<Member<Shown>> {
        let mut out = Vec::new();
        for bound in self.type_params.get(tname).into_iter().flatten() {
            let methods = self.protocol_methods(&bound.name);
            push_methods(
                &methods,
                &self.bound_subst(tname, bound),
                on_value,
                &mut out,
            );
        }
        if on_value {
            out.retain(|m| m.kind != MemberKind::Static);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.dedup_by(|a, b| a.name == b.name);
        out
    }

    /// Is `name` the placeholder of an armed completion probe ([`members_at`], [`names_at`])?
    pub(super) fn is_placeholder(&self, name: &str) -> bool {
        self.placeholder_probe && name == PROBE_BINDER
    }

    /// The placeholder was reached and `members` may stand there. The rule of [`Self::record_names`]:
    /// the longest list wins (a closure body can be inferred once before its parameter types are
    /// known), and the last of two equal ones, because an earlier walk can be thrown away with the
    /// variables its types hold.
    fn record_members(&self, members: Vec<Member<Shown>>) {
        let mut result = self.members_result.borrow_mut();
        if result.as_ref().is_none_or(|old| old.len() <= members.len()) {
            *result = Some(members);
        }
    }

    /// Record what may follow the dot of the probe's `obj.<placeholder>`.
    pub(super) fn record_members_of(&mut self, obj: &Expr) {
        let members = if let ExprKind::Ident(n) = &obj.kind
            && matches!(self.head_binding(n), HeadBinding::TypeParam)
        {
            self.members_of_type_param(n, false)
        } else if let Some((head, _)) = self.peel_type_path(obj) {
            self.members_of_type_head(&head)
        } else {
            let ty = self.infer(obj);
            let ty = self.default_present_var(ty);
            self.members_of_ty(&ty)
        };
        self.record_members(members);
    }

    /// The same for a path that can only name a type of the module `mid`: `module.<placeholder>` in
    /// an annotation, or as a bound or a listed protocol (`protocols_only`).
    pub(super) fn record_module_types(&self, mid: &ModuleId, protocols_only: bool) {
        let Some(sig) = self.module_sigs.get(mid) else {
            return;
        };
        let mut members = Vec::new();
        module_members(sig, &mut members);
        members.retain(|m| {
            m.kind == MemberKind::Type
                && (!protocols_only || sig.protocol_defs.contains_key(&m.name))
        });
        members.sort_by(|a, b| a.name.cmp(&b.name));
        self.record_members(members);
    }

    /// The same for a name in the list of an import: what the module exports.
    pub(super) fn record_exports(&self, sig: &ModuleSig) {
        self.record_members(exports_of(sig));
    }

    /// The same for a match pattern, `Enum.<placeholder>` or `module.Enum.<placeholder>`.
    pub(super) fn record_pattern_members(&self, module: Option<&str>, qualifier: &str) {
        let head = match module {
            Some(m) => self.qualified_type_head(m, qualifier),
            None => self
                .self_type_head(qualifier)
                .or_else(|| self.bare_type_head(qualifier)),
        };
        if let Some(head) = head {
            let mut members = self.members_of_type_head(&head);
            members.retain(|m| m.kind == MemberKind::Variant);
            self.record_members(members);
        } else if let Some(mid) = self.imported_modules.get(qualifier) {
            self.record_module_types(mid, false);
        }
    }

    /// Record the names that may replace the placeholder at `place`. An expression can be inferred
    /// more than once, and a name out of scope in one pass is missing from its list: the longest list
    /// wins, and the last of two equal ones, whose types are the best known.
    pub(super) fn record_names(&self, place: NamePlace) {
        let names = self.names_for(place);
        let mut result = self.names_result.borrow_mut();
        if result
            .as_ref()
            .is_none_or(|old| old.names.len() <= names.len())
        {
            let bound = self.names_for(NamePlace::Value);
            *result = Some(NameList {
                names,
                place: Some(place),
                bound: bound.into_iter().map(|n| n.name).collect(),
            });
        }
    }

    /// Record the parameters in `slots` that the call `args` can still pass by name, when the
    /// placeholder is one of its arguments.
    pub(super) fn record_call_labels(&self, slots: &[crate::desugar::SlotSpec], args: &[Expr]) {
        if !self.placeholder_probe {
            return;
        }
        let named = self.call_ctx.as_ref().map_or(&[][..], |c| &c.named);
        let at = args
            .iter()
            .position(|a| a.kind.as_ident().is_some_and(|n| n == PROBE_BINDER));
        if at.is_none() && !named.iter().any(|(n, _)| n == PROBE_BINDER) {
            return;
        }
        let labels = slots
            .iter()
            .skip(at.unwrap_or(args.len()))
            .filter(|s| !s.is_variadic)
            .filter_map(|s| s.name.as_deref())
            .filter(|n| !named.iter().any(|(used, _)| used == n))
            .map(|n| NameHit {
                name: format!("{n}="),
                kind: NameKind::Label,
                display: Shown::Text(String::new()),
            })
            .collect();
        *self.labels_result.borrow_mut() = Some(labels);
    }

    /// Every name that may stand at `place`, sorted and deduped. A local's `display` is its type;
    /// the module tables' names carry none.
    fn names_for(&self, place: NamePlace) -> Vec<NameHit<Shown>> {
        let mut out: Vec<NameHit<Shown>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push = |name: &str, kind: NameKind, display: Shown| {
            // A local that a macro's code would shadow has a hidden spelling.
            let name = crate::base::provider_name::written_name(name);
            if name.is_empty()
                || name.contains(['$', '.'])
                || name == PROBE_BINDER
                || crate::ast::CarrierTemp::of(name).is_some()
                || crate::ast::test_block_name(name).is_some()
            {
                return;
            }
            if seen.insert(name.to_string()) {
                out.push(NameHit {
                    name: name.to_string(),
                    kind,
                    display,
                });
            }
        };
        if place == NamePlace::Value {
            for scope in &self.scopes {
                for (name, ty) in scope {
                    if !matches!(ty, Ty::Module(_)) {
                        push(name, NameKind::Local, Shown::Ty(ty.clone()));
                    }
                }
            }
            for name in self.functions.keys() {
                push(name, NameKind::Fn, Shown::Text(String::new()));
            }
            for b in crate::base::builtin::Builtin::ALL {
                // A module-owned builtin TYPE's constructor (`Shared`, `Atomic`, …) is not in scope
                // without its import; the global ones (`print`, `chr`, `List`, …) are.
                let owned = BuiltinType::from_name(b.name()).is_some_and(|t| t.owner().is_some());
                if !owned {
                    push(b.name(), NameKind::Fn, Shown::Text(String::new()));
                }
            }
        }
        if matches!(place, NamePlace::Value | NamePlace::Pattern) {
            for name in self.imported_variants.keys() {
                push(name, NameKind::Variant, Shown::Text(String::new()));
            }
        }
        for name in self.type_names() {
            // The type resolver says which of them a bare use reaches here.
            let arm = self.named_arm(&name);
            let shown = if place == NamePlace::Protocol {
                matches!(arm, NamedArm::Protocol(_)) || self.protocol_alias_key(&name).is_some()
            } else {
                // `List` and `Map` resolve with their type arguments only.
                !matches!(arm, NamedArm::Unknown)
                    || (1..=2).any(|n| !matches!(self.generic_arm(&name, n), GenericArm::Unknown))
            };
            if shown {
                push(&name, NameKind::Type, Shown::Text(String::new()));
            }
        }
        for name in self.imported_modules.keys() {
            push(name, NameKind::Module, Shown::Text(String::new()));
        }
        match place {
            NamePlace::Value => {
                for (kw, _) in crate::lexer::KEYWORDS {
                    push(kw, NameKind::Keyword, Shown::Text(String::new()));
                }
            }
            NamePlace::Type => {
                push("fn", NameKind::Keyword, Shown::Text(String::new()));
                if self.current_self_ty.is_some() {
                    push(
                        crate::lexer::SELF_KW,
                        NameKind::Keyword,
                        Shown::Text(String::new()),
                    );
                }
            }
            NamePlace::Pattern => {
                for kw in [crate::lexer::NONE, "true", "false"] {
                    push(kw, NameKind::Keyword, Shown::Text(String::new()));
                }
            }
            NamePlace::Protocol => {}
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

/// Where the placeholder of a bare-name probe stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamePlace {
    /// An expression: every visible name.
    Value,
    /// An annotation or a type argument: types, and modules that hold types.
    Type,
    /// A bound or a protocol list: protocols, and modules.
    Protocol,
    /// The head of a `match` pattern: types, modules and imported variants.
    Pattern,
}

/// [`module_members`], sorted.
pub(super) fn exports_of(sig: &ModuleSig) -> Vec<Member<Shown>> {
    let mut members = Vec::new();
    module_members(sig, &mut members);
    members.sort_by(|a, b| a.name.cmp(&b.name));
    members
}

/// A module's published surface: every exported slot (fn / value / const) and type.
fn module_members(sig: &ModuleSig, out: &mut Vec<Member<Shown>>) {
    for (n, m) in &sig.members {
        if is_module_private(n) || crate::ast::test_block_name(n).is_some() {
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
            display: Shown::Ty(m.ty.clone()),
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
            display: Shown::Text(n.clone()),
            kind: MemberKind::Type,
            doc: None,
        });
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
    out: &mut Vec<Member<Shown>>,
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
            display: Shown::Ty(ty),
            kind: if sig.is_static {
                MemberKind::Static
            } else {
                MemberKind::Method
            },
            doc: sig.hover_doc(),
        });
    }
}
