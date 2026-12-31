//! The macro wire form: the `Decoded` result types, the driver-shape choice, and the decoder that
//! turns a driver's line-oriented `std.meta` encoding back into AST (`member`, `attr`, `block`,
//! expression). Split out of `macro_expand.rs` to keep that file under its topic cap; `super::*` is
//! the parent module.

use super::template::{Fresh, HoleValue, fill};
use super::*;
use crate::base::provider_name::split_module_name;
use crate::desugar::Templates;

// ----- decoding the wire form ----------------------------------------------------------

/// std.meta's `compile_error` panic prefix: `[compile_error] <line>:<col>:<file> <message>`.
pub(super) const COMPILE_ERROR_MARK: &str = "[compile_error] ";

/// The span and message a `compile_error` panic carries, or `None` for any other panic.
///
/// A Chezzi panic has no structured payload, so the requested span travels in the message text
/// (std/meta.chz's `compile_error` is the only writer of this prefix). `file` is the span's owning
/// module (`0` = synthesized): a listing field's span is the entry's, a protocol member's signature
/// is the marking's, and either diagnostic must name the file that owns it. `fallback` is the
/// invocation span: a synthesized `Span(0, 0)` points nowhere, so that diagnostic goes there.
pub(super) fn compile_error_at(message: &str, fallback: Span) -> Option<(Span, String)> {
    let rest = message.strip_prefix(COMPILE_ERROR_MARK)?;
    let (pos, text) = rest.split_once(' ')?;
    let mut parts = pos.split(':');
    let line: u32 = parts.next()?.parse().ok()?;
    let col: u32 = parts.next()?.parse().ok()?;
    let file: u32 = parts.next()?.parse().ok()?;
    let span = if line == 0 && col == 0 {
        fallback
    } else {
        Span {
            line,
            col,
            file: if file == 0 { fallback.file } else { file },
        }
        .in_copy(0)
    };
    Some((span, text.to_string()))
}

/// A macro's decoded result. An expression is the only legal result at a call site; a statement
/// block (an `@quote { … }` body) is legal only as a `@generated_by` member body (plan D35),
/// a member list is legal only as a derive result that splices whole members (plan D36/T33), and
/// an attribute (or attribute list) is legal only in declaration-attribute position (T2).
pub(crate) enum Decoded {
    Expr(Expr),
    Block(Vec<Stmt>),
    /// One wire `member` line. Aggregated into `Members` by [`decode_lines`] before splicing.
    Member(QuotedMember),
    Members(Vec<QuotedMember>),
    /// One wire `attr` line. Aggregated into `Attrs` by [`decode_lines`] before attachment.
    Attr(QuotedAttr),
    Attrs(Vec<QuotedAttr>),
    /// The declarations of a macro that rewrites a `fn`. One wire `let` line is one of these with one
    /// binding, until [`decode_lines`] aggregates them.
    Decls(Vec<QuotedDecl>),
}

/// One `std.meta.Decl` that a macro returned.
pub(crate) enum QuotedDecl {
    Let { name: String, ty: Type, value: Expr },
    Fn(QuotedMember),
}

impl QuotedDecl {
    pub(super) fn name_mut(&mut self) -> &mut String {
        match self {
            QuotedDecl::Let { name, .. } => name,
            QuotedDecl::Fn(m) => &mut m.name,
        }
    }

    /// Run `f` on all code in the declaration, as [`QuotedMember::each_code`].
    pub(super) fn each_code(&mut self, f: &mut dyn FnMut(&mut Block, &[Param])) {
        match self {
            QuotedDecl::Let { value, .. } => as_block(value, |code| f(code, &[])),
            QuotedDecl::Fn(m) => m.each_code(f),
        }
    }
}

/// One `std.meta.Attr` a declaration-position macro returned (T2): the name the derive reads and
/// each argument's source text, parsed back into an `Expr` when the attribute is attached.
pub(crate) struct QuotedAttr {
    pub(crate) name: String,
    pub(crate) args: Vec<String>,
}

