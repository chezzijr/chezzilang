//! Source-shaped signature text for generated docs: functions, params, fields, variants and the
//! default-expression subset that appears in stdlib signatures.

use crate::ast::{
    Bound, Expr, ExprKind, FnDecl, MethodSig, NativeDecl, NativeKind, Param, Type, TypeParam,
    bound_text, type_param_text, type_source,
};

/// A free or method function: `fn name[T](params) -> Ret where ...`.
pub fn fn_sig(decl: &FnDecl) -> String {
    let mut out = String::from("fn ");
    out.push_str(&decl.name);
    out.push_str(&type_params(&decl.type_params));
    out.push('(');
    out.push_str(&params(&decl.params));
    out.push(')');
    push_ret(&mut out, decl.ret.as_ref());
    out.push_str(&where_bounds(&decl.where_bounds));
    out
}

/// A protocol member signature: no body marker, just the shape.
pub fn method_sig(sig: &MethodSig) -> String {
    let mut out = String::from("fn ");
    out.push_str(&sig.name);
    out.push('(');
    out.push_str(&params(&sig.params));
    out.push(')');
    push_ret(&mut out, sig.ret.as_ref());
    out
}

/// A `native fn` / `native ctor` signature.
pub fn native_sig(decl: &NativeDecl) -> String {
    let keyword = match decl.kind {
        NativeKind::Fn => "native fn ",
        NativeKind::Ctor => "native ctor ",
    };
    let mut out = String::from(keyword);
    out.push_str(&decl.name);
    out.push_str(&type_params(&decl.type_params));
    out.push('(');
    out.push_str(&params(&decl.params));
    out.push(')');
    push_ret(&mut out, decl.ret.as_ref());
    out.push_str(&where_bounds(&decl.where_bounds));
    out
}

/// A field: `name: Type` (with a default when present).
pub fn field_sig(name: &str, ty: &Type, default: Option<&Expr>) -> String {
    let mut out = format!("{name}: {}", type_source(ty));
    if let Some(default) = default {
        out.push_str(" = ");
        out.push_str(&expr_source(default));
    }
    out
}

/// An enum variant: `Name` or `Name(T1, T2)`.
pub fn variant_sig(name: &str, payload: &[Type]) -> String {
    if payload.is_empty() {
        name.to_string()
    } else {
        let parts: Vec<String> = payload.iter().map(type_source).collect();
        format!("{name}({})", parts.join(", "))
    }
}

/// `[T: Bound, U]`, or empty without type params.
pub fn type_params(params: &[TypeParam]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = params.iter().map(type_param_text).collect();
    format!("[{}]", parts.join(", "))
}

