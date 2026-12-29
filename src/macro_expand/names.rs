//! What a quoted name means after the splice. `desugar/quote.rs` gives a free name of an `@quote` the
//! spelling `$m<module>$name` ([`module_name`]). [`settle`] binds it, in the module that got the code:
//!
//! - a name that the quote's module does not bind at its top level is the caller's: `name`;
//! - in another module than the quote's, `$m<module>$name` stays, and a hidden import binds it. A
//!   binding that can change is read through its module ([`module_head`]), because a from-import
//!   is a copy. An imported variant is spelled through its enum;
//! - in the quote's own module it is `name` again, and a parameter or a local that would catch it gets a
//!   hidden spelling.

use super::*;
use crate::ast::{Binder, Block, Visitor, walk_block, walk_type};
use crate::base::provider_name::{hidden_local, module_head, module_name, split_module_name};
use crate::desugar::{ArmAt, ArmNames};

/// What a module's top level binds a name to. The number is a module's index in the graph.
#[derive(Clone)]
pub(super) enum Meaning {
    /// A declaration, or a binding that cannot change.
    Decl(usize, String),
    /// A binding that its module can assign.
    Live(usize, String),
    Module(usize),
    /// A variant that the module imports: its enum's name there, and the variant.
    Variant(String, String),
}

type Table = HashMap<String, Meaning>;

/// The tables of the modules read so far, by index.
#[derive(Default)]
pub(super) struct Tables(HashMap<usize, Table>);

impl Tables {
    pub(super) fn get(&mut self, graph: &ModuleGraph, at: usize, name: &str) -> Option<Meaning> {
        if !self.0.contains_key(&at) {
            let table = self.build(graph, at);
            self.0.insert(at, table);
        }
        self.0[&at].get(name).cloned()
    }

    fn build(&mut self, graph: &ModuleGraph, at: usize) -> Table {
        let module = &graph.modules[at];
        let mut out = Table::new();
        for ri in module.imports.iter().filter(|ri| !ri.span.is_nowhere()) {
            let target = graph.modules.iter().position(|m| m.id == ri.target);
            let target = target.expect("an import targets a graph module");
            match &ri.import {
                Import::Module { path, alias, .. } => {
                    let bound = alias.as_ref().or(path.last()).cloned().unwrap_or_default();
                    out.insert(bound, Meaning::Module(target));
                }
                Import::From { names, .. } => {
                    for (name, alias) in names {
                        // A native member of a module has no declaration.
                        let meaning = self
                            .get(graph, target, name)
                            .unwrap_or_else(|| Meaning::Decl(target, name.clone()));
                        out.insert(alias.as_ref().unwrap_or(name).clone(), meaning);
                    }
                }
                Import::Variants { .. } => {}
            }
        }
        for stmt in &module.ast.stmts {
            let mut declare = |name: &String| {
                out.insert(name.clone(), Meaning::Decl(at, name.clone()));
            };
            match &stmt.kind {
                StmtKind::Fn(d) => declare(&d.name),
                StmtKind::Native(d) => declare(&d.name),
                StmtKind::Extern { fns, .. } => fns.iter().for_each(|f| declare(&f.name)),
                StmtKind::Struct { name, .. }
                | StmtKind::Protocol { name, .. }
                | StmtKind::Enum { name, .. }
                | StmtKind::TypeAlias { name, .. }
                | StmtKind::NativeStruct { name, .. }
                | StmtKind::NativeEnum { name, .. }
                | StmtKind::NativeType { name, .. } => declare(name),
                StmtKind::Let {
                    target,
                    is_const: true,
                    ..
                } => target.binder_names().iter().for_each(declare),
                StmtKind::Let { target, .. } => {
                    for name in target.binder_names() {
                        out.insert(name.clone(), Meaning::Live(at, name));
                    }
                }
                StmtKind::Import(Import::Variants {
                    enum_name, names, ..
                }) => {
                    for (name, alias) in names {
                        let meaning = Meaning::Variant(enum_name.clone(), name.clone());
                        out.insert(alias.as_ref().unwrap_or(name).clone(), meaning);
                    }
                }
                StmtKind::Import(Import::Module { .. } | Import::From { .. })
                | StmtKind::Assign { .. }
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
                | StmtKind::Assert { .. }
                | StmtKind::Expr(_) => {}
            }
        }
        out
    }
}

/// `ty` with every name in it as module `home` means it, save the type parameters `own`.
pub(super) fn homed_type(ty: &mut Type, home: u32, own: &[String]) {
    struct Mark<'a>(u32, &'a [String]);
    impl Visitor for Mark<'_> {
        fn expr(&mut self, _: &mut Expr) -> bool {
            true
        }
        fn type_head(&mut self, name: &mut String) {
            if !name.contains('$') && !self.1.contains(name) {
                *name = module_name(self.0, name);
            }
        }
    }
    walk_type(ty, &mut Mark(home, own));
}