/// One `std.meta.Member` a macro returned (plan D36): its already-parsed signature, its optional
/// statement body, and the wire span that its name and diagnostics use.
pub(crate) struct QuotedMember {
    pub(crate) name: String,
    pub(crate) params: Vec<Param>,
    pub(crate) ret: Option<Type>,
    pub(crate) type_params: Vec<String>,
    /// Rendered `where` entries (`"T: Schema"`). `merge_member_type_params` turns them into bounds.
    pub(crate) where_bounds: Vec<String>,
    pub(crate) body: Option<Vec<Stmt>>,
    pub(crate) span: Span,
    /// The member's doc comment (empty when the macro returned none).
    pub(crate) doc: String,
}

impl QuotedMember {
    /// Run `f` on each default and on the body, each with the parameters in its scope.
    pub(super) fn each_code(&mut self, f: &mut dyn FnMut(&mut Block, &[Param])) {
        for default in self.params.iter_mut().filter_map(|p| p.default.as_mut()) {
            as_block(default, |code| f(code, &[]));
        }
        if let Some(body) = &mut self.body {
            f(body, &self.params);
        }
    }
}

/// The driver form chosen at synthesis from the macro's DECLARED return type (plan D36/T33): the
/// decoder then selects by the wire's own tag, never by the job.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DriverShape {
    /// `-> std.meta.Expr` (today's shape, including a Block result).
    Expr,
    /// `-> std.meta.Member`: one member printed.
    Member,
    /// `-> List[std.meta.Member]`: one (source, wire) pair per member.
    Members,
    /// `-> std.meta.Attr`: one attribute printed (T2).
    Attr,
    /// `-> List[std.meta.Attr]`: one (source, wire) pair per attribute.
    Attrs,
    /// `-> List[std.meta.Decl]`: one (source, wire) pair per declaration.
    Decls,
}

/// The driver form for a macro fn: a syntactic match on the module's own spelling of `Member`, `Attr` or
/// `Decl` (the same spelling discipline `MetaNames` uses). Anything else keeps today's expression
/// driver.
pub(super) fn driver_shape(stmts: &[Stmt], decl: &FnDecl) -> DriverShape {
    let Some(ret) = &decl.ret else {
        return DriverShape::Expr;
    };
    let text = type_source(ret);
    for (member, single, list) in [
        ("Member", DriverShape::Member, DriverShape::Members),
        ("Attr", DriverShape::Attr, DriverShape::Attrs),
        // No macro may return one declaration alone.
        ("Decl", DriverShape::Expr, DriverShape::Decls),
    ] {
        for spelling in crate::desugar::meta_member_names(stmts, member) {
            if text == spelling {
                return single;
            }
            if text == format!("List[{spelling}]") {
                return list;
            }
        }
    }
    DriverShape::Expr
}

/// What the decoder needs to place a result in the program.
pub(super) struct Splice<'a> {
    /// The quoted code of the runner program the results came from.
    pub(super) templates: &'a Templates,
    pub(super) fresh: &'a mut Fresh,
    /// The text of every template used, which spells the names it brings into the program.
    pub(super) text: String,
}

/// The refusal of a `Block` where an expression must stand.
pub(super) const NESTED_BLOCK: &str =
    "a `block` is only legal as a generated member body, not as a nested expression";

/// Decode one macro result (`text`) into an expression, a statement block or one member.
pub(super) fn decode(
    text: &str,
    span: Span,
    macro_name: &str,
    splice: &mut Splice,
) -> Result<Decoded, String> {
    let mut d = Wire {
        bytes: text.as_bytes(),
        pos: 0,
        file: span.source_file(),
        macro_name,
        splice,
    };
    let result = d.result()?;
    d.ws();
    if d.pos != d.bytes.len() {
        return Err(format!(
            "macro `@{macro_name}` returned trailing data at byte {}",
            d.pos
        ));
    }
    Ok(result)
}

