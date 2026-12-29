//! `@generated_by` member generation: which protocol members a module marks, the `std.meta` view a
//! marked type and signature are rendered to, and the `FnDecl` a derive's expression becomes.
//!
//! Split out of `macro_expand.rs` to keep that file under its topic cap; `super::*` is the parent
//! module (the constructor helpers and `err` live there).

use super::*;
use crate::base::provider_name::{module_name, split_module_name};

// ----- generated members: `@generated_by` -----------------------------------------------

/// One marked protocol member to derive: the declaring module and protocol name (its identity), the
/// protocol's type-parameter names, the member signature, and the macro name.
pub(super) struct GenMember {
    protocol: String,
    /// The module that DECLARES the protocol (and usually the macro): the macro name resolves in
    /// this module's scope, not the entry's (D40).
    home: usize,
    /// The protocol's own type parameters (names + bounds), in declaration order. A type that lists
    /// the protocol instantiates them (`G[int]`), so the generated signature substitutes them.
    type_params: Vec<TypeParam>,
    sig: MethodSig,
    macro_name: String,
}

/// The module's `std.meta` spellings, resolved on demand: a job only needs the constructors it
/// actually builds (a fieldless struct never builds a `Field`).
pub(super) struct MetaNames<'a> {
    pub(super) stmts: &'a [Stmt],
}

/// Which declaration a generated-member job derives for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
    Struct { module: usize, stmt: usize },
    Enum { module: usize, stmt: usize },
}

impl Target {
    fn module(self) -> usize {
        match self {
            Target::Struct { module, .. } | Target::Enum { module, .. } => module,
        }
    }
}

/// Every top-level statement of every user module, as (module, index, statement), dependencies first.
fn user_stmts(graph: &ModuleGraph) -> impl Iterator<Item = (usize, usize, &Stmt)> {
    graph
        .modules
        .iter()
        .enumerate()
        .filter(|(_, m)| !m.is_std())
        .flat_map(|(module, m)| {
            let stmts = m.ast.stmts.iter().enumerate();
            stmts.map(move |(stmt, s)| (module, stmt, s))
        })
}

/// The span a generated-member report line carries (D42): a same-module marking reports at its
/// signature span (today's line, byte for byte); a marking in another module reports at the
/// type's name span, because the report is about the entry file and a dep span's line/col
/// would sort and read as if it belonged there.
fn report_span(at: &GenMember, type_span: Span, entry: usize) -> Span {
    if at.home == entry {
        at.sig.name_span
    } else {
        type_span
    }
}