/// The names in `m`'s signature that are not of the quote's module get their plain spelling: its own
/// type parameters, and a protocol's, which the splice replaces by the listing's arguments.
pub(super) fn settle_signature(graph: &ModuleGraph, m: &mut QuotedMember) {
    struct Unmark<'a>(&'a ModuleGraph, Tables, &'a [String]);
    impl Visitor for Unmark<'_> {
        fn expr(&mut self, _: &mut Expr) -> bool {
            true
        }
        fn type_head(&mut self, name: &mut String) {
            let Some((at, _, bare)) = split_quoted(self.0, name) else {
                return;
            };
            if self.2.iter().any(|t| t == bare) || self.1.get(self.0, at, bare).is_none() {
                *name = bare.to_string();
            }
        }
    }
    let mut unmark = Unmark(graph, Tables::default(), &m.type_params);
    let types = m.params.iter_mut().filter_map(|p| p.ty.as_mut());
    types
        .chain(&mut m.ret)
        .for_each(|ty| walk_type(ty, &mut unmark));
}

/// The module of a quoted name, as an index and a file, and the name itself. A macro can build a name
/// with the same look: one that names no module is a plain name, which nothing binds.
pub(super) fn split_quoted<'a>(
    graph: &ModuleGraph,
    spelling: &'a str,
) -> Option<(usize, u32, &'a str)> {
    let (file, name) = split_module_name(spelling)?;
    let at = graph.modules.iter().position(|m| m.file == file)?;
    Some((at, file, name))
}

/// Bind the quoted names in the code that `modules` got from macros.
pub(super) fn settle(
    graph: &mut ModuleGraph,
    modules: impl IntoIterator<Item = usize>,
    fresh: &mut Fresh,
) {
    let modules: std::collections::BTreeSet<usize> = modules.into_iter().collect();
    let mut tables = Tables::default();
    for here in modules {
        // While the statements are out of the graph, their module has no table to build.
        tables.get(graph, here, "");
        let mut stmts = std::mem::take(&mut graph.modules[here].ast.stmts);
        let mut names = Names {
            graph,
            here,
            tables: &mut tables,
            fresh,
            own: HashSet::new(),
            imports: Vec::new(),
        };
        walk_block(&mut stmts, &mut names);
        let (own, imports) = (names.own, names.imports);
        if !own.is_empty() {
            let arm_names = ArmNames::of(&stmts, graph, here);
            free_captured(&mut stmts, &own, &arm_names);
        }
        graph.modules[here].ast.stmts = stmts;
        for (target, name, alias) in imports {
            let modules = &graph.modules;
            let known = |s: &Stmt| {
                if let StmtKind::Import(Import::Module { alias: Some(a), .. }) = &s.kind {
                    *a == alias
                } else if let StmtKind::Import(Import::From { names, .. }) = &s.kind {
                    names.iter().any(|(_, a)| a.as_ref() == Some(&alias))
                } else {
                    false
                }
            };
            if !modules[here].ast.stmts.iter().any(known) {
                inject_import(graph, here, target, name, &alias);
            }
        }
    }
}

struct Names<'a> {
    graph: &'a ModuleGraph,
    /// The module that has the code.
    here: usize,
    tables: &'a mut Tables,
    fresh: &'a mut Fresh,
    /// The identifiers that mean a top-level name of `here`.
    own: HashSet<u32>,
    /// The hidden imports the names need: the module, the name in it or None for the module, the alias.
    imports: Vec<(usize, Option<String>, String)>,
}

/// What stands for a quoted name.
enum Spelling {
    /// This name.
    Name(String),
    /// This member of the module or the enum with that name.
    Member(String, String),
}

