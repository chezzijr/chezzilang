//! `@generated_by` member generation: which protocol members a module marks, the `std.meta` view a
//! marked type and signature are rendered to, and the `FnDecl` a derive's expression becomes.
//!
//! Split out of `macro_expand.rs` to keep that file under its topic cap; `super::*` is the parent
//! module (the constructor helpers and `err` live there).

use super::*;

// ----- generated members: `@generated_by` -----------------------------------------------

/// One marked protocol member to derive: its protocol, the protocol's type-parameter names, the
/// signature, the macro, and the span of the `@generated_by` attribute.
pub(super) struct GenMember {
    protocol: String,
    type_params: Vec<String>,
    sig: MethodSig,
    macro_name: String,
    pub(super) attr_span: Span,
}

/// The module's `std.meta` spellings, resolved on demand: a job only needs the constructors it
/// actually builds (a fieldless struct never builds a `Field`).
pub(super) struct MetaNames<'a> {
    stmts: &'a [Stmt],
    span: Span,
}

/// Which declaration a generated-member job derives for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
    Struct(usize),
    Enum(usize),
}

/// Expand every `@generated_by(m)` protocol member.
///
/// For each struct in the entry module that lists the protocol and has no method of the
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
    fresh: &mut u32,
    entries: &mut Vec<(Span, String)>,
    with_source: bool,
) -> Result<(), ResolveError> {
    let marked = marked_members(&graph.modules[entry].ast.stmts)?;
    if marked.is_empty() {
        return Ok(());
    }
    // Plan the jobs: a struct or enum that lists the protocol and lacks the member. The first
    // marked member of a name wins, so two protocols cannot both splice the same method.
    let mut jobs: Vec<(Target, usize)> = Vec::new();
    let mut planned: HashSet<(Target, String)> = HashSet::new();
    for (idx, stmt) in graph.modules[entry].ast.stmts.iter().enumerate() {
        let (target, protocols, methods) = match &stmt.kind {
            StmtKind::Struct {
                protocols, methods, ..
            } => (Target::Struct(idx), protocols, methods),
            StmtKind::Enum {
                protocols, methods, ..
            } => (Target::Enum(idx), protocols, methods),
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
            | StmtKind::Pass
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
            for (j, g) in marked.iter().enumerate() {
                // Only the exact source spelling matches: a module-qualified `lib.P` is another
                // module's protocol and never a trigger.
                if g.protocol != lp.bound.name {
                    continue;
                }
                if methods.iter().any(|m| m.name == g.sig.name) {
                    continue;
                }
                if !g.type_params.is_empty() {
                    return Err(err(
                        g.sig.name_span,
                        format!(
                            "`@generated_by` does not support the generic protocol `{}` yet: its \
                             generated signature would carry unbound type parameters",
                            g.protocol
                        ),
                    ));
                }
                let key = match target {
                    Target::Struct(i) => (Target::Struct(i), g.sig.name.clone()),
                    Target::Enum(i) => (Target::Enum(i), g.sig.name.clone()),
                };
                if planned.insert(key) {
                    jobs.push((target, j));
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
    for (idx, stmt) in graph.modules[entry].ast.stmts.iter().enumerate() {
        let (target, methods) = match &stmt.kind {
            StmtKind::Struct { methods, .. } => (Target::Struct(idx), methods),
            StmtKind::Enum { methods, .. } => (Target::Enum(idx), methods),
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
            | StmtKind::Pass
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
    let mut generated: Vec<(Target, FnDecl)> = Vec::new();
    {
        let names = MetaNames {
            stmts: &graph.modules[entry].ast.stmts,
            span: marked[0].sig.name_span,
        };
        struct Plan {
            target: Target,
            marked: usize,
            sig: Expr,
            item: Expr,
            driver: String,
        }
        let mut plans: Vec<Plan> = Vec::new();
        for (target, j) in jobs {
            let g = &marked[j];
            let item = match target {
                Target::Struct(idx) => {
                    let (name, fields, span) = struct_decl(&graph.modules[entry], idx);
                    let view = struct_view(&name, &fields, span, &names)?;
                    names.item("Struct", view, span)?
                }
                Target::Enum(idx) => {
                    let (name, variants, span) = enum_decl(&graph.modules[entry], idx);
                    let view = enum_view(&name, &variants, span, &names)?;
                    names.item("Enum", view, span)?
                }
            };
            let sig = member_view(&g.sig, &names)?;
            plans.push(Plan {
                target,
                marked: j,
                sig,
                item,
                driver: format!("$macro_gen_{}_{}", driver_tag(target), g.sig.name),
            });
        }
        // Group by the macro's spelling, first-seen order, so results pair back by plan index.
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, p) in plans.iter().enumerate() {
            let name = marked[p.marked].macro_name.clone();
            match groups.iter_mut().find(|(n, _)| *n == name) {
                Some((_, idxs)) => idxs.push(i),
                None => groups.push((name, vec![i])),
            }
        }
        let mut results: Vec<Option<(Decoded, Vec<String>)>> = plans.iter().map(|_| None).collect();
        for (name, idxs) in groups {
            let first = &plans[idxs[0]];
            let g0 = &marked[first.marked];
            let m = resolve_macro(graph, entry, &name, g0.sig.name_span)?;
            let batch: Vec<Job> = idxs
                .iter()
                .map(|&i| Job {
                    span: marked[plans[i].marked].sig.name_span,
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
            )?;
            for (&i, value) in idxs.iter().zip(values) {
                let at = &marked[plans[i].marked];
                // A member list reports one line per SPLICED member, after the dedupe below; a
                // body-only result keeps its single line here (today's shape byte for byte).
                if !matches!(value.0, Decoded::Members(_)) {
                    let source = value.1.join("\n");
                    if !source.is_empty() {
                        entries.push((
                            at.sig.name_span,
                            format!(
                                "{}:{} @generated_by({}) {} -> {}",
                                at.sig.name_span.line,
                                at.sig.name_span.col,
                                name,
                                at.sig.name,
                                source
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
            match result {
                Decoded::Expr(e) => {
                    let decl = generated_method(&at.sig, Decoded::Expr(e));
                    if defined.insert((target, decl.name.clone())) {
                        generated.push((target, decl));
                    }
                }
                Decoded::Block(stmts) => {
                    let decl = generated_method(&at.sig, Decoded::Block(stmts));
                    if defined.insert((target, decl.name.clone())) {
                        generated.push((target, decl));
                    }
                }
                Decoded::Member(_) => {
                    unreachable!("decode_lines aggregates members before the splice")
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
                            && let Some(source) = sources.get(k)
                            && !source.is_empty()
                        {
                            entries.push((
                                at.sig.name_span,
                                format!(
                                    "{}:{} @generated_by({}) {} -> {}",
                                    at.sig.name_span.line,
                                    at.sig.name_span.col,
                                    at.macro_name,
                                    m.name,
                                    source
                                ),
                            ));
                        }
                        generated.push((target, spliced_member(m)));
                    }
                }
            }
        }
    }
    for (target, decl) in generated {
        match target {
            Target::Struct(idx) => {
                if let StmtKind::Struct { methods, .. } =
                    &mut graph.modules[entry].ast.stmts[idx].kind
                {
                    methods.push(decl);
                }
            }
            Target::Enum(idx) => {
                if let StmtKind::Enum { methods, .. } =
                    &mut graph.modules[entry].ast.stmts[idx].kind
                {
                    methods.push(decl);
                }
            }
        }
    }
    Ok(())
}

fn driver_tag(target: Target) -> String {
    match target {
        Target::Struct(i) => format!("s{i}"),
        Target::Enum(i) => format!("e{i}"),
    }
}

fn struct_decl(
    module: &crate::resolver::LoadedModule,
    idx: usize,
) -> (String, Vec<crate::ast::Field>, Span) {
    let StmtKind::Struct {
        name,
        fields,
        name_span,
        ..
    } = &module.ast.stmts[idx].kind
    else {
        unreachable!("a struct job holds a struct index")
    };
    (name.clone(), fields.clone(), *name_span)
}

fn enum_decl(
    module: &crate::resolver::LoadedModule,
    idx: usize,
) -> (String, Vec<crate::ast::Variant>, Span) {
    let StmtKind::Enum {
        name,
        variants,
        name_span,
        ..
    } = &module.ast.stmts[idx].kind
    else {
        unreachable!("an enum job holds an enum index")
    };
    (name.clone(), variants.clone(), *name_span)
}

/// The `@generated_by` members a module's protocol declarations mark.
pub(super) fn marked_members(stmts: &[Stmt]) -> Result<Vec<GenMember>, ResolveError> {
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
                type_params: type_params.iter().map(|t| t.name.clone()).collect(),
                sig: m.clone(),
                macro_name: generated_macro_name(attr)?,
                attr_span: attr.span,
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
    /// This module's spelling of one `std.meta` member, or a resolve error naming the import.
    pub(super) fn get(&self, member: &str) -> Result<String, ResolveError> {
        crate::desugar::meta_member_name(self.stmts, member).ok_or_else(|| {
            err(
                self.span,
                format!(
                    "`@generated_by` needs `{member}` from `std.meta`: add `import std.meta` \
                     (or import `{member}` from std.meta) to this module"
                ),
            )
        })
    }

    /// Wrap a concrete view as `Item.Struct(view)` / `Item.Enum(view)`.
    ///
    /// Deliberately a VARIANT CONSTRUCTOR, not a call to a helper fn in `std.meta`: a synthesized
    /// call to a module FUNCTION in the driver node compiles as a module-member read (the checker
    /// records `ModuleMember`, and no module object holds a fn), so it would fault at run time with
    /// "None is not callable". A variant constructor resolves structurally, like `Struct(...)`.
    /// [`runner_module`] guarantees the bare `Item` binding.
    fn item(&self, variant: &str, view: Expr, span: Span) -> Result<Expr, ResolveError> {
        if !binds_bare_meta(self.stmts, "Item") {
            return Err(err(
                self.span,
                "a `@generated_by` macro that takes `Item` must import it: add `import Item from \
                 std.meta` to this module"
                    .to_string(),
            ));
        }
        Ok(ctor(&format!("Item.{variant}"), vec![view], span))
    }
}

/// Does the module bind `member` as a BARE name from `std.meta` (`import Item from std.meta`)? A
/// module import (`import std.meta`) gives only the qualified `${prefix}.Item`, which the driver
/// cannot use for a variant path.
fn binds_bare_meta(stmts: &[Stmt], member: &str) -> bool {
    stmts.iter().any(|s| {
        matches!(
            &s.kind,
            StmtKind::Import(Import::From { path, names, .. })
                if path == &["std".to_string(), "meta".to_string()]
                    && names.iter().any(|(n, a)| n == member && a.is_none())
        )
    })
}

/// `std.meta.Struct(name, [fields], span)` for a struct declaration.
fn struct_view(
    name: &str,
    fields: &[crate::ast::Field],
    span: Span,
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
            ],
            f.name_span,
        ));
    }
    let list = Expr::new(ExprKind::List(field_values, None), span);
    let strukt = names.get("Struct")?;
    Ok(ctor(
        &strukt,
        vec![str_lit(name, span), list, span_value(span, names)?],
        span,
    ))
}

/// `std.meta.Enum(name, [variants], span)` for an enum declaration.
fn enum_view(
    name: &str,
    variants: &[crate::ast::Variant],
    span: Span,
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
            ],
            v.name_span,
        ));
    }
    let list = Expr::new(ExprKind::List(variant_values, None), span);
    let enm = names.get("Enum")?;
    Ok(ctor(
        &enm,
        vec![str_lit(name, span), list, span_value(span, names)?],
        span,
    ))
}

/// `[Attr(name, [args…]), …]`; each arg's text comes from `(<@quote: arg>).to_source()`.
fn attr_list(attrs: &[Attr], span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    let mut values = Vec::with_capacity(attrs.len());
    for a in attrs {
        let args: Vec<Expr> = a.args.iter().map(|arg| to_source_call(arg, span)).collect();
        let list = Expr::new(ExprKind::List(args, None), a.name_span);
        values.push(ctor(
            &names.get("Attr")?,
            vec![str_lit(&a.name, a.name_span), list],
            span,
        ));
    }
    Ok(Expr::new(ExprKind::List(values, None), span))
}

fn to_source_call(arg: &Expr, span: Span) -> Expr {
    let quoted = quote_args(std::slice::from_ref(arg)).remove(0);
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

/// `std.meta.Member(name, [params], ret, span)` for a protocol member signature.
fn member_view(sig: &MethodSig, names: &MetaNames) -> Result<Expr, ResolveError> {
    let mut params = Vec::with_capacity(sig.params.len());
    for p in &sig.params {
        let param = names.get("Param")?;
        params.push(ctor(
            &param,
            vec![
                str_lit(&p.name, p.name_span),
                type_expr_opt(p.ty.as_ref(), p.name_span, names)?,
                span_value(p.name_span, names)?,
            ],
            p.name_span,
        ));
    }
    let params = Expr::new(ExprKind::List(params, None), sig.name_span);
    let ret = type_expr_opt(sig.ret.as_ref(), sig.name_span, names)?;
    // The INPUT view of a marked signature: a generic protocol is refused before this point, so
    // there are no type parameters or where-bounds yet (T34 fills them), and a required member has
    // no body to carry.
    let none = || Expr::new(ExprKind::List(Vec::new(), None), sig.name_span);
    let body = Expr::new(ExprKind::NoneLit, sig.name_span);
    let member = names.get("Member")?;
    Ok(ctor(
        &member,
        vec![
            str_lit(&sig.name, sig.name_span),
            params,
            ret,
            none(),
            none(),
            body,
            span_value(sig.name_span, names)?,
        ],
        sig.name_span,
    ))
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
                vec![str_lit("None", span), span_value(span, names)?],
                span,
            ))
        }
    }
}