/// Expand every `@generated_by(m)` protocol member.
///
/// For each struct or enum of a user module that lists the protocol and has no method of the
/// member's name, `m` runs with the member signature and the struct item as `std.meta` values.
/// The expression it returns becomes the body of a real method on the struct, so the checker
/// sees an ordinary implementation and the protocol conformance is unchanged. A user-written
/// method of the same name wins (plan D8). A PARENT's generated member triggers from the type's
/// own listing of that parent: the checker forces every parent to be listed
/// (`src/checker/hoist.rs`), so no transitive-closure walk exists. The type's protocol LIST order
/// decides which of two same-name members supplies the body.
pub(super) fn expand_generated_members(
    graph: &mut ModuleGraph,
    entry: usize,
    calls: &mut Calls,
    fresh: &mut Fresh,
    entries: &mut Vec<(Span, String)>,
    with_source: bool,
) -> Result<(), ResolveError> {
    // A marking may live in any module (T1, D39): collect them all, the ENTRY first so a
    // same-module marking keeps today's first-match order. Which marking a listing triggers is
    // decided by identity below (T2): declaring module plus declared name.
    let mut marked: Vec<GenMember> = Vec::new();
    for home in std::iter::once(entry).chain((0..graph.modules.len()).filter(|&i| i != entry)) {
        marked.extend(marked_members(&graph.modules[home].ast.stmts, home)?);
    }
    if marked.is_empty() {
        return Ok(());
    }
    // The keyed protocol facts double as the resolver's own-declaration index (T2).
    let table = protocols(graph);
    // Plan the jobs: a struct or enum that lists the protocol and lacks the member. The first
    // marked member of a name wins, so two protocols cannot both splice the same method.
    let mut jobs: Vec<(Target, usize, Vec<Type>)> = Vec::new();
    let mut planned: HashSet<(Target, String)> = HashSet::new();
    for (module, idx, stmt) in user_stmts(graph) {
        let (target, protocols, methods) = match &stmt.kind {
            StmtKind::Struct {
                protocols, methods, ..
            } => (Target::Struct { module, stmt: idx }, protocols, methods),
            StmtKind::Enum {
                protocols, methods, ..
            } => (Target::Enum { module, stmt: idx }, protocols, methods),
            StmtKind::Let { .. }
            | StmtKind::Assign { .. }
            | StmtKind::Fn(_)
            | StmtKind::Protocol { .. }
            | StmtKind::TypeAlias { .. }
            | StmtKind::If { .. }
            | StmtKind::For { .. }
            | StmtKind::While { .. }
            | StmtKind::Match { .. }
            | StmtKind::Return(_)
            | StmtKind::Yield(_)
            | StmtKind::Defer(_)
            | StmtKind::Parallel { .. }
            | StmtKind::Spawn(_)
            | StmtKind::Wait { .. }
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Import(_)
            | StmtKind::Extern { .. }
            | StmtKind::Native(_)
            | StmtKind::NativeStruct { .. }
            | StmtKind::NativeEnum { .. }
            | StmtKind::NativeType { .. }
            | StmtKind::Assert { .. }
            | StmtKind::Expr(_) => continue,
        };
        // Walk the TYPE's protocol list, not the module's marked members: the type's own order is
        // what "first listed wins" means, so `planned` picks the first LISTED protocol that offers
        // a member rather than the first one declared in the module.
        for lp in protocols.iter() {
            // Resolve the listing spelling in the TYPE's module to its identity (declaring
            // module, declared name) and compare it with each marking's own identity (T2, D39):
            // an alias or dotted spelling triggers the imported marking, and a same-named local
            // protocol never does. An unresolvable spelling is not a trigger.
            let Some(listed) = resolve_listed_protocol(graph, &table, module, &lp.bound.name)
            else {
                continue;
            };
            for (j, g) in marked.iter().enumerate() {
                if graph.modules[g.home].id != listed.0 || g.protocol != listed.1 {
                    continue;
                }
                if methods.iter().any(|m| m.name == g.sig.name) {
                    continue;
                }
                if planned.insert((target, g.sig.name.clone())) {
                    jobs.push((target, j, lp.bound.args.clone()));
                }
            }
        }
    }
    if jobs.is_empty() {
        return Ok(());
    }
    // Every (target, name) the type already defines: a user-written method, plus each member an
    // earlier planned job spliced. One dedupe across the whole expansion, so a returned helper
    // never overwrites the user's method (D8) or an earlier job's member.
    let mut defined: HashSet<(Target, String)> = HashSet::new();
    for (module, idx, stmt) in user_stmts(graph) {
        let (target, methods) = match &stmt.kind {
            StmtKind::Struct { methods, .. } => (Target::Struct { module, stmt: idx }, methods),
            StmtKind::Enum { methods, .. } => (Target::Enum { module, stmt: idx }, methods),
            StmtKind::Let { .. }
            | StmtKind::Assign { .. }
            | StmtKind::Fn(_)
            | StmtKind::Protocol { .. }
            | StmtKind::TypeAlias { .. }
            | StmtKind::If { .. }
            | StmtKind::For { .. }
            | StmtKind::While { .. }
            | StmtKind::Match { .. }
            | StmtKind::Return(_)
            | StmtKind::Yield(_)
            | StmtKind::Defer(_)
            | StmtKind::Parallel { .. }
            | StmtKind::Spawn(_)
            | StmtKind::Wait { .. }
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Import(_)
            | StmtKind::Extern { .. }
            | StmtKind::Native(_)
            | StmtKind::NativeStruct { .. }
            | StmtKind::NativeEnum { .. }
            | StmtKind::NativeType { .. }
            | StmtKind::Assert { .. }
            | StmtKind::Expr(_) => continue,
        };
        for m in methods {
            defined.insert((target, m.name.clone()));
        }
    }
    // Run every job against the untouched graph first: running borrows the graph, so the item
    // cannot be mutated while its macro runs. Splice after all runs. Jobs that use the SAME derive
    // macro share one runner program (productionization item 4), so a 3-member derive is one compile.
    let mut generated: Vec<(Target, FnDecl, Span)> = Vec::new();
    {
        let names = MetaNames {
            stmts: &graph.modules[entry].ast.stmts,
        };
        struct Plan {
            target: Target,
            marked: usize,
            sig: Expr,
            item: Expr,
            driver: String,
            /// The protocol signature with its type parameters substituted by the listing's
            /// arguments. The generated method uses THIS, not the raw `sig` view the macro saw.
            bound: MethodSig,
            /// Receiver `where` bounds to carry onto the generated `FnDecl` (owner-param arguments).
            where_bounds: Vec<TypeParam>,
            /// Protocol parameter name → listing argument, for a whole-member result too.
            map: HashMap<String, Type>,
            /// The type's name span: a dep marking's report line carries it (D42).
            type_span: Span,
        }
        let mut plans: Vec<Plan> = Vec::new();
        for (target, j, args) in jobs {
            let g = &marked[j];
            let (item, owner_tps, type_span) = match target {
                Target::Struct { module, stmt } => {
                    let (name, type_params, fields, span, attrs, doc) =
                        struct_decl(&graph.modules[module], stmt);
                    let view =
                        struct_view(&name, &type_params, &fields, span, &attrs, &doc, &names)?;
                    (names.item("Struct", view, span)?, type_params, span)
                }
                Target::Enum { module, stmt } => {
                    let (name, type_params, variants, span, attrs, doc) =
                        enum_decl(&graph.modules[module], stmt);
                    let view =
                        enum_view(&name, &type_params, &variants, span, &attrs, &doc, &names)?;
                    (names.item("Enum", view, span)?, type_params, span)
                }
            };
            let sig = member_view(&g.sig, &g.type_params, None, &names)?;
            let (bound, where_bounds, map) = bind_sig(&g.sig, &g.type_params, &args, &owner_tps);
            plans.push(Plan {
                target,
                marked: j,
                sig,
                item,
                driver: format!("$macro_gen_{}_{}", driver_tag(target), g.sig.name),
                bound,
                where_bounds,
                map,
                type_span,
            });
        }
        // Group by the macro's DECLARING module and spelling, first-seen order, so results pair
        // back by plan index. Two modules may each own a macro with the same name; one runner
        // program serves one module's macro.
        let mut groups: Vec<((usize, String), Vec<usize>)> = Vec::new();
        for (i, p) in plans.iter().enumerate() {
            let at = &marked[p.marked];
            let key = (at.home, at.macro_name.clone());
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, idxs)) => idxs.push(i),
                None => groups.push((key, vec![i])),
            }
        }
        let mut results: Vec<Option<(Decoded, Vec<String>)>> = plans.iter().map(|_| None).collect();
        for ((home, name), idxs) in groups {
            let first = &plans[idxs[0]];
            let g0 = &marked[first.marked];
            // Resolve in the MARKING's module: the macro is its sibling or its own `from`-import.
            let m = resolve_macro(graph, home, &name, g0.sig.name_span)?;
            // A driver always lives in the ENTRY, so another module's macro is bound there by a
            // synthesized `from`-import (D43). A module-private (`_`) name is not importable — the
            // checker drops it from the module's export record — so the alias would surface as an
            // incomprehensible "unknown name `$macro_call_…`"; refuse it here, in the marking's
            // own words, instead.
            if home != entry && crate::checker::is_module_private(&m.decl_name) {
                return Err(err(
                    g0.sig.name_span,
                    format!(
                        "the macro `{}` in `@generated_by` is module-private: a marking in another \
                         module must name a public macro (drop the leading `_`)",
                        m.decl_name
                    ),
                ));
            }
            let batch: Vec<Job> = idxs
                .iter()
                .map(|&i| Job {
                    span: marked[plans[i].marked].sig.name_span,
                    module: plans[i].target.module(),
                    args: vec![plans[i].sig.clone(), plans[i].item.clone()],
                })
                .collect();
            let values = run_batch(
                graph,
                entry,
                &m,
                &name,
                g0.sig.name_span,
                &batch,
                &first.driver,
                fresh,
                with_source,
                // A generated member's view is an `std.meta.Item`: bind `Item` under its
                // unspellable alias for the driver (a call batch never builds one).
                true,
                false,
            )?;
            for (&i, value) in idxs.iter().zip(values) {
                let at = &marked[plans[i].marked];
                // A member list reports one line per SPLICED member, after the dedupe below; a
                // body-only result keeps its single line here (today's shape byte for byte).
                if plans[i].target.module() == entry && !matches!(value.0, Decoded::Members(_)) {
                    let source = value.1.join("\n");
                    if !source.is_empty() {
                        let span = report_span(at, plans[i].type_span, entry);
                        entries.push((
                            span,
                            format!(
                                "{}:{} @generated_by({}) {} -> {}",
                                span.line, span.col, name, at.sig.name, source
                            ),
                        ));
                    }
                }
                results[i] = Some(value);
            }
        }
        for (i, p) in plans.iter().enumerate() {
            let (result, sources) = results[i].take().expect("every plan produced a result");
            let at = &marked[p.marked];
            let target = p.target;
            let from = report_span(at, p.type_span, entry);
            match result {
                Decoded::Expr(e) => {
                    let decl = generated_method(&p.bound, &p.where_bounds, Decoded::Expr(e));
                    if defined.insert((target, decl.name.clone())) {
                        generated.push((target, decl, from));
                    }
                }
                Decoded::Block(stmts) => {
                    let decl = generated_method(&p.bound, &p.where_bounds, Decoded::Block(stmts));
                    if defined.insert((target, decl.name.clone())) {
                        generated.push((target, decl, from));
                    }
                }
                Decoded::Member(_) => {
                    unreachable!("decode_lines aggregates members before the splice")
                }
                Decoded::Attr(_) | Decoded::Attrs(_) => {
                    return Err(err(
                        at.sig.name_span,
                        format!(
                            "`@{}` returns an attribute; a `@generated_by` macro returns an \
                             expression or members",
                            at.macro_name
                        ),
                    ));
                }
                Decoded::Decls(_) => {
                    return Err(err(
                        at.sig.name_span,
                        format!(
                            "`@{}` returns declarations, which only a macro above a `fn` may do; a \
                             `@generated_by` macro returns an expression or members",
                            at.macro_name
                        ),
                    ));
                }
                Decoded::Members(members) => {
                    // A name written twice in ONE result is refused even when the type already
                    // defines it: the macro's own list must be unambiguous (D36, D29's rule).
                    let mut seen: HashSet<String> = HashSet::new();
                    for m in &members {
                        if !seen.insert(m.name.clone()) {
                            return Err(err(
                                at.sig.name_span,
                                format!(
                                    "`@{}` returned a member named `{}` twice: a generated \
                                     member list has one member per name",
                                    at.macro_name, m.name
                                ),
                            ));
                        }
                    }
                    // Result order, first-wins across the whole expansion: the marked member (or
                    // any helper) is skipped when the type already defines that name.
                    for (k, m) in members.iter().enumerate() {
                        if !defined.insert((target, m.name.clone())) {
                            continue;
                        }
                        if with_source
                            && target.module() == entry
                            && let Some(source) = sources.get(k)
                            && !source.is_empty()
                        {
                            entries.push((
                                from,
                                format!(
                                    "{}:{} @generated_by({}) {} -> {}",
                                    from.line, from.col, at.macro_name, m.name, source
                                ),
                            ));
                        }
                        let decl = spliced_member(m, &p.map, &p.where_bounds)?;
                        generated.push((target, decl, from));
                    }
                }
            }
        }
    }
    let modules: Vec<usize> = generated.iter().map(|(t, ..)| t.module()).collect();
    for (target, decl, from) in generated {
        let mut code = vec![Stmt {
            span: decl.name_span,
            kind: StmtKind::Fn(decl),
        }];
        let written = calls.written(from);
        calls.enter(written, &mut code)?;
        let Some(StmtKind::Fn(decl)) = code.pop().map(|s| s.kind) else {
            unreachable!("built above")
        };
        match target {
            Target::Struct { module, stmt } => {
                if let StmtKind::Struct { methods, .. } =
                    &mut graph.modules[module].ast.stmts[stmt].kind
                {
                    methods.push(decl);
                }
            }
            Target::Enum { module, stmt } => {
                if let StmtKind::Enum { methods, .. } =
                    &mut graph.modules[module].ast.stmts[stmt].kind
                {
                    methods.push(decl);
                }
            }
        }
    }
    names::settle(graph, modules, fresh);
    Ok(())
}

