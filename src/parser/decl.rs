//! Parser: declarations: fns, type params, `where` bounds, protocols, extern and native decls,
//! params, structs, aliases, enums.
//! Split out of `src/parser/mod.rs`. `super::*` is the parent module.

use super::stmt::body_contains_yield;
use super::*;
use crate::lexer::Token;

const EMPTY_ENUM: &str = "empty enums are not supported; an enum needs at least one variant";
const PROTOCOL_BODY_LINE: &str = "a protocol body holds only `fn` signatures; name the protocols \
     it builds on in its header: `protocol P(Q, R) { … }`";
const EMPTY_PROTOCOL_LIST: &str =
    "a protocol list needs at least one protocol; drop the `()` to list none";

impl Parser {
    /// `test fn …` — consume the `test` modifier, parse the following `fn`, and tag it `is_test`.
    /// Shared by the free-fn site (`parse_stmt`) and the struct-method site (`parse_struct`).
    pub(super) fn parse_test_fn(
        &mut self,
        allow_defaults: bool,
        member: bool,
        has_attrs: bool,
    ) -> PResult<FnDecl> {
        self.expect(&Token::Test)?;
        if !self.check(&Token::Fn) {
            return Err(self.err("`test` must be followed by `fn`".to_string()));
        }
        let mut decl = self.parse_fn(allow_defaults, member, has_attrs)?;
        decl.is_test = true;
        Ok(decl)
    }

    /// Is this the start of a `test "name" { }`? The other `test` is `test fn`.
    pub(super) fn at_test_block(&self) -> bool {
        self.check(&Token::Test) && self.peek_at(1) != &Token::Fn
    }

    /// `test "name"`: the `test` keyword and the name, a `Str` or an `Interp`.
    fn parse_test_name(&mut self) -> PResult<Expr> {
        self.expect(&Token::Test)?;
        if !matches!(self.peek(), Token::Str(_)) {
            return Err(self.err("a test needs a name: write `test \"name\" { }`".to_string()));
        }
        let start = self.cur_start();
        let name = self.parse_primary()?;
        self.note_expr(name.id, start);
        if let ExprKind::Str(text) = &name.kind
            && let Some(why) = crate::ast::test_name_error(text)
        {
            return Err(ParseError {
                message: why.to_string(),
                span: name.span,
            });
        }
        Ok(name)
    }

    /// A top-level `test "name" { }`: a `fn` with no parameters, tagged `is_test`, whose name no
    /// identifier equals ([`crate::ast::test_fn_name`]).
    pub(super) fn parse_test(&mut self) -> PResult<StmtKind> {
        let doc = self.doc_above(self.cur_span().line);
        let name = self.parse_test_name()?;
        let ExprKind::Str(text) = &name.kind else {
            return Err(ParseError {
                message: "the name of a top-level test must be a plain string, without `{ }`"
                    .to_string(),
                span: name.span,
            });
        };
        self.open_block()?;
        let body = self.parse_block_rest()?;
        Ok(StmtKind::Fn(FnDecl {
            name: crate::ast::test_fn_name(text),
            attrs: Vec::new(),
            name_span: name.span,
            type_params: Vec::new(),
            where_bounds: Vec::new(),
            params: Vec::new(),
            ret: None,
            // A test gives its caller nothing, so a `yield` in one is an error.
            is_generator: false,
            body,
            body_source: None,
            is_test: true,
            inline_expr_body: false,
            doc,
        }))
    }

    /// A `test "name" { }` in a block: the call `$test(name, fn() { … })`
    /// ([`crate::ast::NESTED_TEST`]), so every walk of the tree reads the body as a closure's. The
    /// checker says where one may stand.
    pub(super) fn parse_nested_test(&mut self) -> PResult<StmtKind> {
        let (span, start) = (self.cur_span(), self.cur_start());
        let name = self.parse_test_name()?;
        let body_span = self.cur_span();
        self.open_block()?;
        let body = ClosureBody::Block(self.parse_block_rest()?);
        let expr = |kind, span| Expr {
            id: crate::ast::NodeId::fresh(),
            kind,
            span,
        };
        let body = expr(
            ExprKind::Closure {
                params: Vec::new(),
                ret: None,
                body,
            },
            body_span,
        );
        let callee = expr(ExprKind::Ident(crate::ast::NESTED_TEST.to_string()), span);
        let call = expr(
            ExprKind::Call {
                callee: Box::new(callee),
                args: vec![name, body],
                named: Vec::new(),
                type_args: Vec::new(),
                bracket: None,
            },
            span,
        );
        self.note_expr(call.id, start);
        Ok(StmtKind::Expr(call))
    }

    /// A fn's body, whether it is `:` and one expression, which is what the fn returns (as in a
    /// closure `fn(x): expr`), and whether it is a generator's.
    fn parse_fn_body(&mut self) -> PResult<(Block, bool, bool)> {
        let inline = self.check(&Token::Colon);
        let body = if inline {
            vec![self.parse_colon_body(ValueSite::FnBody)?]
        } else {
            self.parse_block()?
        };
        let is_generator = body_contains_yield(&body);
        Ok((body, inline && !is_generator, is_generator))
    }

