//! `std._url` — the native half of `std.url`: the `url` crate, which `request.rs` also follows
//! redirects with. Each function gives the parts of one URL as a tuple.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args, result_of};
use url::Url;

fn optional(v: Option<NativeRet>) -> NativeRet {
    v.map_or(NativeRet::None, |v| NativeRet::Some(Box::new(v)))
}

/// Text, scheme, user, password, host, port, path, query, fragment.
fn parts(u: Url) -> NativeRet {
    let text = |s: &str| NativeRet::Str(s.to_string());
    NativeRet::Tuple(vec![
        text(u.as_str()),
        text(u.scheme()),
        text(u.username()),
        optional(u.password().map(text)),
        optional(u.host_str().map(text)),
        optional(u.port().map(|p| NativeRet::Int(p.into()))),
        text(u.path()),
        optional(u.query().map(text)),
        optional(u.fragment().map(text)),
    ])
}

fn answer(r: Result<Url, url::ParseError>) -> NativeRet {
    result_of(r.map_err(|e| e.to_string()), parts)
}

fn parse(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "parse", 1)?;
    Ok(answer(Url::parse(&h.arg_str(0)?)))
}

fn join(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "join", 2)?;
    let (base, reference) = (h.arg_str(0)?, h.arg_str(1)?);
    Ok(answer(Url::parse(&base).and_then(|b| b.join(&reference))))
}

fn with_query(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "with_query", 2)?;
    let (text, query) = (h.arg_str(0)?, h.arg_str(1)?);
    Ok(answer(Url::parse(&text).map(|mut u| {
        u.set_query((!query.is_empty()).then_some(&query));
        u
    })))
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("parse", parse, Kind::Inline),
    ("join", join, Kind::Inline),
    ("with_query", with_query, Kind::Inline),
];