impl Names<'_> {
    /// The spelling of `quoted` here, or None when it is no quoted name, or a settled one. The flag
    /// says that it means a top-level name of this module.
    fn spell(&mut self, quoted: &str) -> Option<(Spelling, bool)> {
        let (at, file, name) = split_quoted(self.graph, quoted)?;
        // A `module_head`.
        if name.contains('$') {
            return None;
        }
        let meaning = self.tables.get(self.graph, at, name);
        if at == self.here {
            // `a.b` binds the head `a` too.
            let dotted = format!("{name}.");
            let bound =
                meaning.is_some() || self.tables.0[&at].keys().any(|k| k.starts_with(&dotted));
            return Some((Spelling::Name(name.to_string()), bound));
        }
        let mut import = |target: usize, member: Option<String>, alias: String| {
            self.imports.push((target, member, alias.clone()));
            alias
        };
        let spelling = match meaning {
            None => Spelling::Name(name.to_string()),
            Some(Meaning::Decl(target, decl)) => {
                Spelling::Name(import(target, Some(decl), quoted.to_string()))
            }
            Some(Meaning::Module(target)) => {
                Spelling::Name(import(target, None, quoted.to_string()))
            }
            Some(Meaning::Live(target, decl)) => {
                let module = &self.graph.modules[target];
                let alias = module_head(module.file, &module.label());
                Spelling::Member(import(target, None, alias), decl)
            }
            Some(Meaning::Variant(enum_name, variant)) => {
                let Some((Spelling::Name(head), _)) = self.spell(&module_name(file, &enum_name))
                else {
                    return Some((Spelling::Name(name.to_string()), false));
                };
                Spelling::Member(head, variant)
            }
        };
        Some((spelling, false))
    }

    /// The module that the dotted path `e` names, when the quote's module imports it by that path.
    fn dotted_module(&mut self, e: &Expr) -> Option<String> {
        let path = crate::ast::dotted_path(e)?;
        let (at, _, name) = split_quoted(self.graph, &path)?;
        if at == self.here {
            return None;
        }
        match self.tables.get(self.graph, at, name)? {
            Meaning::Module(target) => {
                self.imports.push((target, None, path.clone()));
                Some(path)
            }
            Meaning::Decl(..) | Meaning::Live(..) | Meaning::Variant(..) => None,
        }
    }

    fn head(&mut self, name: &mut String) {
        match self.spell(name) {
            Some((Spelling::Name(new), _)) => *name = new,
            Some((Spelling::Member(module, member), _)) => *name = format!("{module}.{member}"),
            None => {}
        }
    }

    fn pattern(&mut self, p: &mut Pattern) {
        match p {
            Pattern::Ident(name, _, id) => match self.spell(name) {
                Some((Spelling::Name(new), _)) => *name = new,
                Some((Spelling::Member(head, member), _)) => {
                    *p = Pattern::Variant {
                        name: member,
                        id: *id,
                        bindings: Vec::new(),
                        enum_name: Some(head),
                        module_name: None,
                    }
                }
                None => {}
            },
            Pattern::Variant {
                name,
                bindings,
                enum_name,
                module_name,
                ..
            } => {
                if let Some(head) = module_name.as_mut().or(enum_name.as_mut()) {
                    self.head(head);
                } else {
                    match self.spell(name) {
                        Some((Spelling::Name(new), _)) => *name = new,
                        Some((Spelling::Member(head, member), _)) => {
                            *enum_name = Some(head);
                            *name = member;
                        }
                        None => {}
                    }
                }
                bindings.iter_mut().for_each(|b| self.pattern(b));
            }
            Pattern::Tuple(ps) | Pattern::Or(ps) => ps.iter_mut().for_each(|p| self.pattern(p)),
            Pattern::Carrier { inner, .. } => self.pattern(inner),
            Pattern::Literal(_) | Pattern::Range { .. } | Pattern::Wildcard => {}
        }
    }
}

impl Visitor for Names<'_> {
    fn expr(&mut self, e: &mut Expr) -> bool {
        if let Some(module) = self.dotted_module(e) {
            e.kind = ExprKind::Ident(module);
        } else if let ExprKind::Ident(name) = &mut e.kind {
            match self.spell(name) {
                Some((Spelling::Name(new), own)) => {
                    *name = new;
                    if own {
                        self.own.insert(e.id.0);
                    }
                }
                Some((Spelling::Member(head, name), _)) => {
                    let head = Expr::new(ExprKind::Ident(head), self.fresh.place(e.span));
                    e.kind = ExprKind::Field {
                        obj: Box::new(head),
                        name,
                        name_span: e.span,
                    };
                }
                None => {}
            }
        }
        true
    }

    fn binder(&mut self, binder: Binder<'_>) {
        if let Binder::Arm(p) = binder {
            self.pattern(p);
        }
    }

    /// A bound `lib.Shape` is one name, and so is a module imported as `a.b`.
    fn type_head(&mut self, name: &mut String) {
        if let Some((at, file, bare)) = split_quoted(self.graph, name)
            && let Some((module, member)) = bare.rsplit_once('.')
            && self.tables.get(self.graph, at, bare).is_none()
        {
            let mut head = module_name(file, module);
            self.head(&mut head);
            *name = format!("{head}.{member}");
        } else {
            self.head(name);
        }
    }

    /// The call gets its arguments as syntax, so the names in them stay quoted until it has run.
    fn macro_args(&self) -> bool {
        false
    }
}