fn driver_tag(target: Target) -> String {
    match target {
        Target::Struct { module, stmt } => format!("{module}s{stmt}"),
        Target::Enum { module, stmt } => format!("{module}e{stmt}"),
    }
}

fn struct_decl(
    module: &crate::resolver::LoadedModule,
    idx: usize,
) -> (
    String,
    Vec<TypeParam>,
    Vec<crate::ast::Field>,
    Span,
    Vec<Attr>,
    Option<String>,
) {
    let StmtKind::Struct {
        name,
        type_params,
        fields,
        name_span,
        attrs,
        doc,
        ..
    } = &module.ast.stmts[idx].kind
    else {
        unreachable!("a struct job holds a struct index")
    };
    (
        name.clone(),
        type_params.clone(),
        fields.clone(),
        *name_span,
        attrs.clone(),
        doc.clone(),
    )
}

fn enum_decl(
    module: &crate::resolver::LoadedModule,
    idx: usize,
) -> (
    String,
    Vec<TypeParam>,
    Vec<crate::ast::Variant>,
    Span,
    Vec<Attr>,
    Option<String>,
) {
    let StmtKind::Enum {
        name,
        type_params,
        variants,
        name_span,
        attrs,
        doc,
        ..
    } = &module.ast.stmts[idx].kind
    else {
        unreachable!("an enum job holds an enum index")
    };
    (
        name.clone(),
        type_params.clone(),
        variants.clone(),
        *name_span,
        attrs.clone(),
        doc.clone(),
    )
}