/// The method a `@generated_by` member becomes: the protocol's own signature with the macro's
/// result as its body.
///
/// An expression result keeps the shape it always had: a void member evaluates it as a statement,
/// every other member returns it. A statement-list result (`Decoded::Block`) becomes the body
/// as-is; a trailing `Plain` expression becomes the return when the member has a return type (the
/// same rule a lone expression gets), and a trailing `Ret` stays a return.
fn generated_method(sig: &MethodSig, result: Decoded) -> FnDecl {
    let span = sig.name_span;
    let body = match result {
        Decoded::Expr(e) => {
            let kind = match sig.ret {
                Some(_) => StmtKind::Return(Some(e)),
                None => StmtKind::Expr(e),
            };
            vec![Stmt { kind, span }]
        }
        Decoded::Block(mut stmts) => {
            if sig.ret.is_some()
                && let Some(last) = stmts.last_mut()
                && matches!(last.kind, StmtKind::Expr(_))
            {
                let StmtKind::Expr(e) = std::mem::replace(&mut last.kind, StmtKind::Pass) else {
                    unreachable!("checked above")
                };
                last.kind = StmtKind::Return(Some(e));
            }
            stmts
        }
        // A member list is spliced by `spliced_member`, never through the marked signature.
        Decoded::Member(_) | Decoded::Members(_) => {
            unreachable!("a returned member is spliced with its own signature")
        }
    };
    FnDecl {
        name: sig.name.clone(),
        attrs: Vec::new(),
        name_span: span,
        type_params: Vec::new(),
        where_bounds: Vec::new(),
        params: sig.params.clone(),
        ret: sig.ret.clone(),
        body,
        is_generator: false,
        is_test: false,
        inline_expr_body: false,
        doc: None,
    }
}