/// Parse one type's source text with the ONE parser (plan T33): synthesize a one-parameter fn and
/// read that parameter's annotation, exactly as `compiler/derive.rs` parses a synthesized method.
/// No second type parser exists, and a hand-built member whose text is not one type is refused
/// here rather than reaching the checker with a made-up AST. The type is placed at `span`: its own
/// tokens have positions in the synthesized text only.
pub(super) fn parse_type_text(text: &str, span: Span) -> Result<Type, String> {
    if text.contains('\n') || text.contains('\r') {
        return Err(format!("a member's type `{text}` must be one line"));
    }
    let src = format!("fn type_probe(x: {text}) {{}}\n");
    let (module, _) =
        crate::parser::parse_module_source(&src, span.file, &|_| false).map_err(|e| match e {
            crate::parser::SourceError::Lex(e) => {
                format!("a member's type `{text}` does not lex: {}", e.message)
            }
            crate::parser::SourceError::Parse(e) => {
                format!("a member's type `{text}` does not parse: {}", e.message)
            }
        })?;
    let mut stmts = module.stmts;
    if stmts.len() != 1 {
        return Err(format!("a member's type `{text}` is not one type"));
    }
    let Some(Stmt {
        kind: StmtKind::Fn(decl),
        ..
    }) = stmts.pop()
    else {
        return Err(format!("a member's type `{text}` is not one type"));
    };
    if decl.params.len() != 1 {
        return Err(format!("a member's type `{text}` is not one type"));
    }
    let Some(param) = decl.params.into_iter().next() else {
        return Err(format!("a member's type `{text}` is not one type"));
    };
    param
        .ty
        .map(|ty| type_at(ty, span))
        .ok_or_else(|| format!("a member's type `{text}` is not one type"))
}

/// [`parse_type_text`] for a type that a macro returned: the text of one that an `@quote` wrote has the
/// quote's module (`_homed` in `std/meta.chz`). `own` are the type parameters in scope.
pub(super) fn returned_type(text: &str, span: Span, own: &[String]) -> Result<Type, String> {
    let (home, text) = split_module_name(text).unwrap_or((0, text));
    let mut ty = parse_type_text(text, span)?;
    if home != 0 {
        names::homed_type(&mut ty, home, own);
    }
    Ok(ty)
}

/// `ty` with every name in it at `span`.
fn type_at(ty: Type, span: Span) -> Type {
    let all = |ts: Vec<Type>| ts.into_iter().map(|t| type_at(t, span)).collect();
    match ty {
        Type::Named { name, .. } => Type::Named { name, span },
        Type::Qualified { module, name, args } => Type::Qualified {
            module,
            name,
            args: all(args),
        },
        Type::Generic(head, args, _) => Type::Generic(head, all(args), span),
        Type::Func {
            params,
            ret,
            labels,
            variadic,
        } => Type::Func {
            params: all(params),
            ret: Box::new(type_at(*ret, span)),
            labels,
            variadic,
        },
        Type::Tuple(ts) => Type::Tuple(all(ts)),
        Type::Nil(_) => Type::Nil(span),
    }
}

/// Parse one expression's source text with the ONE parser (T2): an attribute macro returns each
/// argument as source text, and the attached `Attr` carries real `Expr`s like a written attribute.
/// The probe is a macro call, so the argument comes with its [`SourceText`], as a written one does.
pub(super) fn parse_expr_text(text: &str, span: Span) -> Result<(Expr, SourceText), String> {
    if text.contains('\n') || text.contains('\r') {
        return Err(format!("an attribute argument `{text}` must be one line"));
    }
    let src = format!("@attr_probe({text})\n");
    let (module, _) =
        crate::parser::parse_module_source(&src, span.file, &|_| false).map_err(|e| match e {
            crate::parser::SourceError::Lex(e) => {
                format!("an attribute argument `{text}` does not lex: {}", e.message)
            }
            crate::parser::SourceError::Parse(e) => {
                format!(
                    "an attribute argument `{text}` does not parse: {}",
                    e.message
                )
            }
        })?;
    if let [stmt] = module.stmts.as_slice()
        && let StmtKind::Expr(call) = &stmt.kind
        && let ExprKind::MacroCall {
            args, arg_sources, ..
        } = &call.kind
        && let ([arg], [source]) = (args.as_slice(), arg_sources.as_slice())
    {
        return Ok((arg.clone(), source.clone()));
    }
    Err(format!(
        "an attribute argument `{text}` is not one expression"
    ))
}

/// The text of a driver's source line: it prints the line ends in it as escapes, so that one value
/// is one line.
fn unescape(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            other => out.extend(other),
        }
    }
    out
}