/// `(a: T, b: int = 1, ...rest: Any)`.
pub fn params(params: &[Param]) -> String {
    params
        .iter()
        .map(|p| {
            let mut out = String::new();
            if p.is_variadic {
                out.push_str("...");
            }
            out.push_str(&p.name);
            if let Some(ty) = &p.ty {
                out.push_str(": ");
                out.push_str(&type_source(ty));
            }
            if let Some(default) = &p.default {
                out.push_str(" = ");
                out.push_str(&expr_source(default));
            }
            out
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `(A, B[T])`, or empty without listed protocols.
pub fn protocol_list(protocols: &[crate::ast::ListedProtocol]) -> String {
    if protocols.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = protocols.iter().map(|p| bound_text(&p.bound)).collect();
    format!("({})", parts.join(", "))
}

/// `(A, B)` from bare bounds, or empty.
pub fn bounds_list(bounds: &[Bound]) -> String {
    if bounds.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = bounds.iter().map(bound_text).collect();
    format!("({})", parts.join(", "))
}

fn push_ret(out: &mut String, ret: Option<&Type>) {
    if let Some(ret) = ret {
        out.push_str(" -> ");
        out.push_str(&type_source(ret));
    }
}

fn where_bounds(bounds: &[TypeParam]) -> String {
    if bounds.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = bounds.iter().map(type_param_text).collect();
    format!(" where {}", parts.join(", "))
}

/// A source-shaped rendering of the small expression subset used by default values (literals,
/// names, unary/binary arithmetic and simple containers). Anything else renders as `…` so the
/// page stays readable without embedding a second full expression pretty-printer.
pub fn expr_source(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Int(n) => n.to_string(),
        ExprKind::Float(f) => format_float(*f),
        ExprKind::Str(s) => quote_string(s),
        ExprKind::Bytes(bytes) => quote_bytes(bytes),
        ExprKind::RawStr(s) => format!("r\"{s}\""),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::NoneLit => "None".to_string(),
        ExprKind::Void => crate::lexer::UNIT.to_string(),
        ExprKind::Ident(name) => name.clone(),
        ExprKind::Unary { op, expr } => {
            let inner = expr_source(expr);
            match op {
                crate::ast::UnaryOp::Neg => format!("-{inner}"),
                crate::ast::UnaryOp::Not => format!("not {inner}"),
                crate::ast::UnaryOp::ErrVal => format!("!{inner}"),
                crate::ast::UnaryOp::Wrap => format!("?{inner}"),
            }
        }
        ExprKind::Binary { op, lhs, rhs } => {
            format!(
                "{} {} {}",
                expr_source(lhs),
                binary_op(*op),
                expr_source(rhs)
            )
        }
        ExprKind::List(items, _) => format!("[{}]", join_exprs(items)),
        ExprKind::Tuple(items) => {
            if items.len() == 1 {
                format!("({},)", expr_source(&items[0]))
            } else {
                format!("({})", join_exprs(items))
            }
        }
        ExprKind::Set(items) => format!("{{{}}}", join_exprs(items)),
        ExprKind::Map(pairs) if pairs.is_empty() => "{}".to_string(),
        ExprKind::Map(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(k, v)| format!("{}: {}", expr_source(k), expr_source(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        ExprKind::Field { obj, name, .. } => format!("{}.{name}", expr_source(obj)),
        ExprKind::Call {
            callee,
            args,
            named,
            ..
        } if named.is_empty() => format!("{}({})", expr_source(callee), join_exprs(args)),
        ExprKind::Interp(_)
        | ExprKind::Quote(_)
        | ExprKind::Hole { .. }
        | ExprKind::MacroCall { .. }
        | ExprKind::Comprehension { .. }
        | ExprKind::Compare { .. }
        | ExprKind::Range { .. }
        | ExprKind::Call { .. }
        | ExprKind::Index { .. }
        | ExprKind::Try(_)
        | ExprKind::OptChain { .. }
        | ExprKind::NullCoalesce { .. }
        | ExprKind::Closure { .. }
        | ExprKind::Match { .. }
        | ExprKind::IfElse { .. }
        | ExprKind::Recover(_, _)
        | ExprKind::ElseGuard { .. } => "…".to_string(),
    }
}

fn join_exprs(items: &[Expr]) -> String {
    items.iter().map(expr_source).collect::<Vec<_>>().join(", ")
}

fn format_float(f: f64) -> String {
    if f.is_finite() && f.fract() == 0.0 {
        format!("{f:.1}")
    } else {
        format!("{f}")
    }
}

fn quote_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn quote_bytes(bytes: &[u8]) -> String {
    let mut out = String::from("b\"");
    for &b in bytes {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(b as char),
            other => out.push_str(&format!("\\x{other:02x}")),
        }
    }
    out.push('"');
    out
}

fn binary_op(op: crate::ast::BinaryOp) -> &'static str {
    match op {
        crate::ast::BinaryOp::Add => "+",
        crate::ast::BinaryOp::Sub => "-",
        crate::ast::BinaryOp::Mul => "*",
        crate::ast::BinaryOp::Div => "/",
        crate::ast::BinaryOp::Mod => "%",
        crate::ast::BinaryOp::Lt => "<",
        crate::ast::BinaryOp::LtEq => "<=",
        crate::ast::BinaryOp::Gt => ">",
        crate::ast::BinaryOp::GtEq => ">=",
        crate::ast::BinaryOp::Eq => "==",
        crate::ast::BinaryOp::NotEq => "!=",
        crate::ast::BinaryOp::And => "and",
        crate::ast::BinaryOp::Or => "or",
        crate::ast::BinaryOp::BitAnd => "&",
        crate::ast::BinaryOp::BitOr => "|",
        crate::ast::BinaryOp::BitXor => "^",
        crate::ast::BinaryOp::Shl => "<<",
        crate::ast::BinaryOp::Shr => ">>",
        crate::ast::BinaryOp::In => "in",
    }
}