/// Give a hidden spelling to each parameter and local in `stmts` that catches an identifier in `own`,
/// which means a top-level name of the module.
fn free_captured(stmts: &mut [Stmt], own: &HashSet<u32>, arm_names: &ArmNames) {
    let free = |code: &mut Block| {
        let mut caught: HashSet<String> = HashSet::new();
        let reads = crate::compiler::free_reads(code);
        visit_exprs_in_block(code, &mut |e| {
            if let ExprKind::Ident(name) = &e.kind
                && own.contains(&e.id.0)
                && !reads.contains(&e.id.0)
            {
                caught.insert(name.clone());
            }
            true
        });
        if caught.is_empty() {
            return;
        }
        // The copy number keeps the name apart from the locals of a quote (`freshen::number_copy`).
        let hidden = |name: &str, at: ArmAt| {
            (caught.contains(name) && !arm_names.holds(name, at))
                .then(|| format!("{}$0", hidden_local(name, NodeId::fresh().0)))
        };
        crate::desugar::rename_binders(code, &hidden, own);
    };
    // A method's or a top-level fn's own name is no local of its body.
    let in_fn = |params: &mut Vec<Param>, body: &mut Block| {
        let decl = FnDecl {
            name: "$".to_string(),
            attrs: Vec::new(),
            name_span: Span::default(),
            type_params: Vec::new(),
            where_bounds: Vec::new(),
            params: std::mem::take(params),
            ret: None,
            body: std::mem::take(body),
            body_source: None,
            is_generator: false,
            is_test: false,
            inline_expr_body: false,
            doc: None,
        };
        let mut code = vec![Stmt {
            kind: StmtKind::Fn(decl),
            span: Span::default(),
        }];
        free(&mut code);
        if let Some(StmtKind::Fn(decl)) = code.pop().map(|s| s.kind) {
            (*params, *body) = (decl.params, decl.body);
        }
    };
    for stmt in stmts {
        if let StmtKind::Fn(decl) = &mut stmt.kind {
            in_fn(&mut decl.params, &mut decl.body);
        } else if let StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. } =
            &mut stmt.kind
        {
            for decl in methods {
                in_fn(&mut decl.params, &mut decl.body);
            }
        } else if let StmtKind::Protocol { methods, .. } = &mut stmt.kind {
            for sig in methods {
                if let Some(body) = &mut sig.body {
                    in_fn(&mut sig.params, body);
                }
            }
        } else {
            let span = stmt.span;
            let kind = std::mem::replace(&mut stmt.kind, StmtKind::Return(None));
            let mut code = vec![Stmt { kind, span }];
            free(&mut code);
            if let Some(done) = code.pop() {
                *stmt = done;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// The editor shows the user's own text: a parameter that a quoted name displaced keeps its
    /// name, its hover, its definition and its uses, and a hidden import shows nowhere.
    #[test]
    fn the_editor_shows_no_hidden_name() {
        use crate::editor;
        let dir = crate::test_support::TmpDir::new();
        dir.write(
            "lib.chz",
            "import std.meta\nV := 1\nfn far() -> int {\n    return 1\n}\n\
             @macro\nfn away() -> std.meta.Expr {\n    return @quote: far() + V\n}\n",
        );
        let src = "import std.meta\nimport away from lib\nfn n() -> int {\n    return 1\n}\n\
                   @macro\nfn one() -> std.meta.Expr {\n    return @quote: n()\n}\n\
                   fn f(n: int) -> int {\n    x := @one() + @away()\n    return n + x\n}\nprint(f(n=2))\n";
        let path = dir.write("main.chz", src);
        assert!(editor::diagnostics(&path, src).is_empty());
        let hover = editor::hover(&path, src, 11, 11).expect("a hover");
        assert!(format!("{hover:?}").contains("int"), "{hover:?}");
        let def = editor::definition(&path, src, 11, 11).expect("a definition");
        assert!(format!("{def:?}").contains('9'), "{def:?}");
        assert!(editor::references(&path, src, 11, 11).len() >= 2);
        let hover = editor::hover(&path, src, 13, 6).expect("a hover");
        assert!(format!("{hover:?}").contains("n: int"), "{hover:?}");
        assert!(!format!("{hover:?}").contains('$'), "{hover:?}");
        let names = editor::completions(&path, src, 11, 11).items;
        let labels = format!("{names:?}");
        assert!(
            labels.contains("\"n\"") && !labels.contains('$'),
            "{labels}"
        );
        assert!(!labels.contains("\"far\""), "{labels}");
    }
}