/// Decode a driver's non-empty output lines. The driver prints each value as
/// `<source, if any> <wire>`, so walking back from the end pairs a wire with the line before it.
/// All members (or attributes) of a result become one `Decoded::Members` (or `Attrs`); one
/// expression or block stays itself.
pub(super) fn decode_lines(
    lines: &[&str],
    with_source: bool,
    shape: DriverShape,
    span: Span,
    macro_name: &str,
    splice: &mut Splice,
) -> Result<(Decoded, Vec<String>), String> {
    let mut pieces: Vec<(Decoded, String)> = Vec::new();
    let mut i = lines.len();
    while i > 0 {
        let wire = lines[i - 1];
        i -= 1;
        let decoded = decode(wire, span, macro_name, splice)?;
        let source = if with_source && i > 0 {
            i -= 1;
            unescape(lines[i])
        } else {
            String::new()
        };
        pieces.push((decoded, source));
    }
    pieces.reverse();
    if pieces.is_empty() {
        // A returned list may be empty (a member list's checker then reports the missing member);
        // an expression result with no output is the driver failing to return anything.
        match shape {
            DriverShape::Members => return Ok((Decoded::Members(Vec::new()), Vec::new())),
            DriverShape::Attrs => return Ok((Decoded::Attrs(Vec::new()), Vec::new())),
            DriverShape::Decls => return Ok((Decoded::Decls(Vec::new()), Vec::new())),
            DriverShape::Expr | DriverShape::Member | DriverShape::Attr => {
                return Err(format!("macro `@{macro_name}` returned no value"));
            }
        }
    }
    let mut members = Vec::new();
    let mut attrs = Vec::new();
    let mut decls = Vec::new();
    let mut sources = Vec::new();
    let mut single: Option<(Decoded, String)> = None;
    for (decoded, source) in pieces {
        match decoded {
            Decoded::Member(m) if shape == DriverShape::Decls => {
                decls.push(QuotedDecl::Fn(m));
                sources.push(source);
            }
            Decoded::Decls(d) if shape == DriverShape::Decls => {
                decls.extend(d);
                sources.push(source);
            }
            Decoded::Decls(_) => {
                return Err(format!(
                    "macro `@{macro_name}` returns a declaration, which only a macro above a `fn` may \
                     do, in a `List[std.meta.Decl]`"
                ));
            }
            Decoded::Member(m) => {
                members.push(m);
                sources.push(source);
            }
            Decoded::Attr(a) => {
                attrs.push(a);
                sources.push(source);
            }
            Decoded::Expr(_) | Decoded::Block(_) => {
                if single.is_some() || !members.is_empty() || !attrs.is_empty() {
                    return Err(
                        "a macro result cannot mix returned members or attributes with an \
                         expression"
                            .to_string(),
                    );
                }
                single = Some((decoded, source));
            }
            Decoded::Members(_) | Decoded::Attrs(_) => {
                unreachable!("decode() returns one member or attribute, never an aggregate")
            }
        }
    }
    if !decls.is_empty() {
        return Ok((Decoded::Decls(decls), sources));
    }
    if !members.is_empty() && !attrs.is_empty() {
        return Err("a macro result cannot mix returned members with attributes".to_string());
    }
    if !members.is_empty() {
        return Ok((Decoded::Members(members), sources));
    }
    if !attrs.is_empty() {
        return Ok((Decoded::Attrs(attrs), sources));
    }
    let (decoded, source) = single.expect("a non-empty result is members, attributes or one value");
    Ok((decoded, vec![source]))
}

/// Is `code` one expression, and no statement?
fn is_expr(code: &Quote) -> bool {
    matches!(code.body.as_slice(), [stmt] if matches!(stmt.kind, StmtKind::Expr(_)))
}

struct Wire<'a, 'b, 'c> {
    bytes: &'a [u8],
    pos: usize,
    file: u32,
    macro_name: &'a str,
    splice: &'b mut Splice<'c>,
}