/// The `@generated_by` members a module's protocol declarations mark. `home` is the module the
/// statements came from: it owns the macro each marking names.
pub(super) fn marked_members(stmts: &[Stmt], home: usize) -> Result<Vec<GenMember>, ResolveError> {
    let mut marked = Vec::new();
    for stmt in stmts {
        let StmtKind::Protocol {
            name,
            type_params,
            methods,
            ..
        } = &stmt.kind
        else {
            continue;
        };
        for m in methods {
            let mut generated = m.attrs.iter().filter(|a| a.name == "generated_by");
            let Some(attr) = generated.next() else {
                continue;
            };
            // One body per member: two macros would race to splice the same method, and "first
            // wins" made the result depend on attribute order.
            if let Some(second) = generated.next() {
                return Err(err(
                    second.span,
                    format!(
                        "`@generated_by` is written once per member: `{}` already has one",
                        m.name
                    ),
                ));
            }
            marked.push(GenMember {
                protocol: name.clone(),
                home,
                type_params: type_params.clone(),
                sig: m.clone(),
                macro_name: generated_macro_name(attr)?,
            });
        }
    }
    Ok(marked)
}

/// The macro named by `@generated_by(m)`: exactly one bare name.
fn generated_macro_name(attr: &Attr) -> Result<String, ResolveError> {
    match attr.args.as_slice() {
        [] => Err(err(
            attr.name_span,
            "`@generated_by` needs a macro name: `@generated_by(derive_x)`".to_string(),
        )),
        [arg] => {
            if let ExprKind::Ident(n) = &arg.kind {
                Ok(n.clone())
            } else {
                Err(err(
                    arg.span,
                    "`@generated_by` takes a bare macro name (`@generated_by(derive_x)`); import a \
                     macro from another module by name to use it here"
                        .to_string(),
                ))
            }
        }
        _ => Err(err(
            attr.span,
            "`@generated_by` takes exactly one macro name".to_string(),
        )),
    }
}

impl<'a> MetaNames<'a> {
    /// This module's spelling of one `std.meta` member. A module with no `std.meta` import falls
    /// back to the runner's unspellable `$meta` alias: the views are built for the DRIVER, which
    /// lives in the entry, and the expander injects that alias into the entry whenever a driver
    /// (a call) exists. That is what lets a user import only the PROTOCOL from a dep/std module
    /// (T1) instead of also importing `std.meta`'s views.
    pub(super) fn get(&self, member: &str) -> Result<String, ResolveError> {
        Ok(crate::desugar::meta_member_name(self.stmts, member)
            .unwrap_or_else(|| format!("{META_ALIAS}.{member}")))
    }

