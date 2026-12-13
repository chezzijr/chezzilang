//! Method-chain continuation across a newline: `chain_continues` decides whether the line just ended
//! and the next content line are ONE logical line (only `.` / `?.` continue a chain).
//!
//! The lexer is the one seam: a continuation suppresses the NEWLINE exactly as the bracket rule
//! does, so the parser, AST, checker and engine see an ordinary postfix chain.

use super::Lexer;

impl Lexer {
    /// Does the logical line continue past the newline just consumed? Multi-line method chains:
    /// only `.` / `?.` continue a chain. Two forms:
    ///   - a TRAILING dot: the last real token was `.` / `?.`, and the next content line starts
    ///     with a member name (a word char — `1.` then `5` is not a chain);
    ///   - a LEADING dot: the next content line starts with `.` / `?.` (not `..` / `?..`) and a
    ///     member name follows it (a leading `.5` is not a chain).
    ///
    /// Either way the continuation line must be indented DEEPER than the line the chain started on
    /// (`line_width`, unchanged across suppressed lines), as in Python; a same-indent or dedented
    /// dot keeps normal layout and stays a syntax error. Blank and comment-only lines between are
    /// skipped. A tab in the continuation's indentation is not a chain: `scan_indentation` rejects
    /// it with its own message.
    pub(super) fn chain_continues(&self) -> bool {
        let mut i = self.pos;
        loop {
            let mut width = 0;
            while self.chars.get(i) == Some(&' ') {
                i += 1;
                width += 1;
            }
            match self.chars.get(i) {
                None => return false,
                Some('\n') => {
                    i += 1;
                    continue;
                }
                Some('#') => {
                    while !matches!(self.chars.get(i), None | Some('\n')) {
                        i += 1;
                    }
                    continue;
                }
                Some(_) => {
                    if width <= self.line_width || self.chars.get(i) == Some(&'\t') {
                        return false;
                    }
                    let at = |j: usize| self.chars.get(j).copied();
                    // A member name starts like an identifier (letter or `_`), never a digit:
                    // `.5` is not a chain.
                    let name_after =
                        |j: usize| at(j).is_some_and(|c| c.is_alphabetic() || c == '_');
                    if self.after_dot {
                        return name_after(i);
                    }
                    return match (at(i), at(i + 1), at(i + 2)) {
                        (Some('.'), Some('.'), _) => false,
                        (Some('.'), _, _) => name_after(i + 1),
                        (Some('?'), Some('.'), Some('.')) => false,
                        (Some('?'), Some('.'), _) => name_after(i + 2),
                        _ => false,
                    };
                }
            }
        }
    }
}