impl<'a> Wire<'a, '_, '_> {
    fn ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn byte(&mut self) -> Result<u8, String> {
        let b = self
            .bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "unexpected end of macro result".to_string())?;
        self.pos += 1;
        Ok(b)
    }

    fn expect(&mut self, want: u8) -> Result<(), String> {
        let got = self.byte()?;
        if got != want {
            return Err(format!(
                "malformed macro result: expected `{}` at byte {}, found `{}`",
                want as char,
                self.pos - 1,
                got as char
            ));
        }
        Ok(())
    }

    fn word(&mut self) -> Result<&'a str, String> {
        self.ws();
        let start = self.pos;
        while self.pos < self.bytes.len()
            && !self.bytes[self.pos].is_ascii_whitespace()
            && self.bytes[self.pos] != b')'
        {
            self.pos += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "malformed macro result: non-UTF-8 token".to_string())
    }

    /// `line:col:file`, or `line:col`. File 0 (a synthesized node) is the call site's file.
    fn span(&mut self) -> Result<Span, String> {
        let token = self.word()?;
        let bad = || format!("malformed span `{token}`");
        let mut parts = token
            .split(':')
            .map(|p| p.parse::<u32>().map_err(|_| bad()));
        let line = parts.next().ok_or_else(bad)??;
        let col = parts.next().ok_or_else(bad)??;
        let file = parts.next().unwrap_or(Ok(0))?;
        if parts.next().is_some() {
            return Err(bad());
        }
        Ok(Span {
            line,
            col,
            file: if file == 0 { self.file } else { file },
        })
    }

    /// `|escaped|` — a name, operator or string.
    fn wire(&mut self) -> Result<String, String> {
        self.ws();
        self.expect(b'|')?;
        let mut out = String::new();
        loop {
            let b = self.byte()?;
            match b {
                b'|' => return Ok(out),
                b'\\' => {
                    let esc = self.byte()?;
                    out.push(match esc {
                        b'\\' => '\\',
                        b'|' => '|',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        other => {
                            return Err(format!(
                                "unknown escape `\\{}` in macro result",
                                other as char
                            ));
                        }
                    });
                }
                _ => {
                    let start = self.pos - 1;
                    let mut end = self.pos;
                    while end < self.bytes.len()
                        && self.bytes[end] != b'|'
                        && self.bytes[end] != b'\\'
                    {
                        end += 1;
                    }
                    out.push_str(
                        std::str::from_utf8(&self.bytes[start..end])
                            .map_err(|_| "malformed macro result: non-UTF-8 string".to_string())?,
                    );
                    self.pos = end;
                }
            }
        }
    }

    /// A macro result, selected by its wire tag: `block` is a statement list, `member` is one
    /// returned member (plan D36), `attr` is one returned attribute (T2), `let` is one returned
    /// binding, anything else is one expression.
    fn result(&mut self) -> Result<Decoded, String> {
        self.ws();
        let save = self.pos;
        self.expect(b'(')?;
        let tag = self.word()?.to_string();
        self.pos = save;
        match tag.as_str() {
            "member" => self.member().map(Decoded::Member),
            "attr" => self.attr().map(Decoded::Attr),
            "let" => self.binding().map(|d| Decoded::Decls(vec![d])),
            _ => self.value().map(|v| match v {
                HoleValue::Expr(e) => Decoded::Expr(e),
                HoleValue::Block(stmts) => Decoded::Block(stmts),
            }),
        }
    }

    /// One `std.meta.Expr` that may be a statement list: the statements of a `block`, a statement
    /// that is a `code`, or an expression.
    fn value(&mut self) -> Result<HoleValue, String> {
        self.ws();
        let save = self.pos;
        self.expect(b'(')?;
        let tag = self.word()?;
        self.pos = save;
        match tag {
            "block" => self.block().map(HoleValue::Block),
            "code" => {
                let code = self.code()?;
                let span = code.span;
                let is_expr = is_expr(&code);
                let e = Expr::new(ExprKind::Quote(Box::new(code)), span);
                Ok(match is_expr {
                    true => HoleValue::Expr(e),
                    false => HoleValue::Block(vec![Stmt {
                        kind: StmtKind::Expr(e),
                        span,
                    }]),
                })
            }
            _ => self.expr().map(HoleValue::Expr),
        }
    }

    /// `(code <span> <id> <n> <value>…)` — quoted code that stayed in the compiler, and what stands
    /// in each of its holes.
    fn code(&mut self) -> Result<Quote, String> {
        self.ws();
        self.expect(b'(')?;
        self.word()?;
        let span = self.span()?;
        let id = self.number()?;
        let n = self.count("hole count")?;
        let mut values = Vec::with_capacity(n);
        for _ in 0..n {
            values.push(self.value()?);
        }
        self.ws();
        self.expect(b')')?;
        // A binder that a hole brings is renamed here, while the holes stand apart from the code
        // around them: only they can hold a `$` name.
        freshen::freshen_values(&mut values, &mut self.splice.fresh.names);
        let id = u32::try_from(id).unwrap_or_default();
        let mut code = if let Some(code) = self.splice.fresh.declared(id) {
            code.map_err(|why| format!("macro `@{}`: {why}", self.macro_name))?
        } else if let Some(template) = self.splice.templates.get(&id) {
            if let Some(source) = &template.0.source {
                self.splice.text.push_str(&source.text);
            }
            self.splice.text.push('\n');
            fill(template, values, self.splice.fresh)?
        } else {
            return Err(format!(
                "macro `@{}` returned a `std.meta.Code` that no quoted code has",
                self.macro_name
            ));
        };
        // `with_span` moves an expression.
        if let StmtKind::Expr(e) = &mut code.body[0].kind
            && span.in_copy(0) != e.span.in_copy(0)
        {
            e.span = self.splice.fresh.place(span);
        }
        Ok(code)
    }

    /// `(attr |name| <n> |arg|…)` — one returned attribute (T2). Each argument is source text that
    /// the attach pass parses back into an `Expr`.
    fn attr(&mut self) -> Result<QuotedAttr, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "attr" {
            return Err(format!(
                "malformed attribute: expected `attr`, found `{word}`"
            ));
        }
        let name = self.wire()?;
        let n = self.count("attribute argument count")?;
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.wire()?);
        }
        self.ws();
        self.expect(b')')?;
        Ok(QuotedAttr { name, args })
    }

    /// `(let <name> |type| <type span> <value>)` — one binding next to a rewritten `fn`.
    fn binding(&mut self) -> Result<QuotedDecl, String> {
        self.ws();
        self.expect(b'(')?;
        self.word()?;
        let ExprKind::Ident(name) = self.expr()?.kind else {
            return Err(format!(
                "macro `@{}` returns a `Decl.Let` whose first value is not a name",
                self.macro_name
            ));
        };
        let ty_text = self.wire()?;
        let ty_span = self.span()?;
        let ty = returned_type(&ty_text, ty_span, &[])
            .map_err(|why| format!("macro `@{}`: {why}", self.macro_name))?;
        let value = self.expr()?;
        self.ws();
        self.expect(b')')?;
        // The module that gets the binding declares it, also when a quote wrote the name.
        let name = split_module_name(&name).map_or(name.as_str(), |(_, name)| name);
        Ok(QuotedDecl::Let {
            name: name.to_string(),
            ty,
            value,
        })
    }

    /// `(member <span> |name| |doc| <nparams> <param>… |ret| <ret span> <ntp> |tp|… <nwb> |wb|…
    /// <0|1 block>)` — one returned member, rebuilt as an ordinary function this splice can use.
    fn member(&mut self) -> Result<QuotedMember, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "member" {
            return Err(format!(
                "malformed member: expected `member`, found `{word}`"
            ));
        }
        let span = self.span()?;
        let span = self.splice.fresh.place(span);
        let name = self.wire()?;
        let doc = self.wire()?;
        let n = self.count("parameter count")?;
        let mut params = Vec::with_capacity(n);
        for _ in 0..n {
            params.push(self.param()?);
        }
        let ret_text = self.wire()?;
        let ret_span = self.span()?;
        let ntp = self.count("type parameter count")?;
        let mut type_params = Vec::with_capacity(ntp);
        for _ in 0..ntp {
            type_params.push(self.wire()?);
        }
        let nwb = self.count("where-bound count")?;
        let mut where_bounds = Vec::with_capacity(nwb);
        for _ in 0..nwb {
            where_bounds.push(self.wire()?);
        }
        let has_body = self.word()? == "1";
        let body = if has_body { Some(self.block()?) } else { None };
        self.ws();
        self.expect(b')')?;
        let ret = match split_module_name(&ret_text).map_or(ret_text.as_str(), |(_, t)| t) {
            crate::lexer::UNIT => None,
            _ => Some(returned_type(&ret_text, ret_span, &[])?),
        };
        Ok(QuotedMember {
            name,
            params,
            ret,
            type_params,
            where_bounds,
            body,
            span,
            doc,
        })
    }

    /// `(param |name| <name span> |type| <type span> [variadic] [default <expr>])` — one parameter of
    /// a returned member. `self` is stored un-annotated (Chezzi's receiver rule), whatever text its view carried.
    fn param(&mut self) -> Result<Param, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "param" {
            return Err(format!(
                "malformed parameter: expected `param`, found `{word}`"
            ));
        }
        let name = self.wire()?;
        let name_span = self.span()?;
        let ty_text = self.wire()?;
        let ty_span = self.span()?;
        let mut word = self.word()?;
        let is_variadic = word == "variadic";
        if is_variadic {
            word = self.word()?;
        }
        let default = match word {
            "default" => Some(self.expr()?),
            _ => None,
        };
        self.ws();
        self.expect(b')')?;
        let ty = if crate::ast::is_self_name(&name) {
            None
        } else {
            Some(returned_type(&ty_text, ty_span, &[])?)
        };
        Ok(Param {
            name,
            name_span,
            ty,
            default,
            is_variadic,
        })
    }

    fn expr(&mut self) -> Result<Expr, String> {
        self.ws();
        let save = self.pos;
        self.expect(b'(')?;
        let tag = self.word()?.to_string();
        if tag == "code" {
            self.pos = save;
            let code = self.code()?;
            if !is_expr(&code) {
                return Err(format!(
                    "macro `@{}` puts a statement where an expression must stand",
                    self.macro_name
                ));
            }
            let span = code.span;
            return Ok(Expr::new(ExprKind::Quote(Box::new(code)), span));
        }
        let span = self.span()?;
        let span = self.splice.fresh.place(span);
        let kind = match tag.as_str() {
            "int" => ExprKind::Int(self.number()?),
            "float" => ExprKind::Float(
                self.word()?
                    .parse()
                    .map_err(|_| "malformed float in macro result".to_string())?,
            ),
            "str" => ExprKind::Str(self.wire()?),
            "bool" => ExprKind::Bool(self.word()? == "1"),
            "none" => ExprKind::NoneLit,
            "ident" => ExprKind::Ident(self.wire()?),
            "list" => ExprKind::List(self.exprs()?, None),
            "tuple" => match self.exprs()? {
                // a tuple of no element is the unit value
                xs if xs.is_empty() => ExprKind::Void,
                xs => ExprKind::Tuple(xs),
            },
            "map" => {
                let flat = self.exprs()?;
                if flat.len() % 2 != 0 {
                    return Err("malformed map in macro result: odd entry count".to_string());
                }
                let mut pairs = Vec::with_capacity(flat.len() / 2);
                let mut it = flat.into_iter();
                while let (Some(k), Some(v)) = (it.next(), it.next()) {
                    pairs.push((k, v));
                }
                ExprKind::Map(pairs)
            }
            "call" => {
                let callee = self.expr()?;
                let args = self.exprs()?;
                ExprKind::Call {
                    callee: Box::new(callee),
                    args,
                    named: Vec::new(),
                    type_args: Vec::new(),
                    bracket: None,
                }
            }
            "field" => {
                let obj = self.expr()?;
                let name = self.wire()?;
                ExprKind::Field {
                    obj: Box::new(obj),
                    name,
                    name_span: span,
                }
            }
            "index" => ExprKind::Index {
                obj: Box::new(self.expr()?),
                index: Some(Box::new(self.expr()?)),
                types: Vec::new(),
            },
            "binary" => {
                let op = self.wire()?;
                let lhs = self.expr()?;
                let rhs = self.expr()?;
                ExprKind::Binary {
                    op: binary_op(&op)
                        .ok_or_else(|| format!("unknown binary operator `{op}` in macro result"))?,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                }
            }
            "unary" => {
                let op = self.wire()?;
                let expr = self.expr()?;
                ExprKind::Unary {
                    op: unary_op(&op)
                        .ok_or_else(|| format!("unknown unary operator `{op}` in macro result"))?,
                    expr: Box::new(expr),
                }
            }
            "try" => ExprKind::Try(Box::new(self.expr()?)),
            "match" => {
                let scrutinee = self.expr()?;
                let arms = self.arms()?;
                ExprKind::Match {
                    scrutinee: Box::new(scrutinee),
                    arms,
                }
            }
            "other" => {
                let text = self.wire()?;
                return Err(format!(
                    "macro `@{}` returned an opaque node `{text}`, which this build cannot splice",
                    self.macro_name
                ));
            }
            "block" => {
                return Err(NESTED_BLOCK.to_string());
            }
            other => return Err(format!("unknown node tag `{other}` in macro result")),
        };
        self.ws();
        self.expect(b')')?;
        Ok(Expr::new(kind, span))
    }

    fn number(&mut self) -> Result<i64, String> {
        self.word()?
            .parse()
            .map_err(|_| "malformed integer in macro result".to_string())
    }

    fn exprs(&mut self) -> Result<Vec<Expr>, String> {
        let n = self.count("element count")?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.expr()?);
        }
        Ok(out)
    }

    /// A count (`usize`) with the sanity guard every list in the wire shares: a count larger than the
    /// remaining bytes cannot describe a real element list.
    fn count(&mut self, what: &str) -> Result<usize, String> {
        let n: usize = self
            .word()?
            .parse()
            .map_err(|_| format!("malformed {what} in macro result"))?;
        if n > self.bytes.len() {
            return Err(format!("malformed {what} in macro result"));
        }
        Ok(n)
    }

    /// `(block <span> <count> <stmt>…)` — a generated member's statement body.
    fn block(&mut self) -> Result<Vec<Stmt>, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "block" {
            return Err(format!("malformed block: expected `block`, found `{word}`"));
        }
        let span = self.span()?;
        let n = self.count("statement count")?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            self.stmt(span, &mut out)?;
        }
        self.ws();
        self.expect(b')')?;
        freshen::number_copy(&mut out, &mut self.splice.fresh.names);
        Ok(out)
    }

    /// `(stmt-let |name| <expr>)`, `(stmt-ret 0)` / `(stmt-ret 1 <expr>)`, `(stmt-plain <value>)`.
    fn stmt(&mut self, span: Span, out: &mut Vec<Stmt>) -> Result<(), String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        let kind = match word.as_str() {
            "stmt-let" => {
                let name = self.wire()?;
                let value = self.expr()?;
                StmtKind::Let {
                    target: Pattern::Ident(name, span, NodeId::fresh()),
                    ty: None,
                    value,
                    is_const: false,
                    doc: None,
                }
            }
            "stmt-ret" => {
                let has = self.word()? == "1";
                let value = if has { Some(self.expr()?) } else { None };
                StmtKind::Return(value)
            }
            "stmt-plain" => match self.value()? {
                HoleValue::Expr(e) => StmtKind::Expr(e),
                HoleValue::Block(stmts) => {
                    out.extend(stmts);
                    self.ws();
                    return self.expect(b')');
                }
            },
            other => return Err(format!("unknown statement `{other}` in macro result")),
        };
        self.ws();
        self.expect(b')')?;
        out.push(Stmt { kind, span });
        Ok(())
    }

    /// `(arm <pat> <expr>)` repeated `count` times.
    fn arms(&mut self) -> Result<Vec<crate::ast::MatchExprArm>, String> {
        let n = self.count("arm count")?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            self.ws();
            self.expect(b'(')?;
            let word = self.word()?;
            if word != "arm" {
                return Err(format!(
                    "malformed match arm: expected `arm`, found `{word}`"
                ));
            }
            let pattern = self.pattern()?;
            let body = self.expr()?;
            self.ws();
            self.expect(b')')?;
            out.push(crate::ast::MatchExprArm {
                span: body.span,
                pattern,
                guard: None,
                body,
            });
        }
        Ok(out)
    }

    /// `(variant |Name| count |b|…)`, `(strpat |s|)` or `(wild)`.
    fn pattern(&mut self) -> Result<Pattern, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        let span = Span {
            line: 0,
            col: 0,
            file: self.file,
        };
        let pattern = match word.as_str() {
            "variant" => {
                let enum_name = self.wire()?;
                let name = self.wire()?;
                let n = self.count("binding count")?;
                let mut bindings = Vec::with_capacity(n);
                for _ in 0..n {
                    let binding = self.wire()?;
                    bindings.push(Pattern::Ident(binding, span, NodeId::fresh()));
                }
                Pattern::Variant {
                    name,
                    id: NodeId::fresh(),
                    bindings,
                    enum_name: (!enum_name.is_empty()).then_some(enum_name),
                    module_name: None,
                }
            }
            "strpat" => Pattern::Literal(crate::ast::LitPattern::Str(self.wire()?)),
            "wild" => Pattern::Wildcard,
            other => return Err(format!("unknown match pattern `{other}` in macro result")),
        };
        self.ws();
        self.expect(b')')?;
        Ok(pattern)
    }
}
