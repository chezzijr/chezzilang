//! `@generated_by` member generation: which protocol members a module marks, the `std.meta` view a
//! marked type and signature are rendered to, and the `FnDecl` a derive's expression becomes.
//!
//! Split out of `macro_expand.rs` to keep that file under its topic cap; `super::*` is the parent
//! module (the constructor helpers and `err` live there).

use super::*;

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
    stmts: &'a [Stmt],
}

/// Which declaration a generated-member job derives for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
    Struct(usize),
    Enum(usize),
}

/// The span a generated-member report line carries (D42): a same-module marking reports at its
/// signature span (today's line, byte for byte); a marking in another module reports at the
/// ENTRY type's name span, because the report is about the entry file and a dep span's line/col
/// would sort and read as if it belonged there.
fn report_span(at: &GenMember, type_span: Span, entry: usize) -> Span {
    if at.home == entry {
        at.sig.name_span
    } else {
        type_span
    }
}

// ----- protocol-namespaced attributes (T2) ----------------------------------------------

/// Refuse a protocol-namespaced attribute (`@Schema.rename`) unless the declaration it decorates is
/// a type whose listing names that protocol (D1/D2). The prefix must equal the DECLARED name of
/// exactly one listed protocol: each listing's spelling is resolved to that identity, so an aliased
/// import (`import Schema as S` + `struct U(S)`) keeps `@Schema.rename` legal, and a same-named
/// local protocol never satisfies another protocol's attribute. Two listed protocols sharing that
/// declared name are ambiguous. An unnamespaced attribute keeps today's rule: accepted and ignored.
///
/// Runs over EVERY module before expansion reads an attribute, so the refusal names the program's
/// own code even when no `@generated_by` marking exists (a bare struct would otherwise skip the
/// generated-member walk entirely).
pub(super) fn validate_attr_owners(graph: &ModuleGraph) -> Result<(), ResolveError> {
    let table = protocols(graph);
    for (module, m) in graph.modules.iter().enumerate() {
        for stmt in &m.ast.stmts {
            match &stmt.kind {
                StmtKind::Struct {
                    name,
                    protocols,
                    fields,
                    methods,
                    attrs,
                    ..
                } => {
                    check_owned_attrs(graph, &table, module, "struct", name, protocols, attrs)?;
                    for f in fields {
                        check_owned_attrs(
                            graph, &table, module, "struct", name, protocols, &f.attrs,
                        )?;
                    }
                    refuse_namespaced_on_members(methods.iter().map(|m| m.attrs.as_slice()))?;
                }
                StmtKind::Enum {
                    name,
                    protocols,
                    variants,
                    methods,
                    attrs,
                    ..
                } => {
                    check_owned_attrs(graph, &table, module, "enum", name, protocols, attrs)?;
                    for v in variants {
                        check_owned_attrs(
                            graph, &table, module, "enum", name, protocols, &v.attrs,
                        )?;
                    }
                    refuse_namespaced_on_members(methods.iter().map(|m| m.attrs.as_slice()))?;
                }
                StmtKind::Fn(decl) => {
                    refuse_namespaced_on_members(std::iter::once(decl.attrs.as_slice()))?
                }
                StmtKind::Protocol { methods, .. } => {
                    refuse_namespaced_on_members(methods.iter().map(|m| m.attrs.as_slice()))?;
                }
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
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
                | StmtKind::Expr(_) => {}
            }
        }
    }
    Ok(())
}