    /// Wrap a concrete view as `Item.Struct(view)` / `Item.Enum(view)`.
    ///
    /// Deliberately a VARIANT CONSTRUCTOR, not a call to a helper fn in `std.meta`: a synthesized
    /// call to a module FUNCTION in the driver node compiles as a module-member read (the checker
    /// records `ModuleMember`, and no module object holds a fn), so it would fault at run time with
    /// "None is not callable". A variant constructor resolves structurally, like `Struct(...)`.
    /// [`runner_module`] guarantees the bare `Item` binding.
    fn item(&self, variant: &str, view: Expr, span: Span) -> Result<Expr, ResolveError> {
        Ok(ctor(&format!("{ITEM_ALIAS}.{variant}"), vec![view], span))
    }
}

/// `std.meta.Struct(name, [type_params], [fields], span, [attrs], doc)` for a struct declaration.
fn struct_view(
    name: &str,
    type_params: &[TypeParam],
    fields: &[crate::ast::Field],
    span: Span,
    attrs: &[Attr],
    doc: &Option<String>,
    names: &MetaNames,
) -> Result<Expr, ResolveError> {
    let mut field_values = Vec::with_capacity(fields.len());
    for f in fields {
        // `Field` is only spelled when a field is actually built.
        let field = names.get("Field")?;
        let ty = type_expr(&f.ty, f.name_span, names)?;
        field_values.push(ctor(
            &field,
            vec![
                str_lit(&f.name, f.name_span),
                ty,
                attr_list(&f.attrs, f.name_span, names)?,
                span_value(f.name_span, names)?,
                doc_str(f.doc.as_deref(), f.name_span),
                default_value(f),
            ],
            f.name_span,
        ));
    }
    let list = Expr::new(ExprKind::List(field_values, None), span);
    let tps = name_list(type_params, span);
    let strukt = names.get("Struct")?;
    Ok(ctor(
        &strukt,
        vec![
            str_lit(name, span),
            tps,
            list,
            span_value(span, names)?,
            attr_list(attrs, span, names)?,
            doc_str(doc.as_deref(), span),
        ],
        span,
    ))
}

/// `std.meta.Enum(name, [type_params], [variants], span, [attrs], doc)` for an enum declaration.
fn enum_view(
    name: &str,
    type_params: &[TypeParam],
    variants: &[crate::ast::Variant],
    span: Span,
    attrs: &[Attr],
    doc: &Option<String>,
    names: &MetaNames,
) -> Result<Expr, ResolveError> {
    let mut variant_values = Vec::with_capacity(variants.len());
    for v in variants {
        let mut payload = Vec::with_capacity(v.payload.len());
        for t in &v.payload {
            payload.push(type_expr(t, v.name_span, names)?);
        }
        let payload = Expr::new(ExprKind::List(payload, None), v.name_span);
        let variant = names.get("Variant")?;
        variant_values.push(ctor(
            &variant,
            vec![
                str_lit(&v.name, v.name_span),
                payload,
                attr_list(&v.attrs, v.name_span, names)?,
                span_value(v.name_span, names)?,
                doc_str(v.doc.as_deref(), v.name_span),
            ],
            v.name_span,
        ));
    }
    let list = Expr::new(ExprKind::List(variant_values, None), span);
    let tps = name_list(type_params, span);
    let enm = names.get("Enum")?;
    Ok(ctor(
        &enm,
        vec![
            str_lit(name, span),
            tps,
            list,
            span_value(span, names)?,
            attr_list(attrs, span, names)?,
            doc_str(doc.as_deref(), span),
        ],
        span,
    ))
}

/// A field default's view: `None`, or the default captured as a macro argument is.
fn default_value(f: &crate::ast::Field) -> Expr {
    let span = f.name_span;
    let Some(e) = &f.default else {
        return Expr::new(ExprKind::NoneLit, span);
    };
    some(quote_expr(e, f.default_source.clone()), span)
}

/// `?e`.
pub(super) fn some(e: Expr, span: Span) -> Expr {
    let (op, expr) = (crate::ast::UnaryOp::Wrap, Box::new(e));
    Expr::new(ExprKind::Unary { op, expr }, span)
}

/// A doc-comment view value: the doc text, or `""` when the declaration has none.
fn doc_str(doc: Option<&str>, span: Span) -> Expr {
    str_lit(doc.unwrap_or(""), span)
}

/// `["T", "U"]` from a declaration's type parameters.
fn name_list(type_params: &[TypeParam], span: Span) -> Expr {
    string_list(type_params.iter().map(|t| t.name.clone()).collect(), span)
}

/// `[a, b]` as a `List[str]` value of string literals.
fn string_list(items: Vec<String>, span: Span) -> Expr {
    let values: Vec<Expr> = items.into_iter().map(|s| str_lit(&s, span)).collect();
    Expr::new(ExprKind::List(values, None), span)
}

/// `[Attr(name, [args…]), …]`; each arg's text comes from `(<@quote: arg>).to_source()`.
pub(super) fn attr_list(
    attrs: &[Attr],
    span: Span,
    names: &MetaNames,
) -> Result<Expr, ResolveError> {
    let mut values = Vec::with_capacity(attrs.len());
    for a in attrs {
        let args: Vec<Expr> = quote_args(&a.args, &a.arg_sources)?
            .into_iter()
            .map(|arg| to_source_call(arg, span))
            .collect();
        let list = Expr::new(ExprKind::List(args, None), a.name_span);
        values.push(ctor(
            &names.get("Attr")?,
            vec![str_lit(&a.name, a.name_span), list],
            span,
        ));
    }
    Ok(Expr::new(ExprKind::List(values, None), span))
}