    /// [`Self::parse_fn_body`], with the body as written.
    fn parse_fn_body_text(&mut self) -> PResult<((Block, bool, bool), Option<String>)> {
        if self.check(&Token::Colon) {
            let (body, source) = self.with_source(Self::parse_fn_body)?;
            let text = source.map(|s| s.text[1..].trim_start().to_string());
            return Ok((body, text));
        }
        self.open_block()?;
        let (body, source) = self.with_block_source(Self::parse_block_stmts)?;
        self.expect(&Token::BlockClose)?;
        let is_generator = body_contains_yield(&body);
        Ok(((body, false, is_generator), source.map(|s| s.text)))
    }

    /// `member` is true for a method in a struct, enum or native-struct body: its name may be `from`.
    /// `has_attrs` says that attributes stand above the `fn`: a macro may then ask for the body's text.
    pub(super) fn parse_fn(
        &mut self,
        allow_defaults: bool,
        member: bool,
        has_attrs: bool,
    ) -> PResult<FnDecl> {
        // doc = comment run immediately above the `fn` keyword line (covers methods too — they all
        // route through here). For `test fn` the modifier is on the same line, so the `fn` line works.
        let doc = self.doc_above(self.cur_span().line);
        self.expect(&Token::Fn)?;
        let name_span = self.cur_span();
        let name = if member {
            self.expect_member_name()?
        } else {
            self.expect_ident()?
        };
        let type_params = self.parse_type_params()?;
        self.expect(&Token::LParen)?;
        let params = self.parse_params(allow_defaults)?;
        self.expect(&Token::RParen)?;
        let ret = if self.eat(&Token::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        // Optional `where T: Bound, …` clause after the return type (before the body colon). The
        // checker merges these bounds into the matching `type_params` entry.
        let where_bounds = self.parse_where_bounds()?;
        let ((body, inline_expr_body, is_generator), body_source) = if has_attrs {
            self.parse_fn_body_text()?
        } else {
            (self.parse_fn_body()?, None)
        };
        Ok(FnDecl {
            name,
            attrs: Vec::new(),
            name_span,
            type_params,
            where_bounds,
            params,
            ret,
            body,
            body_source,
            is_generator,
            is_test: false,
            inline_expr_body,
            doc,
        })
    }

    /// Optional `[T, U: Bound, …]` generic-parameter list immediately after a `fn`/`struct` name.
    /// Returns an empty vec when there's no `[`. Decl-site only — distinct from `parse_type`'s use
    /// of `[` for generic *arguments* (`List[int]`).
    fn parse_type_params(&mut self) -> PResult<Vec<TypeParam>> {
        let mut params = Vec::new();
        if self.eat(&Token::LBracket) {
            loop {
                let name_span = self.cur_span();
                let name = self.expect_ident()?;
                if params.iter().any(|p: &TypeParam| p.name == name) {
                    return Err(self.err(format!("duplicate type parameter '{name}'")));
                }
                // `T`, `T: Comparable`, multi-bound `T: Add + Mul`, or parameterized `S: Iterator[T]`.
                let mut bounds = Vec::new();
                if self.eat(&Token::Colon) {
                    bounds.push(self.parse_bound()?);
                    while self.eat(&Token::Plus) {
                        bounds.push(self.parse_bound()?);
                    }
                }
                params.push(TypeParam {
                    name,
                    name_span,
                    bounds,
                });
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
            self.expect(&Token::RBracket)?;
        }
        Ok(params)
    }

    /// Optional `where T: Bound, U: Add + Mul, …` clause after a fn/native-fn signature. Returns an
    /// empty vec when there's no `where`. Each entry is `IDENT : bound (+ bound)*`, comma-separated,
    /// and the bound is required ([`WHERE_BOUND`])
    /// (no surrounding brackets) — the same per-entry shape as one `parse_type_params` entry, reusing
    /// [`parse_bound`]. Purely a bound-list: the checker (`fn_sig`) merges each entry's bounds into the
    /// matching declared type parameter, so a where entry is meaningful only for a `[T]`-declared param.
    fn parse_where_bounds(&mut self) -> PResult<Vec<TypeParam>> {
        let mut params = Vec::new();
        if self.eat(&Token::Where) {
            loop {
                let name_span = self.cur_span();
                let name = self.expect_ident()?;
                let mut bounds = Vec::new();
                if !self.eat(&Token::Colon)
                    || !(matches!(self.peek(), Token::Ident(_) | Token::NoneKw)
                        || self.at_unit_bound())
                {
                    return Err(self.err(WHERE_BOUND.to_string()));
                }
                bounds.push(self.parse_where_bound()?);
                while self.eat(&Token::Plus) {
                    bounds.push(self.parse_where_bound()?);
                }
                params.push(TypeParam {
                    name,
                    name_span,
                    bounds,
                });
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        Ok(params)
    }

    fn at_unit_bound(&self) -> bool {
        self.check(&Token::LParen) && self.peek_at(1) == &Token::RParen
    }

    /// One bound of a `where` entry: a [`parse_bound`], or `()`, which pins the parameter to the unit
    /// type as `where T: int` pins it to `int`.
    fn parse_where_bound(&mut self) -> PResult<Bound> {
        if !self.at_unit_bound() {
            return self.parse_bound();
        }
        self.advance();
        self.advance();
        Ok(Bound {
            name: crate::lexer::UNIT.to_string(),
            args: Vec::new(),
        })
    }

    /// A single protocol bound on a type parameter: a name, optionally with `[T, …]` type arguments
    /// (`Iterator[T]`). The args reuse `parse_type`, so any type expression is accepted syntactically;
    /// only `Iterator` gives its args meaning in the checker. The name may be module-qualified
    /// (`m.Factory`, TICKET-173): the parser reads any dotted path and keeps its dotted source
    /// spelling, which `Checker::protocol_key` resolves; the checker refuses a 3+ segment path.
    fn parse_bound(&mut self) -> PResult<Bound> {
        let mut name = self.expect_ident()?;
        while self.eat(&Token::Dot) {
            name = format!("{name}.{}", self.expect_ident()?);
        }
        let mut args = Vec::new();
        if self.eat(&Token::LBracket) {
            args.push(self.parse_type()?);
            while self.eat(&Token::Comma) {
                args.push(self.parse_type()?);
            }
            self.expect(&Token::RBracket)?;
        }
        Ok(Bound { name, args })
    }

    /// Optional `(P, m.Q[X], …)` protocol list after a struct/enum name and its type parameters:
    /// the protocols the type satisfies (Rust's `impl P for T`). Each entry is a [`parse_bound`];
    /// a trailing comma is allowed and an empty `()` is an error. Empty when there is no `(`.
    fn parse_protocol_list(&mut self) -> PResult<Vec<ListedProtocol>> {
        let mut list = Vec::new();
        if !self.eat(&Token::LParen) {
            return Ok(list);
        }
        if self.check(&Token::RParen) {
            return Err(self.err(EMPTY_PROTOCOL_LIST.to_string()));
        }
        loop {
            let span = self.cur_span();
            list.push(ListedProtocol {
                bound: self.parse_bound()?,
                span,
            });
            if !self.eat(&Token::Comma) || self.check(&Token::RParen) {
                break;
            }
        }
        self.expect(&Token::RParen)?;
        Ok(list)
    }

    /// A method signature inside a `protocol` block: `fn name(params) -> ret`, then either NEWLINE
    /// (a required method) or a body (a default the listing type inherits). The body is parsed
    /// exactly like an [`parse_fn`] body (inline single statement or block). A `native fn`
    /// line is not a protocol method (the mechanism is retired), so `native` fails `expect(fn)`.
    fn parse_fn_sig(&mut self) -> PResult<MethodSig> {
        let doc = self.doc_above(self.cur_span().line);
        self.expect(&Token::Fn)?;
        let name_span = self.cur_span();
        let name = self.expect_member_name()?;
        self.expect(&Token::LParen)?;
        let params = self.parse_params(false)?;
        self.expect(&Token::RParen)?;
        let ret = if self.eat(&Token::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        // A method may carry a default body: `fn describe(self) -> str: "…"`.
        let (body, inline_expr_body, is_generator) =
            if self.check(&Token::Colon) || self.check(&Token::BlockOpen) {
                let (block, inline_expr_body, is_generator) = self.parse_fn_body()?;
                (Some(block), inline_expr_body, is_generator)
            } else {
                (None, false, false)
            };
        Ok(MethodSig {
            name,
            attrs: Vec::new(),
            name_span,
            params,
            ret,
            body,
            inline_expr_body,
            is_generator,
            doc,
        })
    }

    pub(super) fn parse_protocol(&mut self) -> PResult<StmtKind> {
        let doc = self.doc_above(self.cur_span().line);
        self.expect(&Token::Protocol)?;
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        // `protocol Container[T]` — optional type parameters, reusing the generic fn/struct parser.
        let type_params = self.parse_type_params()?;
        // `protocol Comparable(Eq)` — the protocols this one builds on (Rust's `trait Ord: Eq`), in
        // the same list a struct uses. With no `:` after it the protocol is a bodyless bundle:
        // `protocol Arithmetic(Add, Sub, Mul, Div)`.
        let embeds: Vec<Bound> = self
            .parse_protocol_list()?
            .into_iter()
            .map(|e| e.bound)
            .collect();
        if !embeds.is_empty() && self.at_line_end() {
            self.expect_stmt_end()?;
            return Ok(StmtKind::Protocol {
                name,
                name_span,
                type_params,
                methods: Vec::new(),
                embeds,
                doc,
            });
        }
        self.open_block()?;
        let mut methods = Vec::new();
        self.skip_newlines();
        // A protocol body line is an `fn` signature (required or a default body).
        // The protocols it builds on go in the header, never in the body.
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            if !self.check(&Token::Fn) && !self.at_attribute() {
                return Err(self.err(PROTOCOL_BODY_LINE.to_string()));
            }
            let attrs = self.parse_attrs()?;
            let mut sig = self.parse_fn_sig()?;
            sig.attrs = attrs;
            self.expect_stmt_end()?;
            methods.push(sig);
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        Ok(StmtKind::Protocol {
            name,
            name_span,
            type_params,
            methods,
            embeds,
            doc,
        })
    }

    /// A body-less C function signature inside an `extern "lib"` block: `fn name(params) -> ret`
    /// then NEWLINE. Mirrors [`parse_fn_sig`] but produces an [`ExternFn`] carrying its own span (for
    /// per-fn marshallability diagnostics) and forbids default arguments.
    fn parse_extern_fn(&mut self) -> PResult<ExternFn> {
        let span = self.cur_span();
        self.expect(&Token::Fn)?;
        let name = self.expect_ident()?;
        self.expect(&Token::LParen)?;
        let (params, c_variadic) = self.parse_params_ext(false, true)?;
        self.expect(&Token::RParen)?;
        let ret = if self.eat(&Token::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        Ok(ExternFn {
            name,
            params,
            ret,
            span,
            c_variadic,
        })
    }

    /// Dispatch a top-level `native …` declaration: `native struct Name` and `native enum Name` own
    /// a block (like `struct`/`enum`); the bodyless `native fn`/`native ctor` forms are
    /// line-terminated. Dispatch on the word after `native`. `#[inline(never)]` keeps its
    /// `StmtKind`-sized call slots out of the recursive [`parse_stmt`] frame (see the call site).
    #[inline(never)]
    pub(super) fn parse_native_decl(&mut self) -> PResult<StmtKind> {
        if self.peek_at(1) == &Token::Struct {
            self.parse_native_struct()
        } else if self.peek_at(1) == &Token::Enum {
            self.parse_native_enum()
        } else if self.peek_at(1) == &Token::Type {
            self.parse_native_type()
        } else {
            let k = self.parse_native(false)?;
            self.expect_stmt_end()?;
            Ok(k)
        }
    }

    /// `native type NAME` / `native type NAME = <type>` (TICKET-218): a line-terminated std-only
    /// type export. The checker restricts the underlying type to `int`/`float`.
    fn parse_native_type(&mut self) -> PResult<StmtKind> {
        let span = self.cur_span();
        let doc = self.doc_above(span.line);
        self.expect(&Token::Native)?;
        self.expect(&Token::Type)?;
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        let underlying = if self.eat(&Token::Assign) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect_stmt_end()?;
        Ok(StmtKind::NativeType {
            name,
            name_span,
            underlying,
            span,
            doc,
        })
    }

    /// A body-less `native fn NAME(params) -> ret` / `native ctor NAME(params) -> ret` declaration
    /// (prelude/std-only, top-level). Mirrors [`parse_extern_fn`] (bodyless, `parse_params(false)`,
    /// optional `-> ret`, NEWLINE-terminated by the caller) but discriminates on the `fn`/`ctor`
    /// keyword after `native` into a [`NativeKind`]. `ctor` is a plain identifier (not a keyword), so
    /// it is matched via `expect_ident`. An UNANNOTATED param → dynamic (`Ty::Unknown` in the
    /// checker); a missing `-> ret` → native/never (`Ty::Unknown` return).
    fn parse_native(&mut self, in_struct: bool) -> PResult<StmtKind> {
        let span = self.cur_span();
        self.expect(&Token::Native)?;
        let kind = if self.eat(&Token::Fn) {
            NativeKind::Fn
        } else {
            let word_span = self.cur_span();
            let word = self.expect_ident()?;
            if word != "ctor" {
                return Err(ParseError {
                    message: "expected 'fn' or 'ctor' after 'native'".to_string(),
                    span: word_span,
                });
            }
            NativeKind::Ctor
        };
        let name_span = self.cur_span();
        let name = if in_struct {
            self.expect_member_name()?
        } else {
            self.expect_ident()?
        };
        // Optional method-/fn-own generic params: `native fn map[U](self, f: fn(T) -> U) -> List[U]`.
        // `parse_type_params` only consumes on a leading `[`, so a plain `native fn f(...)` is
        // unaffected. On a native METHOD these are the method's own `[U]` (distinct from the enclosing
        // `native struct`'s `[T]`); the harvest routes them through the generic-method path.
        let type_params = self.parse_type_params()?;
        self.expect(&Token::LParen)?;
        // Phase 4f — accept a DEFAULTED trailing param (`timeout_ms: int = 0`), the file-backed
        // spelling of an optional tail. The grammar already permits it (`<params>`
        // in `<nativeDecl>` admits `IDENT COLON <type> ASSIGN <expr>`); the default is a marker
        // only (desugar's `collect_module_reg` ignores `StmtKind::Native`, so it is never injected
        // at a call site). The checker still rejects a `native` decl in a USER module outright.
        let params = self.parse_params(true)?;
        // A `native fn` inside a `native struct` body is an instance method when its first
        // parameter is a bare `self` (harvest strips it), and a static method otherwise, as in a
        // user struct. A module-level `native fn`/`native ctor` is a free function and must NOT
        // take `self`. `self` is a plain identifier, valid ONLY as the first parameter.
        let first_is_self = params.first().is_some_and(Param::is_self);
        if !in_struct && first_is_self {
            return Err(ParseError {
                message: "module-level `native fn` cannot take `self`".to_string(),
                span: name_span,
            });
        }
        // `self` is the receiver and is valid ONLY as the first parameter (mirror user struct rules).
        if let Some(p) = params.iter().skip(1).find(|p| p.is_self()) {
            return Err(ParseError {
                message: "`self` is only valid as the first parameter".to_string(),
                span: p.name_span,
            });
        }
        self.expect(&Token::RParen)?;
        let ret = if self.eat(&Token::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        // Optional `where T: Bound` clause — a native METHOD sig (`native fn sort(self) -> nil where
        // T: Comparable`) whose bounds name the enclosing native struct's type param, enforced at each
        // call site by the checker's List/Map/Set method-dispatch arm.
        let where_bounds = self.parse_where_bounds()?;
        Ok(StmtKind::Native(NativeDecl {
            name,
            name_span,
            kind,
            type_params,
            params,
            ret,
            where_bounds,
            span,
            // `span` is the `native` keyword line — the same key every other decl's `doc_above`
            // uses. The comment run above the decl is its one-line doc (`std/*.chz` owns it).
            doc: self.doc_above(span.line),
        }))
    }

    /// `native struct NAME[T…]` then a block of body-less field declarations — the TYPE-level
    /// analog of [`parse_native`] (`native fn`/`native ctor`). Prelude/std-only (the checker's hoist
    /// rejects it in a user module); a nested one is already rejected in [`parse_stmt`], which refuses
    /// every [`Self::item_keyword`] (`native` included) in a block. Fields-only for phase 4a: a method sig (`fn`/`test`) or a field
    /// `= default` inside the body is a parse error (bodyless native method sigs are a phase-4b
    /// follow-up). Mirrors [`parse_struct`]'s field loop but with no methods/defaults.
    fn parse_native_struct(&mut self) -> PResult<StmtKind> {
        let span = self.cur_span();
        let doc = self.doc_above(span.line);
        self.expect(&Token::Native)?;
        self.expect(&Token::Struct)?;
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        let type_params = self.parse_type_params()?;
        let protocols = self.parse_protocol_list()?;
        self.open_block()?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        let mut bodied_methods = Vec::new();
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            // Phase 4c — a body-less `native fn` inside the struct body is a METHOD sig, harvested into
            // the native type's method table. Its runtime dispatch stays native (name-keyed).
            if self.check(&Token::Native) {
                let StmtKind::Native(decl) = self.parse_native(true)? else {
                    return Err(self.err(
                        "native struct methods must be `native fn` declarations".to_string(),
                    ));
                };
                self.expect_member_end("native method", &decl.name)?;
                methods.push(decl);
                self.skip_newlines();
                continue;
            }
            // Phase 4c-followup — a BODIED `fn name(self, …) -> T: <body>` is a Chezzi method on the
            // native handle (mixed with the bodyless `native fn` sigs). Unlike them it IS compiled to
            // bytecode (routed via `Program::native_methods`), so `parse_fn` (which flags a generator
            // via a `yield` in the body) parses it into `bodied_methods`. A `test fn` stays rejected.
            if self.check(&Token::Fn) {
                bodied_methods.push(self.parse_fn(true, true, false)?);
                self.expect_stmt_end()?;
                self.skip_newlines();
                continue;
            }
            if self.check(&Token::Test) {
                return Err(self.err(
                    "a native struct cannot carry a `test fn` (declare fields, `native fn` sigs, or bodied `fn` methods)"
                        .to_string(),
                ));
            }
            let fname_span = self.cur_span();
            let fdoc = self.doc_above(fname_span.line);
            let fname = self.expect_ident()?;
            self.expect(&Token::Colon)?;
            let ty = self.parse_type()?;
            if self.at_type_assign() {
                return Err(self.err(
                    "native struct fields cannot have default values (the layout is native)"
                        .to_string(),
                ));
            }
            self.expect_member_end("native struct field", &fname)?;
            fields.push(Field {
                name: fname,
                attrs: Vec::new(),
                name_span: fname_span,
                ty,
                default: None,
                default_source: None,
                doc: fdoc,
            });
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        Ok(StmtKind::NativeStruct {
            name,
            name_span,
            type_params,
            protocols,
            fields,
            methods,
            bodied_methods,
            span,
            doc,
        })
    }

    /// `native enum NAME[T…]` then a block of body-less variants (optionally followed by
    /// body-less `native fn` methods) — the ENUM-level analog of [`parse_native_struct`]. Prelude/std-
    /// only (the checker's hoist rejects it in a user module); a nested one is already rejected in
    /// [`parse_stmt`], which refuses every [`Self::item_keyword`] (`native` included) in a block. Reuses [`parse_enum`]'s variant loop (an IDENT
    /// with an optional `(typeList)` payload) and [`parse_native`]`(true)` for the self-declaring
    /// methods; like `parse_enum`, variants must precede methods. A bodied `fn` is a Chezzi method
    /// (`bodied_methods`); a `test fn` is a parse error. Phase 5b: file-backs the reserved `Option`/`Result` variant shape.
    ///
    /// `#[inline(never)]` — like a cold decl-parsing helper, this must NOT be inlined into the mutually
    /// recursive [`parse_stmt`] (its several `Vec` locals would enlarge every `parse_stmt` frame on the
    /// nested-block recursion path, tightening the `MAX_DEPTH`-vs-stack margin the `deep_nesting_errors_not_crash`
    /// guard test relies on). It is called at most once per top-level `native enum`, so out-of-lining is free.
    #[inline(never)]
    fn parse_native_enum(&mut self) -> PResult<StmtKind> {
        let span = self.cur_span();
        let doc = self.doc_above(span.line);
        self.expect(&Token::Native)?;
        self.expect(&Token::Enum)?;
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        let type_params = self.parse_type_params()?;
        let protocols = self.parse_protocol_list()?;
        self.open_block()?;
        let mut variants = Vec::new();
        let mut methods = Vec::new();
        let mut bodied_methods = Vec::new();
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            // A body-less `native fn` inside the enum body is a METHOD sig (leading bare `self`).
            if self.check(&Token::Native) {
                let StmtKind::Native(decl) = self.parse_native(true)? else {
                    return Err(self
                        .err("native enum methods must be `native fn` declarations".to_string()));
                };
                self.require_native_enum_self(&decl.params, decl.name_span)?;
                self.expect_member_end("native method", &decl.name)?;
                methods.push(decl);
                self.skip_newlines();
                continue;
            }
            // A bodied `fn name(self, …)` is a Chezzi method, compiled as a user enum's method is.
            if self.check(&Token::Fn) {
                let decl = self.parse_fn(true, true, false)?;
                self.require_native_enum_self(&decl.params, decl.name_span)?;
                bodied_methods.push(decl);
                self.expect_stmt_end()?;
                self.skip_newlines();
                continue;
            }
            if self.check(&Token::Test) {
                return Err(self.err(
                    "a native enum cannot carry a `test fn` (declare variants, `native fn` sigs, or bodied `fn` methods)"
                        .to_string(),
                ));
            }
            // A variant after a method is a structuring error (mirror `parse_enum`).
            if !methods.is_empty() || !bodied_methods.is_empty() {
                return Err(self.err("enum variants must be declared before methods".to_string()));
            }
            let vname_span = self.cur_span();
            let vdoc = self.doc_above(vname_span.line);
            let vname = self.expect_ident_or_none()?;
            let mut payload = Vec::new();
            if self.eat(&Token::LParen) {
                if !self.check(&Token::RParen) {
                    loop {
                        payload.push(self.parse_type()?);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                }
                self.expect(&Token::RParen)?;
            }
            self.expect_member_end("enum variant", &vname)?;
            variants.push(Variant {
                name: vname,
                attrs: Vec::new(),
                name_span: vname_span,
                payload,
                doc: vdoc,
            });
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        self.require_variant(name_span, &variants)?;
        Ok(StmtKind::NativeEnum {
            name,
            name_span,
            type_params,
            protocols,
            variants,
            methods,
            bodied_methods,
            span,
            doc,
        })
    }

    /// A native enum method, bodied or not, is reached through a value: it takes `self`.
    fn require_native_enum_self(&self, params: &[Param], name_span: Span) -> PResult<()> {
        if params.first().is_some_and(Param::is_self) {
            return Ok(());
        }
        Err(ParseError {
            message: "a native enum method must declare `self` as its first parameter \
                      (a native enum has no static methods)"
                .to_string(),
            span: name_span,
        })
    }

    /// `extern "lib"` then a block of body-less C function signatures. Mirrors
    /// [`parse_protocol`]: the library name is a string literal, the body is `open_block` + a loop of
    /// `parse_extern_fn` until the `}`.
    pub(super) fn parse_extern(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Extern)?;
        let lib = self.expect_str()?;
        self.open_block()?;
        let mut fns = Vec::new();
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            fns.push(self.parse_extern_fn()?);
            self.expect_stmt_end()?;
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        Ok(StmtKind::Extern { lib, fns })
    }

    /// Comma-separated `name[: Type]` until (but not consuming) the closing `)`.
    /// Parse a parameter list. `allow_defaults` is true for free `fn` declarations, for struct /
    /// enum / native-struct methods (every `parse_fn` / `parse_test_fn` caller passes `true`) and
    /// for `native fn` decls; closures, `extern` fns and protocol signatures pass `false` and reject
    /// `= default`. A defaulted param may not be followed by
    /// a required (non-defaulted) one. A default may be any expression; the desugar pass rejects one
    /// that references another parameter (a non-literal default is compiled as a zero-arg fn in its
    /// DEFINING module, where no parameter is in scope).
    pub(super) fn parse_params(&mut self, allow_defaults: bool) -> PResult<Vec<Param>> {
        Ok(self.parse_params_ext(allow_defaults, false)?.0)
    }

    /// [`parse_params`], plus whether the list ended in a bare `...` (C varargs). That `...` is
    /// legal only as the LAST parameter, and only where `allow_c_variadic` (an `extern` fn).
    fn parse_params_ext(
        &mut self,
        allow_defaults: bool,
        allow_c_variadic: bool,
    ) -> PResult<(Vec<Param>, bool)> {
        let mut params = Vec::new();
        let mut seen_default = false;
        let mut seen_variadic = false;
        let mut c_variadic = false;
        if !self.check(&Token::RParen) {
            loop {
                // A bare `...` (no name follows): C varargs.
                if self.check(&Token::DotDotDot)
                    && matches!(self.peek_at(1), Token::RParen | Token::Comma)
                {
                    if !allow_c_variadic {
                        return Err(self.err(
                            "a bare `...` (C varargs) is only allowed as the last parameter of an \
                             extern fn"
                                .to_string(),
                        ));
                    }
                    if self.peek_at(1) == &Token::Comma {
                        return Err(self.err(
                            "C varargs `...` must be the last parameter of an extern fn"
                                .to_string(),
                        ));
                    }
                    self.advance();
                    c_variadic = true;
                    break;
                }
                let name_span = self.cur_span();
                // A leading `...` marks a variadic parameter (`fn f(...args: T)`). It collects the
                // surplus trailing positional args into a `List[T]`; everything after it is
                // keyword-only. At most one per signature; it must carry an element type and may not
                // carry a default. Variadics are allowed only where defaults are (free fns, methods,
                // native decls) — closures / extern / protocol sigs reject them (fixed-arity).
                let is_variadic = self.eat(&Token::DotDotDot);
                if is_variadic {
                    if !allow_defaults {
                        return Err(
                            self.err("variadic parameters are not supported here".to_string())
                        );
                    }
                    if seen_variadic {
                        return Err(
                            self.err("at most one variadic parameter is allowed".to_string())
                        );
                    }
                    seen_variadic = true;
                }
                let name = self.expect_ident()?;
                // A name is bound once per list (Go: `duplicate argument`; Rust: E0415). A second
                // `self` is never first, so the callers' `self` rule reports it.
                if !is_blank_name(&name)
                    && !crate::ast::is_self_name(&name)
                    && params.iter().any(|p: &Param| p.name == name)
                {
                    return Err(ParseError {
                        message: format!(
                            "identifier '{name}' is bound more than once in this parameter list"
                        ),
                        span: name_span,
                    });
                }
                let ty = if self.eat(&Token::Colon) {
                    // `const` is a binding modifier (locals + module globals), never valid on a
                    // parameter — reject it explicitly rather than letting `parse_type` fail obscurely.
                    if self.peek() == &Token::Const {
                        return Err(self.err(
                            "`const` is a binding modifier, not valid on parameters".to_string(),
                        ));
                    }
                    Some(self.parse_type()?)
                } else {
                    None
                };
                if is_variadic && ty.is_none() {
                    return Err(self.err(format!(
                        "variadic parameter '{name}' must declare an element type (`...{name}: T`)"
                    )));
                }
                let default = if self.eat_type_assign() {
                    if !allow_defaults {
                        return Err(
                            self.err("default arguments are not supported here".to_string())
                        );
                    }
                    if is_variadic {
                        return Err(
                            self.err(format!("variadic parameter '{name}' cannot have a default"))
                        );
                    }
                    // Any expression is allowed as a default; the desugar pass rejects one that
                    // references another parameter (it is cloned into the caller's scope at the call
                    // site, where parameters are not bound).
                    let e = self.parse_value(ValueSite::ParamDefault)?;
                    Some(e)
                } else {
                    None
                };
                if default.is_some() {
                    seen_default = true;
                } else if seen_default && !seen_variadic {
                    return Err(self.err(format!(
                        "required parameter '{name}' cannot follow a default parameter"
                    )));
                }
                params.push(Param {
                    name,
                    name_span,
                    ty,
                    default,
                    is_variadic,
                });
                if !self.eat(&Token::Comma) {
                    break;
                }
                // optional trailing comma: a `)` right after a comma ends the parameter list
                if self.check(&Token::RParen) {
                    break;
                }
            }
        }
        Ok((params, c_variadic))
    }

    pub(super) fn parse_struct(&mut self) -> PResult<StmtKind> {
        let doc = self.doc_above(self.cur_span().line);
        self.expect(&Token::Struct)?;
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        let type_params = self.parse_type_params()?;
        let protocols = self.parse_protocol_list()?;
        self.open_block()?;
        let mut fields = Vec::new();
        let mut methods = Vec::new();
        let mut seen_default = false;
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            let attrs = if self.at_attribute() {
                self.parse_attrs()?
            } else {
                Vec::new()
            };
            if self.check(&Token::Fn) {
                // Methods accept default params (like free fns); the desugar pass fills omitted args
                // / reorders named args at method call sites and rejects param-referencing defaults.
                let mut method = self.parse_fn(true, true, !attrs.is_empty())?;
                method.attrs = attrs;
                methods.push(method);
                self.expect_stmt_end()?;
            } else if self.check(&Token::Test) {
                // `test fn name(self)` — a suite test method.
                let mut method = self.parse_test_fn(true, true, !attrs.is_empty())?;
                method.attrs = attrs;
                methods.push(method);
                self.expect_stmt_end()?;
            } else {
                let fname_span = self.cur_span();
                let fdoc = self.doc_above(fname_span.line);
                let fname = self.expect_ident()?;
                self.expect(&Token::Colon)?;
                let ty = self.parse_type()?;
                let (default, default_source) = if self.eat_type_assign() {
                    // Any expression is allowed; the desugar pass rejects one that references another
                    // field (it is cloned into the caller's scope at the constructor call site).
                    let (e, source) =
                        self.with_source(|p| p.parse_value(ValueSite::FieldDefault))?;
                    (Some(e), source)
                } else {
                    (None, None)
                };
                self.expect_member_end("struct field", &fname)?;
                if default.is_some() {
                    seen_default = true;
                } else if seen_default {
                    return Err(self.err(format!(
                        "required field '{fname}' cannot follow a default field"
                    )));
                }
                fields.push(Field {
                    name: fname,
                    attrs,
                    name_span: fname_span,
                    ty,
                    default,
                    default_source,
                    doc: fdoc,
                });
            }
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        Ok(StmtKind::Struct {
            name,
            name_span,
            type_params,
            protocols,
            fields,
            methods,
            doc,
            attrs: Vec::new(),
        })
    }

    /// `type Name = <type>` — a transparent type alias (one line, terminated by the caller).
    pub(super) fn parse_type_alias(&mut self) -> PResult<StmtKind> {
        let doc = self.doc_above(self.cur_span().line);
        self.expect(&Token::Type)?;
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        self.expect(&Token::Assign)?;
        let ty = self.parse_type()?;
        Ok(StmtKind::TypeAlias {
            name,
            name_span,
            ty,
            doc,
        })
    }

    /// An enum needs at least one variant (`struct S {}` is the empty type). The one check
    /// for `enum` and `native enum`, on the variant list after the body, so every body with no
    /// variant (`{}`, methods only, `test` blocks only, any mix) gets this error at the name.
    fn require_variant(&self, name_span: Span, variants: &[Variant]) -> PResult<()> {
        if variants.is_empty() {
            return Err(ParseError {
                message: EMPTY_ENUM.to_string(),
                span: name_span,
            });
        }
        Ok(())
    }

    pub(super) fn parse_enum(&mut self) -> PResult<StmtKind> {
        let doc = self.doc_above(self.cur_span().line);
        self.expect(&Token::Enum)?;
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        let type_params = self.parse_type_params()?;
        let protocols = self.parse_protocol_list()?;
        self.open_block()?;
        let mut variants = Vec::new();
        let mut methods = Vec::new();
        // The first `test` member's error. It waits for the body's end, so a body with
        // no variant reports `require_variant` instead.
        let mut misplaced = None;
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            let attrs = if self.at_attribute() {
                self.parse_attrs()?
            } else {
                Vec::new()
            };
            if self.check(&Token::Fn) {
                // Methods accept default params (like free fns / struct methods); the desugar pass
                // fills omitted args / reorders named args at method call sites by method name.
                let mut method = self.parse_fn(true, true, !attrs.is_empty())?;
                method.attrs = attrs;
                methods.push(method);
                self.expect_stmt_end()?;
            } else if self.check(&Token::Test) {
                // Enum test *suites* are not supported: the compiler/test-runner build SuiteInfo +
                // discovery only for structs, so an enum `test fn` would silently never run (a
                // false-green). Reject at parse time until enum suites are wired (follow-up).
                misplaced.get_or_insert(
                    self.err(
                        "test methods are not supported on enums (only on structs)".to_string(),
                    ),
                );
                self.parse_test_fn(true, true, false)?;
                self.expect_stmt_end()?;
            } else {
                // Variants must precede methods: a variant after a method is a structuring error.
                if !methods.is_empty() {
                    return Err(
                        self.err("enum variants must be declared before methods".to_string())
                    );
                }
                let vname_span = self.cur_span();
                let vdoc = self.doc_above(vname_span.line);
                let vname = self.expect_ident()?;
                let mut payload = Vec::new();
                if self.eat(&Token::LParen) {
                    if !self.check(&Token::RParen) {
                        loop {
                            payload.push(self.parse_type()?);
                            if !self.eat(&Token::Comma) {
                                break;
                            }
                        }
                    }
                    self.expect(&Token::RParen)?;
                }
                self.expect_member_end("enum variant", &vname)?;
                variants.push(Variant {
                    name: vname,
                    attrs,
                    name_span: vname_span,
                    payload,
                    doc: vdoc,
                });
            }
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        self.require_variant(name_span, &variants)?;
        if let Some(e) = misplaced {
            return Err(e);
        }
        Ok(StmtKind::Enum {
            name,
            name_span,
            type_params,
            protocols,
            variants,
            methods,
            doc,
            attrs: Vec::new(),
        })
    }
}