/// One attribute run on a type's header, a field or a variant: every dotted name must be owned by
/// exactly one protocol the type lists.
fn check_owned_attrs(
    graph: &ModuleGraph,
    table: &Protocols,
    module: usize,
    keyword: &str,
    ty: &str,
    listed: &[ListedProtocol],
    attrs: &[Attr],
) -> Result<(), ResolveError> {
    for attr in attrs {
        let Some((prefix, member)) = attr.name.split_once('.') else {
            continue;
        };
        // Each listed protocol's ownership identity and DECLARED name. Import resolution comes first
        // (it is the only path that knows an alias); a listing it cannot resolve still has a
        // declared name, because a global prelude protocol, a dotted member and a local `type` alias
        // each name one with no import chain.
        let mut owners: Vec<(Option<(ModuleId, String)>, String)> = Vec::new();
        let mut alias_of: Option<String> = None;
        for lp in listed {
            let (id, declared) = listing_owner(graph, table, module, &lp.bound.name);
            if declared == prefix {
                let key = (id, declared);
                if !owners.contains(&key) {
                    owners.push(key);
                }
            } else if lp.bound.name.rsplit('.').next().unwrap_or(&lp.bound.name) == prefix {
                // The type lists a protocol under a spelling that is not its declared name (an
                // import alias or a `type` alias): say so, and name the legal spelling.
                alias_of = Some(declared);
            }
        }
        match owners.len() {
            1 => {}
            0 => {
                let message = match alias_of {
                    Some(declared) => format!(
                        "`@{}`: an attribute's prefix is the protocol's DECLARED name, not the \
                         listing's spelling; `{keyword} {ty}` lists `{declared}`, so write \
                         `@{declared}.{member}`",
                        attr.name
                    ),
                    None => format!("`@{}` needs `{keyword} {ty}` to list `{prefix}`", attr.name),
                };
                return Err(err(attr.span, message));
            }
            _ => {
                return Err(err(
                    attr.span,
                    format!(
                        "`@{}` is ambiguous: `{keyword} {ty}` lists more than one protocol named \
                         `{prefix}`",
                        attr.name
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// The identity and DECLARED name a listing spelling names for attribute ownership (T2).
///
/// Import resolution first: it is the only path that knows an alias. A listing it cannot resolve
/// still names a protocol the checker accepts: a global prelude protocol (`Any`) or a dotted member
/// is spelled by its declared name, and a local `type` alias names the protocol it points at, which
/// the checker follows too. Following the alias chain keeps `type TagAlias = Tagged` +
/// `@Tagged.rename` legal.
fn listing_owner(
    graph: &ModuleGraph,
    table: &Protocols,
    module: usize,
    spelling: &str,
) -> (Option<(ModuleId, String)>, String) {
    let mut module = module;
    let mut spelling = spelling.to_string();
    // Bounded: `type A = B` + `type B = A` is a cycle the checker reports; do not spin here.
    for _ in 0..16 {
        // An import binding may name a type alias rather than a protocol; only a keyed declaration
        // is an identity. Otherwise follow the alias below.
        if let Some(id) = resolve_listed_protocol(graph, table, module, &spelling)
            && table.by_key.contains_key(&id)
        {
            return (Some(id.clone()), id.1);
        }
        match alias_target(graph, module, &spelling) {
            Some((next_module, next_spelling)) => {
                module = next_module;
                spelling = next_spelling;
            }
            None => break,
        }
    }
    // No import chain and no alias reach a declaration: a global prelude protocol (`Any`) or a
    // dotted member is spelled by its declared name.
    let name = spelling.rsplit('.').next().unwrap_or(&spelling).to_string();
    (None, name)
}

/// One `type` alias step from `spelling` in `module`: the module that writes the next spelling and
/// that spelling. A local alias wins over an imported one, as the checker's scope does.
fn alias_target(graph: &ModuleGraph, module: usize, spelling: &str) -> Option<(usize, String)> {
    if let Some(ty) = local_alias(&graph.modules[module], spelling) {
        return alias_type_target(module, ty);
    }
    for ri in &graph.modules[module].imports {
        let Import::From { names, .. } = &ri.import else {
            continue;
        };
        for (member, alias) in names {
            if alias.as_deref().unwrap_or(member.as_str()) != spelling {
                continue;
            }
            let Some(target) = graph.modules.iter().position(|m| m.id == ri.target) else {
                continue;
            };
            if let Some(ty) = local_alias(&graph.modules[target], member) {
                return alias_type_target(target, ty);
            }
        }
    }
    None
}

/// The `type name = <ty>` declaration for `name` in `module`, if one exists.
fn local_alias<'a>(module: &'a crate::resolver::LoadedModule, name: &str) -> Option<&'a Type> {
    for stmt in &module.ast.stmts {
        if let StmtKind::TypeAlias {
            name: alias, ty, ..
        } = &stmt.kind
            && alias == name
        {
            return Some(ty);
        }
    }
    None
}

/// The (module, spelling) an alias's target type names, or `None` for a target that cannot name a
/// protocol directly (a generic instantiation, a function type, a tuple, `None`).
fn alias_type_target(module: usize, ty: &Type) -> Option<(usize, String)> {
    match ty {
        Type::Named { name, .. } => Some((module, name.clone())),
        Type::Qualified {
            module: m, name, ..
        } => Some((module, format!("{m}.{name}"))),
        Type::Generic(..) | Type::Func { .. } | Type::Tuple(_) | Type::Nil(_) => None,
    }
}

/// A namespaced attribute is only legal on a type's header, field or variant; a fn, a method or a
/// protocol member has no protocol listing to own it.
fn refuse_namespaced_on_members<'a>(
    runs: impl IntoIterator<Item = &'a [Attr]>,
) -> Result<(), ResolveError> {
    for attrs in runs {
        for attr in attrs {
            if attr.name.contains('.') {
                return Err(err(
                    attr.span,
                    format!(
                        "a protocol-namespaced attribute (`@{}`) belongs on a type's header, field \
                         or variant",
                        attr.name
                    ),
                ));
            }
        }
    }
    Ok(())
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
            // Resolve the listing spelling in the ENTRY's scope to its identity (declaring
            // module, declared name) and compare it with each marking's own identity (T2, D39):
            // an alias or dotted spelling triggers the imported marking, and a same-named local
            // protocol never does. An unresolvable spelling is not a trigger.
            let Some(listed) = resolve_listed_protocol(graph, &table, entry, &lp.bound.name) else {
                continue;
            };
            for (j, g) in marked.iter().enumerate() {
                if graph.modules[g.home].id != listed.0 || g.protocol != listed.1 {
                    continue;
                }
                if methods.iter().any(|m| m.name == g.sig.name) {
                    continue;
                }
                let key = match target {
                    Target::Struct(i) => (Target::Struct(i), g.sig.name.clone()),
                    Target::Enum(i) => (Target::Enum(i), g.sig.name.clone()),
                };
                if planned.insert(key) {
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
            /// The entry type's name span: a dep marking's report line carries it (D42).
            type_span: Span,
        }
        let mut plans: Vec<Plan> = Vec::new();
        for (target, j, args) in jobs {
            let g = &marked[j];
            let (item, owner_tps, type_span) = match target {
                Target::Struct(idx) => {
                    let (name, type_params, fields, span, attrs) =
                        struct_decl(&graph.modules[entry], idx);
                    let view = struct_view(&name, &type_params, &fields, span, &attrs, &names)?;
                    (names.item("Struct", view, span)?, type_params, span)
                }
                Target::Enum(idx) => {
                    let (name, type_params, variants, span, attrs) =
                        enum_decl(&graph.modules[entry], idx);
                    let view = enum_view(&name, &type_params, &variants, span, &attrs, &names)?;
                    (names.item("Enum", view, span)?, type_params, span)
                }
            };
            let sig = member_view(&g.sig, &g.type_params, &names)?;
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
            )?;
            for (&i, value) in idxs.iter().zip(values) {
                let at = &marked[plans[i].marked];
                // A member list reports one line per SPLICED member, after the dedupe below; a
                // body-only result keeps its single line here (today's shape byte for byte).
                if !matches!(value.0, Decoded::Members(_)) {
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
            match result {
                Decoded::Expr(e) => {
                    let decl = generated_method(&p.bound, &p.where_bounds, Decoded::Expr(e));
                    if defined.insert((target, decl.name.clone())) {
                        generated.push((target, decl));
                    }
                }
                Decoded::Block(stmts) => {
                    let decl = generated_method(&p.bound, &p.where_bounds, Decoded::Block(stmts));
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
                            let span = report_span(at, p.type_span, entry);
                            entries.push((
                                span,
                                format!(
                                    "{}:{} @generated_by({}) {} -> {}",
                                    span.line, span.col, at.macro_name, m.name, source
                                ),
                            ));
                        }
                        generated.push((target, spliced_member(m, &p.map, &p.where_bounds)?));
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
) -> (
    String,
    Vec<TypeParam>,
    Vec<crate::ast::Field>,
    Span,
    Vec<Attr>,
) {
    let StmtKind::Struct {
        name,
        type_params,
        fields,
        name_span,
        attrs,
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
) {
    let StmtKind::Enum {
        name,
        type_params,
        variants,
        name_span,
        attrs,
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

/// `std.meta.Struct(name, [type_params], [fields], span, [attrs])` for a struct declaration.
fn struct_view(
    name: &str,
    type_params: &[TypeParam],
    fields: &[crate::ast::Field],
    span: Span,
    attrs: &[Attr],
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
        ],
        span,
    ))
}

/// `std.meta.Enum(name, [type_params], [variants], span, [attrs])` for an enum declaration.
fn enum_view(
    name: &str,
    type_params: &[TypeParam],
    variants: &[crate::ast::Variant],
    span: Span,
    attrs: &[Attr],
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
        ],
        span,
    ))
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

/// `std.meta.Member(name, [params], ret, [type_params], [where_bounds], body, span)` for a protocol
/// member signature. A generic protocol's parameters are in scope in every member, so its
/// `type_params`/`where_bounds` are rendered from the protocol header's own AST `TypeParam`s (no
/// text round-trip on this, the INPUT, side).
fn member_view(
    sig: &MethodSig,
    type_params: &[TypeParam],
    names: &MetaNames,
) -> Result<Expr, ResolveError> {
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
    let tp_names = name_list(type_params, sig.name_span);
    let where_texts: Vec<String> = type_params
        .iter()
        .filter(|t| !t.bounds.is_empty())
        .map(type_param_text)
        .collect();
    let where_bounds = string_list(where_texts, sig.name_span);
    let body = Expr::new(ExprKind::NoneLit, sig.name_span);
    let member = names.get("Member")?;
    Ok(ctor(
        &member,
        vec![
            str_lit(&sig.name, sig.name_span),
            params,
            ret,
            tp_names,
            where_bounds,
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
        where_bounds: where_bounds.to_vec(),
        params: sig.params.clone(),
        ret: sig.ret.clone(),
        body,
        is_generator: false,
        is_test: false,
        inline_expr_body: false,
        doc: None,
    }
}

/// A statement body for a member with a return type: a trailing bare expression becomes the
/// return (the one rule both splice paths share — a quoted body reads the same written either
/// way). Without a return type the statements stand as written.
fn as_returning_body(mut stmts: Vec<Stmt>, has_ret: bool) -> Vec<Stmt> {
    if has_ret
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

/// The function a RETURNED member becomes (plan D36): its own signature and body, so the protocol
/// signature stays the checker's contract — a mismatch is an ordinary conformance error, never an
/// expander veto. A declaration-only member is spliced with an empty body; the checker then reports
/// whatever that means for the declared return type, again rather than the expander refusing it.
///
/// The wire carries `where_bounds` as TEXT (`"T: Schema"`); [`merge_member_type_params`] turns them
/// into real `TypeParam`s merged over the member's own `type_params` names. A generic PROTOCOL's
/// parameters are substituted in the returned signature too (an own param of the same name shadows
/// the protocol's), and owner-param receiver bounds ride along.
fn spliced_member(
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
    Ok(FnDecl {
        name: m.name.clone(),
        attrs: Vec::new(),
        name_span: m.span,
        type_params,
        where_bounds,
        params,
        ret,
        // A declaration-only member is spliced as an empty (`pass`) body: a void member is then a
        // no-op, and a member with a return type gets the checker's ordinary "can fall off the end"
        // error instead of an expander veto. A carried body gets the same trailing-expression
        // rule as a body-only block (T39): a bare final expression is the return.
        body: match &m.body {
            Some(stmts) => as_returning_body(stmts.clone(), m.ret.is_some()),
            None => vec![Stmt {
                kind: StmtKind::Pass,
                span: m.span,
            }],
        },
        is_generator: false,
        is_test: false,
        inline_expr_body: false,
        doc: None,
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
        let tp = type_param_from_text(text, m.span)?;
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
fn type_param_from_text(text: &str, span: Span) -> Result<TypeParam, ResolveError> {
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
            let ty = parse_type_text(part, span).map_err(|message| err(span, message))?;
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
/// (`Iterator[T]`), or a module-qualified one (`m.Factory`).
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
        Type::Func { .. } | Type::Tuple(_) | Type::Nil(_) => None,
    }
}
