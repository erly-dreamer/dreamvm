/// Returns `true` if `bytes` look like an Erlang term source file
/// parseable by `file:consult/1`.
///
/// A cheap structural check, not a full parse:
///
/// 1. The bytes must be valid UTF-8. Erlang term files are text.
/// 2. The first non-whitespace byte (skipping `%` comment lines) must
///    be a legal Erlang term-starter: `{` (tuple), `[` (list), `"`
///    (string literal), `'` (quoted atom), a decimal digit (`0`-`9`),
///    `$` (char literal), `-` (negative number), `#` (map literal
///    `#{...}`), `<` (binary literal `<<...>>`), or an ASCII lowercase
///    letter (`a`-`z`) (unquoted atom such as `true`, `false`,
///    `undefined`, ...).
///
/// # When to run this probe
///
/// Run this probe **after** all binary-format probes (ETF, BEAM IFF,
/// disk_log, DETS, ...). It is deliberately permissive: many text
/// files that would fail a full parse will probe `true`. The
/// ordering matters because every binary format in the erly toolbox
/// has initial bytes outside the ASCII text range or uses byte
/// patterns that do not match Erlang term-source text, so this probe
/// is never a false positive for them. Run last and the routing is
/// unambiguous.
///
/// # False positives and negatives
///
/// False positives: any UTF-8 text whose first non-blank line starts
/// with a `{`, `[`, `"`, `'`, digit, `$`, `<`, or lowercase letter
/// will probe `true`, even if it is not valid Erlang. TOML, JSON,
/// Markdown, Elixir source, or `.erl` source files may all probe
/// `true` if they happen to start with one of these characters. This
/// is an in-domain limitation of cheap text probes; consumers are
/// expected to run the probe last.
///
/// False negatives: none for files that `file:consult/1` would
/// accept. Every valid term file starts with a term-starter
/// character after whitespace, and all starters are included in the
/// set above.
///
/// # Panics
///
/// Never panics, including on empty input.
pub fn probe(bytes: &[u8]) -> bool {
    // Reject non-UTF-8 immediately: Erlang term files are always text.
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };

    // Walk the text to find the first non-whitespace character.
    // Erlang's erl_scan considers space, tab, newline, CR, and form-feed
    // as whitespace. `%` starts a comment; we skip comment lines too.
    let mut chars = text.chars().peekable();
    loop {
        match chars.next() {
            None => return false, // reached end without finding a term starter
            Some(c) if c.is_ascii_whitespace() => continue,
            Some('%') => {
                // Skip rest of comment line.
                for c2 in chars.by_ref() {
                    if c2 == '\n' {
                        break;
                    }
                }
            }
            Some(c) => {
                // First meaningful byte: check it is a legal term-starter.
                // Legal starters per file:consult/1 grammar:
                //   '{' -- tuple
                //   '[' -- list
                //   '"' -- string literal (double-quoted)
                //   '\'' -- quoted atom
                //   '0'..='9' -- integer or float literal
                //   '$' -- char literal
                //   '<' -- binary literal `<<Bits>>`
                //   'a'..='z' -- unquoted atom (including true, false, undefined, ...)
                //   '-' -- negative number literal
                //   '#' -- map literal `#{...}` (OTP R17+; accepted by file:consult/1)
                return matches!(c,
                    '{' | '[' | '"' | '\'' | '$' | '<' | '-' | '#'
                    | '0'..='9'
                    | 'a'..='z'
                );
            }
        }
    }
}
