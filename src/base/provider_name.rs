//! base: the names of synthesized default providers, and how a message shows them.

/// Name prefix of a synthesized **default-argument provider** — the hidden zero-arg function that
/// evaluates one parameter/field default in the module that DECLARES it (W7-51). `$` is unspellable
/// in Chezzi source, so a provider name can never collide with a user global or an import bind.
pub const PROVIDER_PREFIX: &str = "$def$";

/// Name prefix of the provider-table entry for a shared **protocol default** (`$proto$Shape.describe`):
/// UFCS `Shape.describe(sq)` and a protocol-typed receiver's default call reach the one proto the
/// compiler compiled in Pass 2.5, after the calling module. Also unspellable in source.
pub const PROTOCOL_DEFAULT_PREFIX: &str = "$proto$";

/// The provider-table name of protocol `protocol`'s bodied default `method`.
pub fn protocol_default_provider(protocol: &str, method: &str) -> String {
    format!("{PROTOCOL_DEFAULT_PREFIX}{protocol}.{method}")
}

/// Which kind of slot a provider was synthesized for. The name embeds it because `owner.param` alone
/// is NOT injective: a struct field (`struct S: m: int = g()`, owner `S`, param `m`) and a same-named
/// free function's parameter (`fn S(m: int = g())`, owner `S`, param `m`) produced the SAME name, and
/// both declarations are legal today — measured on `b1307258` the pair type-checked clean, and with
/// one name for both providers the checker reported `function '$def$2$S.m$' is already defined`
/// (leaking an internal symbol into `--errors=json`, i.e. the editor squiggle). A method's owner
/// carries a `.` (`S.m`) and a struct/fn name never can, so within one kind the name is injective.
#[derive(Clone, Copy, PartialEq)]
pub enum Slot {
    /// A parameter of a free fn or a method.
    Param,
    /// A struct field.
    Field,
}

impl Slot {
    /// One character, so the name stays short and stays unspellable.
    pub fn tag(self) -> char {
        match self {
            Slot::Param => 'p',
            Slot::Field => 'f',
        }
    }
}

/// The provider function's name for one parameter/field default. `file` is the DECLARING module's
/// `resolver::LoadedModule::file` id (already unique per module, and the same coordinate
/// the checker→compiler side-table keys use), `slot` says parameter vs struct field (see [`Slot`]),
/// `owner` names the declaring callable (`f`, `S` for a struct field, `S.m` for a method). ONE
/// function, called by the synthesizer, every registry collector and the checker's decl-site `?`
/// gate (each passing the result straight into [`dflt_for`]), so they can never drift into naming a
/// provider that does not exist.
pub fn provider_name(file: u32, slot: Slot, owner: &str, param: &str) -> String {
    format!("{PROVIDER_PREFIX}{file}${}${owner}.{param}$", slot.tag())
}

/// The provider owner of method `method` of type `host` (bare name): `S.m`. `nth` counts the
/// earlier methods of the same name in the type body, so each `from` overload gets its own
/// owner (`S.from#1`); the first keeps `S.m`. `#` is unspellable, and [`provider_label`] drops
/// it. ONE builder, for `desugar` (which names the providers) and the checker (which binds them).
pub fn method_owner(host: &str, method: &str, nth: usize) -> String {
    if nth == 0 {
        format!("{host}.{method}")
    } else {
        format!("{host}.{method}#{nth}")
    }
}

/// The separator between a method's name and its overload's source type in the internal name of
/// a `from` overload (`from$int`, built by the checker). Unspellable in source, and
/// [`display_fn_name`] cuts the name at it.
pub const OVERLOAD_SEP: char = '$';

/// Render a compiled function's name for a user-visible message — a stack-trace frame, `<fn …>`,
/// a fault. A synthesized provider's internal name is unspellable ON PURPOSE (`$def$2$f.x$`), which
/// also makes it unreadable, so a frame for one is shown as what it is. An overload's internal
/// name (`from$int`) shows its method name (`from`). Every other name passes through
/// borrowed, so this is free on the ordinary path.
pub fn display_fn_name(name: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = name.strip_prefix(PROTOCOL_DEFAULT_PREFIX) {
        std::borrow::Cow::Owned(format!("<default for {rest}>"))
    } else if name.starts_with(PROVIDER_PREFIX) {
        std::borrow::Cow::Owned(format!("<default for {}>", provider_label(name)))
    } else if let Some((base, _)) = name.split_once(OVERLOAD_SEP).filter(|(b, _)| !b.is_empty()) {
        // A name that STARTS with `$` is compiler-private (`$json.decode#3`), not an overload.
        std::borrow::Cow::Borrowed(base)
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

/// Decode a provider name back into a human phrase for a diagnostic (`'x' of 'f'`), which every
/// caller prefixes with its own "the default for …". Deliberately noun-free: the name does not
/// record whether the slot is a **parameter** or a struct **field**, and calling a field a parameter
/// was measurable (`struct S: n: int = S().n` reported `the default value for parameter 'n' of 'S'
/// is cyclic`). Total: an unparseable name (impossible for one [`provider_name`] built) degrades to
/// itself.
pub fn provider_label(name: &str) -> String {
    let Some(rest) = name
        .strip_prefix(PROVIDER_PREFIX)
        .and_then(|r| r.strip_suffix('$'))
    else {
        return format!("'{name}'");
    };
    // `<file>$<slot>$<owner>.<param>` — the owner may itself contain a `.` (`S.m`), the param never
    // does; `<file>` and `<slot>` are both internal coordinates and neither is shown.
    let Some((_, rest)) = rest.split_once('$') else {
        return format!("'{name}'");
    };
    let Some((_, owner_param)) = rest.split_once('$') else {
        return format!("'{name}'");
    };
    match owner_param.rsplit_once('.') {
        Some((owner, param)) => {
            // An overload's owner carries its ordinal (`S.from#1`, see [`method_owner`]).
            let owner = owner.split_once('#').map_or(owner, |(o, _)| o);
            format!("'{param}' of '{owner}'")
        }
        None => format!("'{owner_param}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::display_fn_name;

    /// An overload's internal name shows its method name; a compiler-private name that STARTS with
    /// `$` (`$json.decode#3`) is not an overload and passes through whole.
    #[test]
    fn display_fn_name_cuts_only_an_overload_suffix() {
        assert_eq!(display_fn_name("from$int"), "from");
        assert_eq!(display_fn_name("from$Rat"), "from");
        assert_eq!(display_fn_name("$json.decode#3"), "$json.decode#3");
        assert_eq!(display_fn_name("main"), "main");
    }
}