/// The function a RETURNED member becomes (plan D36): its own signature and body, so the protocol
/// signature stays the checker's contract — a mismatch is an ordinary conformance error, never an
/// expander veto. A declaration-only member is spliced with an empty body; the checker then reports
/// whatever that means for the declared return type, again rather than the expander refusing it.
fn spliced_member(m: &QuotedMember) -> FnDecl {
    FnDecl {
        name: m.name.clone(),
        attrs: Vec::new(),
        name_span: m.span,
        type_params: m
            .type_params
            .iter()
            .map(|name| TypeParam {
                name: name.clone(),
                name_span: m.span,
                bounds: Vec::new(),
            })
            .collect(),
        // The wire carries the bounds as TEXT; T34 turns them into `TypeParam`s.
        where_bounds: Vec::new(),
        params: m.params.clone(),
        ret: m.ret.clone(),
        // A declaration-only member is spliced as an empty (`pass`) body: a void member is then a
        // no-op, and a member with a return type gets the checker's ordinary "can fall off the end"
        // error instead of an expander veto.
        body: m.body.clone().unwrap_or_else(|| {
            vec![Stmt {
                kind: StmtKind::Pass,
                span: m.span,
            }]
        }),
        is_generator: false,
        is_test: false,
        inline_expr_body: false,
        doc: None,
    }
}