fn to_source_call(quoted: Expr, span: Span) -> Expr {
    let callee = Expr::new(
        ExprKind::Field {
            obj: Box::new(quoted),
            name: "to_source".to_string(),
            name_span: span,
        },
        span,
    );
    Expr::new(
        ExprKind::Call {
            callee: Box::new(callee),
            args: Vec::new(),
            named: Vec::new(),
            type_args: Vec::new(),
            bracket: None,
        },
        span,
    )
}

/// What the view of a `fn` has and that of a protocol member has not, each part as a `std.meta` value.
pub(super) struct FnView<'a> {
    /// The bounds of its `where` clause.
    pub(super) where_bounds: &'a [TypeParam],
    /// The `Expr?` of each parameter.
    pub(super) defaults: Vec<Expr>,
    pub(super) body: Expr,
    pub(super) attrs: Expr,
    pub(super) run: Expr,
    pub(super) code: Expr,
}

/// `std.meta.Member(name, [params], ret, [type_params], [where_bounds], body, span, doc)` for a
/// protocol member signature, and with `home, attrs, run, code` for a `fn`. A generic protocol's parameters
/// are in scope in every member, so its `type_params`/`where_bounds` are rendered from the protocol
/// header's own AST `TypeParam`s (no text round-trip on this, the INPUT, side).
pub(super) fn member_view(
    sig: &MethodSig,
    type_params: &[TypeParam],
    of_fn: Option<FnView>,
    names: &MetaNames,
) -> Result<Expr, ResolveError> {
    let none = || Expr::new(ExprKind::NoneLit, sig.name_span);
    let (where_bounds, defaults, body, rest) = match of_fn {
        Some(f) => {
            let rest = vec![int_lit(0, sig.name_span), f.attrs, f.run, f.code];
            (f.where_bounds, f.defaults, f.body, rest)
        }
        None => (&[][..], Vec::new(), none(), Vec::new()),
    };
    let mut defaults = defaults.into_iter();
    let mut params = Vec::with_capacity(sig.params.len());
    for p in &sig.params {
        let param = names.get("Param")?;
        params.push(ctor(
            &param,
            vec![
                str_lit(&p.name, p.name_span),
                type_expr_opt(p.ty.as_ref(), p.name_span, names)?,
                span_value(p.name_span, names)?,
                defaults.next().unwrap_or_else(none),
                Expr::new(ExprKind::Bool(p.is_variadic), p.name_span),
            ],
            p.name_span,
        ));
    }
    let params = Expr::new(ExprKind::List(params, None), sig.name_span);
    let ret = type_expr_opt(sig.ret.as_ref(), sig.name_span, names)?;
    let tp_names = name_list(type_params, sig.name_span);
    let where_bounds = string_list(bound_texts(type_params, where_bounds), sig.name_span);
    let member = names.get("Member")?;
    let mut args = vec![
        str_lit(&sig.name, sig.name_span),
        params,
        ret,
        tp_names,
        where_bounds,
        body,
        span_value(sig.name_span, names)?,
        doc_str(sig.doc.as_deref(), sig.name_span),
    ];
    args.extend(rest);
    Ok(ctor(&member, args, sig.name_span))
}

/// `std.meta.Member.where_bounds` of a declaration: the bounds in its `[…]`, then those after `where`.
pub(super) fn bound_texts(type_params: &[TypeParam], where_bounds: &[TypeParam]) -> Vec<String> {
    let bounded = type_params.iter().filter(|t| !t.bounds.is_empty());
    bounded.chain(where_bounds).map(type_param_text).collect()
}

fn type_expr(t: &Type, span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    let text = type_source(t);
    let ty = names.get("TypeExpr")?;
    Ok(ctor(
        &ty,
        vec![str_lit(&text, span), span_value(span, names)?],
        span,
    ))
}

fn type_expr_opt(t: Option<&Type>, span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    match t {
        Some(t) => type_expr(t, span, names),
        // A member with no return type is void: spell it as the void type, like `Type::Nil`.
        None => {
            let ty = names.get("TypeExpr")?;
            Ok(ctor(
                &ty,
                vec![str_lit(crate::lexer::UNIT, span), span_value(span, names)?],
                span,
            ))
        }
    }
}

/// Substitute a protocol's type-parameter names in a signature's parameter/return types with the
/// type's LISTING arguments (`struct S(P[int])` → `T := int`; `struct B[T](P[T])` → `T := T`).
///
/// The returned `where_bounds` carry the owner's `TypeParam` for each argument that is one of the
/// owner's own parameter names (a receiver bound; concrete arguments need none). This is the ONE
/// substitution both generated paths use; a non-generic protocol has an empty map and is identity.
fn bind_sig(
    sig: &MethodSig,
    proto_params: &[TypeParam],
    args: &[Type],
    owner_params: &[TypeParam],
) -> (MethodSig, Vec<TypeParam>, HashMap<String, Type>) {
    let map: HashMap<String, Type> = proto_params
        .iter()
        .map(|p| p.name.clone())
        .zip(args.iter().cloned())
        .collect();
    if map.is_empty() {
        return (sig.clone(), Vec::new(), map);
    }
    let mut bound = sig.clone();
    for p in bound.params.iter_mut() {
        if let Some(t) = &p.ty {
            p.ty = Some(bind_type(t, &map));
        }
    }
    bound.ret = bound.ret.as_ref().map(|t| bind_type(t, &map));
    let where_bounds = receiver_bounds(proto_params, args, owner_params);
    (bound, where_bounds, map)
}

