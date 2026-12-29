//! base: the names of synthesized default providers, and how a message shows them.

/// Name prefix of a synthesized **default-argument provider** — the hidden zero-arg function that
/// evaluates one parameter/field default in the module that DECLARES it (W7-51). `$` is unspellable
/// in Chezzi source, so a provider name can never collide with a user global or an import bind.
pub const PROVIDER_PREFIX: &str = "$def$";

/// Name prefix of the provider-table entry for a shared **protocol default** (`$proto$Shape.describe`):
/// UFCS `Shape.describe(sq)` reaches the one proto the compiler compiled in Pass 2.5, after the
/// calling module. Also the method name a type's row holds what a default call through a protocol
/// value or a bound runs: its override, else that proto. Unspellable in source.
pub const PROTOCOL_DEFAULT_PREFIX: &str = "$proto$";

/// The provider-table name of protocol `protocol`'s bodied default `method`.
pub fn protocol_default_provider(protocol: &str, method: &str) -> String {
    format!("{PROTOCOL_DEFAULT_PREFIX}{protocol}.{method}")
}

/// Which kind of slot a provider was synthesized for. The name embeds it because `owner.param` alone
/// is NOT injective: a struct field (`struct S { m: int = g() }`, owner `S`, param `m`) and a same-named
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

/// What stands between a name that an `@quote` binds and the number that hides it (`t$q41`): no
/// source can spell it, so code in a `$` hole never means it.
const HIDDEN_SEP: &str = "$q";

/// The hidden spelling of the local `name` of a quote. `id` tells two binders apart.
pub fn hidden_local(name: &str, id: u32) -> String {
    format!("{name}{HIDDEN_SEP}{id}")
}

/// What stands before the number of a module in [`module_name`].
const MODULE_SIGIL: &str = "$m";

/// The spelling of `name` as module `file` means it, wherever the code stands: a quoted name has it,
/// and the splice binds it (`macro_expand/names.rs`). `$` keeps it out of any source.
pub fn module_name(file: u32, name: &str) -> String {
    format!("{MODULE_SIGIL}{file}${name}")
}

/// The spelling of module `file` itself, called `label`, for a name read through it (`$m3$lib$.v`).
pub fn module_head(file: u32, label: &str) -> String {
    let last = label.rsplit('.').next().unwrap_or(label);
    format!("{}$", module_name(file, last))
}

/// The module and the name of a [`module_name`].
pub fn split_module_name(spelling: &str) -> Option<(u32, &str)> {
    let (file, name) = spelling.strip_prefix(MODULE_SIGIL)?.split_once('$')?;
    Some((file.parse().ok()?, name))
}

/// Is `name` as [`hidden_local`] made it? The splice adds `$` and a number for each copy.
pub fn is_uncopied_local(name: &str) -> bool {
    name.rsplit_once(HIDDEN_SEP)
        .is_some_and(|(_, id)| !id.contains('$'))
}

/// Is `name` a `prefix$1` of `std.meta.gensym`? The splice adds `$` and a number to it.
pub fn is_uncopied_gensym(name: &str) -> bool {
    name.split_once('$')
        .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The prefix of a `gensym` name that a splice numbered (`cache$1$3`); any other name as it is. For a name
/// only, never for a whole message: text of the user can look the same.
pub fn gensym_prefix(name: &str) -> &str {
    match name.split_once('$') {
        Some((prefix, numbers))
            if !prefix.is_empty()
                && numbers.contains('$')
                && numbers.split('$').all(|n| n.parse::<u32>().is_ok()) =>
        {
            prefix
        }
        Some(_) | None => name,
    }
}

/// The name as its author wrote it, for a parameter label or a message.
pub fn written_name(name: &str) -> &str {
    name.split_once(HIDDEN_SEP).map_or(name, |(n, _)| n)
}

/// `message` with every hidden local and every [`module_name`] in it as its author wrote it.
pub fn written_text(mut message: String) -> String {
    let number = |s: &str| s.len() - s.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let mut from = 0;
    while let Some(i) = message[from..].find(MODULE_SIGIL) {
        let at = from + i;
        let digits = at + MODULE_SIGIL.len();
        let end = digits + number(&message[digits..]);
        if end > digits && message[end..].starts_with('$') {
            let name = end + 1;
            let is_name = |c: char| c.is_alphanumeric() || c == '_';
            let after = message[name..].trim_start_matches(is_name);
            let after = after.strip_prefix('$').map(|a| message.len() - a.len());
            // `$m3$lib$.v` is the binding `v` read through its module, whose name no one wrote.
            match after {
                Some(after) if message[after..].starts_with('.') => {
                    message.replace_range(at..after + 1, "");
                }
                Some(after) => {
                    message.remove(after - 1);
                    message.replace_range(at..name, "");
                }
                None => message.replace_range(at..name, ""),
            }
            from = at;
        } else {
            from = digits;
        }
    }
    let mut from = 0;
    while let Some(i) = message[from..].find(HIDDEN_SEP) {
        let at = from + i;
        let mut end = at + HIDDEN_SEP.len();
        let mut digits = number(&message[end..]);
        if digits == 0 {
            from = end;
            continue;
        }
        while digits > 0 {
            end += digits;
            digits = message[end..].strip_prefix('$').map_or(0, number);
            end += usize::from(digits > 0);
        }
        message.replace_range(at..end, "");
        from = at;
    }
    message
}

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
    } else if crate::ast::test_block_name(name).is_some() {
        // The words of a test's name are the user's, a `$` in them too.
        std::borrow::Cow::Borrowed(name)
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
/// was measurable (`struct S { n: int = S().n }` reported `the default value for parameter 'n' of 'S'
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
            format!("'{}' of '{}'", written_name(param), written_name(owner))
        }
        None => format!("'{owner_param}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An overload's internal name shows its method name; a compiler-private name that STARTS with
    /// `$` (`$json.decode#3`) is not an overload and passes through whole.
    #[test]
    fn display_fn_name_cuts_only_an_overload_suffix() {
        assert_eq!(display_fn_name("from$int"), "from");
        assert_eq!(display_fn_name("from$Rat"), "from");
        assert_eq!(display_fn_name("$json.decode#3"), "$json.decode#3");
        assert_eq!(display_fn_name("main"), "main");
    }

    #[test]
    fn a_hidden_local_shows_as_written() {
        let t = hidden_local("t", 41);
        assert!(is_uncopied_local(&t) && !is_uncopied_local(&format!("{t}$3")));
        assert_eq!(display_fn_name(&t), "t");
        assert_eq!(written_name(&format!("{t}$3$7")), "t");
        assert_eq!(written_name("value$1"), "value$1");
        let provider = provider_name(2, Slot::Param, &t, &hidden_local("k", 5));
        assert_eq!(display_fn_name(&provider), "<default for 'k' of 't'>");
        for (raw, shown) in [
            ("'t$q41' and 'u$q7$3$12'$1 é$q9", "'t' and 'u'$1 é"),
            ("a$q1$q2 $q $qx a$q1$", "a $q $qx a$"),
            (
                "'$m3$foo' '$m12$lib$.v' '$m12$lib$' $meta.x $m3 $m4$a.b",
                "'foo' 'v' 'lib' $meta.x $m3 a.b",
            ),
            // A user's text can look like a `gensym` name.
            ("\"a$1$2\"", "\"a$1$2\""),
        ] {
            assert_eq!(written_text(raw.to_string()), shown);
        }
    }
}