/// The owner `TypeParam`s to carry as receiver bounds: a protocol parameter WITH bounds whose
/// listing argument is one of the owner's own parameters (`struct B[T: Schema](G[T])`). Concrete
/// arguments need no bound.
fn receiver_bounds(
    proto_params: &[TypeParam],
    args: &[Type],
    owner_params: &[TypeParam],
) -> Vec<TypeParam> {
    let mut out = Vec::new();
    for (param, arg) in proto_params.iter().zip(args) {
        if param.bounds.is_empty() {
            continue;
        }
        let Type::Named { name, .. } = arg else {
            continue;
        };
        if let Some(tp) = owner_params.iter().find(|tp| &tp.name == name) {
            out.push(tp.clone());
        }
    }
    out
}

/// The one AST `Type` substitution: a bare name in `map` is replaced by its argument, recursively
/// through every compound shape.
fn bind_type(t: &Type, map: &HashMap<String, Type>) -> Type {
    match t {
        Type::Named { name, .. } => map.get(name).cloned().unwrap_or_else(|| t.clone()),
        Type::Qualified { module, name, args } => Type::Qualified {
            module: module.clone(),
            name: name.clone(),
            args: args.iter().map(|a| bind_type(a, map)).collect(),
        },
        Type::Generic(head, args, span) => Type::Generic(
            head.clone(),
            args.iter().map(|a| bind_type(a, map)).collect(),
            *span,
        ),
        Type::Func {
            params,
            ret,
            labels,
            variadic,
        } => Type::Func {
            params: params.iter().map(|p| bind_type(p, map)).collect(),
            ret: Box::new(bind_type(ret, map)),
            labels: labels.clone(),
            variadic: *variadic,
        },
        Type::Tuple(ts) => Type::Tuple(ts.iter().map(|t| bind_type(t, map)).collect()),
        Type::Nil(span) => Type::Nil(*span),
    }
}

/// The method a `@generated_by` member becomes: the (already bound) protocol signature with the
/// macro's result as its body.
///
/// An expression result keeps the shape it always had: a void member evaluates it as a statement,
/// every other member returns it. A statement-list result (`Decoded::Block`) becomes the body
/// as-is; a trailing `Plain` expression becomes the return when the member has a return type (the
/// same rule a lone expression gets), and a trailing `Ret` stays a return.
///
/// `where_bounds` are RECEIVER bounds (`T: Schema` naming the owner's param), never the method's own
/// `type_params`: a generated method that declared its own params could not witness a protocol
/// requirement (`Checker::method_matches`).
fn generated_method(sig: &MethodSig, where_bounds: &[TypeParam], result: Decoded) -> FnDecl {
    let span = sig.name_span;
    let body = match result {
        Decoded::Expr(e) => {
            let kind = match sig.ret {
                Some(_) => StmtKind::Return(Some(e)),
                None => StmtKind::Expr(e),
            };
            vec![Stmt { kind, span }]
        }
        Decoded::Block(stmts) => as_returning_body(stmts, sig.ret.is_some()),
        // A member list is spliced by `spliced_member`, never through the marked signature; an
        // attribute decorates a declaration, so it never becomes a generated method body.
        Decoded::Member(_)
        | Decoded::Members(_)
        | Decoded::Attr(_)
        | Decoded::Attrs(_)
        | Decoded::Decls(_) => {
            unreachable!("a returned member is spliced with its own signature")
        }
    };
    FnDecl {
        name: sig.name.clone(),
        attrs: Vec::new(),
        name_span: span,
        type_params: Vec::new(),
        where_bounds: where_bounds.to_vec(),
        params: sig.params.clone(),
        ret: sig.ret.clone(),
        body_source: None,
        is_generator: crate::parser::body_contains_yield(&body),
        body,
        is_test: false,
        inline_expr_body: false,
        // A generated method inherits the marked member's doc, so hover still explains it.
        doc: sig.doc.clone().filter(|d| !d.trim().is_empty()),
    }
}

/// A statement body for a member with a return type: a trailing bare expression becomes the
/// return (the one rule both splice paths share — a quoted body reads the same written either
/// way). Without a return type the statements stand as written.
pub(super) fn as_returning_body(mut stmts: Vec<Stmt>, has_ret: bool) -> Vec<Stmt> {
    if has_ret && let Some(last) = stmts.last_mut() {
        let end = std::mem::replace(&mut last.kind, StmtKind::Return(None));
        last.kind = if let StmtKind::Expr(e) = end {
            StmtKind::Return(Some(e))
        } else {
            end
        };
    }
    stmts
}

/// The function a RETURNED member becomes (plan D36): its own signature and body, so the protocol
/// signature stays the checker's contract — a mismatch is an ordinary conformance error, never an
/// expander veto. A declaration-only member is spliced with an empty body; the checker then reports
/// whatever that means for the declared return type, again rather than the expander refusing it.
///
/// The wire carries `where_bounds` as TEXT (`"T: Schema"`); [`merge_member_type_params`] turns them
/// into real `TypeParam`s merged over the member's own `type_params` names. A generic PROTOCOL's
/// parameters are substituted in the returned signature too (an own param of the same name shadows
/// the protocol's), and owner-param receiver bounds ride along.
pub(super) fn spliced_member(
    m: &QuotedMember,
    map: &HashMap<String, Type>,
    receiver_bounds: &[TypeParam],
) -> Result<FnDecl, ResolveError> {
    let type_params = merge_member_type_params(m)?;
    let own: HashSet<String> = type_params.iter().map(|t| t.name.clone()).collect();
    let effective: HashMap<String, Type> = map
        .iter()
        .filter(|(name, _)| !own.contains(*name))
        .map(|(name, arg)| (name.clone(), arg.clone()))
        .collect();
    let where_bounds: Vec<TypeParam> = receiver_bounds
        .iter()
        .filter(|tp| !own.contains(&tp.name))
        .cloned()
        .collect();
    let params = m
        .params
        .iter()
        .map(|p| Param {
            ty: p.ty.as_ref().map(|t| bind_type(t, &effective)),
            ..p.clone()
        })
        .collect();
    let ret = m.ret.as_ref().map(|t| bind_type(t, &effective));
    // A declaration-only member is spliced with an empty body: a void member is then a
    // no-op, and a member with a return type gets the checker's ordinary "can fall off the end"
    // error instead of an expander veto. A carried body gets the same trailing-expression
    // rule as a body-only block (T39): a bare final expression is the return.
    let body = match &m.body {
        Some(stmts) => as_returning_body(stmts.clone(), m.ret.is_some()),
        None => Vec::new(),
    };
    Ok(FnDecl {
        name: m.name.clone(),
        attrs: Vec::new(),
        name_span: m.span,
        type_params,
        where_bounds,
        params,
        ret,
        body_source: None,
        is_generator: crate::parser::body_contains_yield(&body),
        body,
        is_test: false,
        inline_expr_body: false,
        // A macro-returned member keeps its doc when spliced into the declaration.
        doc: (!m.doc.trim().is_empty()).then(|| m.doc.clone()),
    })
}

/// The member's own type parameters with the carried `where` TEXTS converted to real bounds and
/// merged by name (a text with no `:` means the parameter has no bounds).
fn merge_member_type_params(m: &QuotedMember) -> Result<Vec<TypeParam>, ResolveError> {
    let mut out: Vec<TypeParam> = m
        .type_params
        .iter()
        .map(|name| TypeParam {
            name: name.clone(),
            name_span: m.span,
            bounds: Vec::new(),
        })
        .collect();
    for text in &m.where_bounds {
        let tp = type_param_from_text(text, m.span, &m.type_params)?;
        match out.iter_mut().find(|t| t.name == tp.name) {
            Some(existing) => existing.bounds.extend(tp.bounds),
            None => out.push(tp),
        }
    }
    Ok(out)
}

/// Parse one `where` text back into a `TypeParam`: split the FIRST `:` (a bare name has no bounds),
/// split the bounds on ` + `, and parse each bound type with the one type parser
/// ([`parse_type_text`]) before reading it as a [`Bound`].
/// `own` are the member's type parameters.
fn type_param_from_text(text: &str, span: Span, own: &[String]) -> Result<TypeParam, ResolveError> {
    let (home, text) = split_module_name(text).unwrap_or((0, text));
    let (name, rest) = match text.split_once(':') {
        Some((name, rest)) => (name.trim(), Some(rest.trim())),
        None => (text.trim(), None),
    };
    if name.is_empty() {
        return Err(err(
            span,
            format!("a member's where-bound `{text}` names no type parameter"),
        ));
    }
    let mut bounds = Vec::new();
    if let Some(rest) = rest {
        if rest.is_empty() {
            return Err(err(
                span,
                format!("a member's where-bound `{text}` has no bound after `:`"),
            ));
        }
        for part in rest.split(" + ") {
            let part = part.trim();
            let ty = module_name(home, part);
            let ty = returned_type(&ty, span, own).map_err(|message| err(span, message))?;
            let bound = bound_from_type(&ty).ok_or_else(|| {
                err(
                    span,
                    format!("a member's bound `{part}` is not a protocol name"),
                )
            })?;
            bounds.push(bound);
        }
    }
    Ok(TypeParam {
        name: name.to_string(),
        name_span: span,
        bounds,
    })
}

/// Read a parsed bound type as a [`Bound`]: a bare name (`Schema`), a parameterized one
/// (`Iterator[T]`), a module-qualified one (`m.Factory`), or `()`.
fn bound_from_type(ty: &Type) -> Option<Bound> {
    match ty {
        Type::Named { name, .. } => Some(Bound {
            name: name.clone(),
            args: Vec::new(),
        }),
        Type::Generic(head, args, _) => Some(Bound {
            name: head.clone(),
            args: args.clone(),
        }),
        Type::Qualified { module, name, args } => Some(Bound {
            name: format!("{module}.{name}"),
            args: args.clone(),
        }),
        Type::Nil(_) => Some(Bound {
            name: crate::lexer::UNIT.to_string(),
            args: Vec::new(),
        }),
        Type::Func { .. } | Type::Tuple(_) => None,
    }
}
