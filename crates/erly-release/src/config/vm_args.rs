//! `vm.args` parser and typed model.

use std::ffi::{OsStr, OsString};
use std::fmt;

use thiserror::Error;

/// One `vm.args` file's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmArgs {
    /// Flag entries in source order. Comments and blank lines are
    /// elided.
    pub flags: Vec<VmFlag>,
}

/// One flag entry from a `vm.args` file.
///
/// Its `Debug` output shows only arguments that cannot be secrets: those of
/// `+` flags and [`flag_operands_are_public`] flags, and `-env` values under a
/// name that is not [sensitive](is_sensitive_field).
#[derive(Clone, PartialEq, Eq)]
pub struct VmFlag {
    /// 1-based source line.
    pub line: u32,
    /// The flag name as it appeared (`-name`, `+P`, etc.).
    pub name: String,
    /// Arguments to the flag. May be empty. An `erl` argument is a native
    /// string, which need not be UTF-8: a directory after `-pa`, say.
    pub args: Vec<OsString>,
}

impl VmFlag {
    /// The argument at `index` as text, or `None` when there is none or it is
    /// not UTF-8.
    #[must_use]
    pub fn text(&self, index: usize) -> Option<&str> {
        self.args.get(index)?.to_str()
    }
}

impl fmt::Debug for VmFlag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { line, name, args } = self;
        let shown = if name == "-env" {
            match args.first() {
                Some(variable) if is_sensitive_field(&variable.to_string_lossy()) => 1,
                _ => 2,
            }
        } else if name.starts_with('+') || flag_operands_are_public(name) {
            // A line can hold a second flag, such as `-name n@h -setcookie secret`.
            args.iter()
                .position(|arg| arg.as_encoded_bytes().starts_with(b"-"))
                .unwrap_or(args.len())
        } else {
            0
        };
        let args: Vec<&OsStr> = args
            .iter()
            .enumerate()
            .map(|(index, arg)| {
                if index < shown {
                    arg.as_os_str()
                } else {
                    OsStr::new("<redacted>")
                }
            })
            .collect();
        f.debug_struct("VmFlag")
            .field("line", line)
            .field("name", name)
            .field("args", &args)
            .finish()
    }
}

/// Whether a setting, flag, or environment variable name identifies a secret.
///
/// Diagnostics and `Debug` output replace the value of a sensitive name with
/// `<redacted>`. Matching ignores case, so `node.cookie`, `-setcookie`, and
/// `RELEASE_COOKIE` all qualify.
#[must_use]
pub fn is_sensitive_field(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "cookie",
        "password",
        "secret",
        "token",
        "private_key",
        "credential",
    ]
    .iter()
    .any(|word| key.contains(word))
}

/// Whether the operands of the `-` flag `name` are names or paths, which
/// diagnostics may show. Those of any other `-` flag may hold a secret.
#[must_use]
pub fn flag_operands_are_public(name: &str) -> bool {
    matches!(
        name,
        "-args_file"
            | "-bindir"
            | "-boot"
            | "-boot_var"
            | "-config"
            | "-configfd"
            | "-home"
            | "-mode"
            | "-name"
            | "-pa"
            | "-path"
            | "-progname"
            | "-pz"
            | "-root"
            | "-sname"
            | "-start_epmd"
    )
}

impl VmArgs {
    /// All flags whose name exactly matches `name`. Source-ordered.
    pub fn flags_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a VmFlag> + 'a {
        self.flags.iter().filter(move |f| f.name == name)
    }
}

/// `vm.args` parse error.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum VmArgsError {
    /// Bytes were not valid UTF-8.
    #[error("vm.args bytes are not valid UTF-8 at byte offset {offset}")]
    InvalidUtf8 {
        /// Byte offset of the first invalid byte.
        offset: usize,
    },
    /// A flag-shaped token did not start with `-` or `+`.
    ///
    /// The token itself is left out: it may be a misplaced cookie.
    #[error("malformed flag at line {line}: expected a token starting with '-' or '+'")]
    MalformedFlag {
        /// 1-based source line.
        line: u32,
    },
    /// The input holds a NUL byte, which no process argument can carry.
    #[error("contains an embedded NUL byte at byte offset {offset}")]
    EmbeddedNul {
        /// Byte offset of the first NUL.
        offset: usize,
    },
}

/// Split an `-args_file` or an `ERL_FLAGS`-style variable into arguments, as
/// OTP's `build_args_from_string` (`erts/etc/common/erlexec.c`) does.
///
/// The input is one flat stream of bytes, so a quoted argument can span lines
/// and an argument need not be UTF-8:
///
/// - ASCII whitespace, vertical tab included, separates arguments.
/// - `'...'` and `"..."` keep everything up to the matching quote, or the end
///   of input, literally. A backslash inside quotes is an ordinary character,
///   and empty quotes make an empty argument.
/// - Outside quotes, `\` keeps the next byte literally.
/// - With `allow_comments`, an unquoted `#` ends the argument and starts a
///   comment that runs to the end of the line. OTP allows comments in files
///   only.
///
/// ```
/// use erly_release::config::tokenize_erlexec_bytes;
///
/// let args = tokenize_erlexec_bytes(b"-name a@b # node\n-eval 'x() ->\n ok.'", true)?;
/// assert_eq!(args, [&b"-name"[..], b"a@b", b"-eval", b"x() ->\n ok."]);
/// # Ok::<(), erly_release::config::VmArgsError>(())
/// ```
///
/// # Errors
///
/// [`VmArgsError::EmbeddedNul`] when the input holds a NUL byte anywhere. OTP
/// silently ignores everything from a NUL on; refusing it keeps a damaged file
/// from dropping flags.
pub fn tokenize_erlexec_bytes(
    bytes: &[u8],
    allow_comments: bool,
) -> Result<Vec<Vec<u8>>, VmArgsError> {
    if let Some(offset) = bytes.iter().position(|byte| *byte == 0) {
        return Err(VmArgsError::EmbeddedNul { offset });
    }
    let mut tokens = Vec::new();
    let mut token: Option<Vec<u8>> = None;
    let mut rest = bytes.iter().copied();
    while let Some(byte) = rest.next() {
        match byte {
            b' ' | b'\n' | b'\r' | b'\t' | 0x0b | 0x0c => tokens.extend(token.take()),
            b'#' if allow_comments => {
                tokens.extend(token.take());
                rest.by_ref().find(|byte| *byte == b'\n');
            }
            b'\'' | b'"' => token
                .get_or_insert_default()
                .extend(rest.by_ref().take_while(|inner| *inner != byte)),
            b'\\' => token.get_or_insert_default().extend(rest.next()),
            _ => token.get_or_insert_default().push(byte),
        }
    }
    tokens.extend(token);
    Ok(tokens)
}

/// Parse a `vm.args` file into a typed [`VmArgs`] value.
///
/// Tokenisation mirrors OTP's `build_args_from_string` in
/// `erts/etc/common/erlexec.c`, the routine `read_args_file` runs over
/// `-args_file` content (`build_args_from_string(astr, !0)`, comments
/// enabled). Within a line: whitespace (` `, `\t`, `\f`, `\v`) delimits
/// tokens; an unquoted, unescaped `#` starts an end-of-line comment;
/// `"..."` and `'...'` strip their quotes and take the content
/// literally to the closing quote (or end of line); `\X` takes the next
/// char literally.
///
/// Grouping stays line-based, the universal one-flag-per-line vm.args
/// convention: the first token of a line is the flag name (it must
/// start with `-` or `+`), the rest are its arguments. A value that
/// legitimately begins with `-` stays an argument of its flag rather
/// than starting a new one. Lines are split on `\n`, `\r\n`, and bare
/// `\r` (classic-Mac endings); OTP treats every one of these as
/// whitespace in its flat stream, so each ends a logical line here.
///
/// Known divergence from OTP's flat argument-file stream
/// (`erlexec.c` `build_args_from_string` keeps quoted and escaped
/// token state across the whole file): a quoted token spanning a line
/// break, an escape before a line break, and an argument on the line
/// after its flag all parse differently here.
pub fn parse_vm_args(bytes: &[u8]) -> Result<VmArgs, VmArgsError> {
    let text = std::str::from_utf8(bytes).map_err(|e| VmArgsError::InvalidUtf8 {
        offset: e.valid_up_to(),
    })?;

    let mut flags = Vec::new();
    for (idx, line) in logical_lines(text).enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        // `tokenize_line` already allocated one `String` per token;
        // consume them into the flag rather than cloning each one and
        // dropping the originals at the end of the iteration.
        let mut tokens = tokenize_line(line).into_iter();
        let Some(name) = tokens.next() else {
            // Blank or comment-only line: elided, but it still
            // occupies a source line number.
            continue;
        };
        if !name.starts_with('-') && !name.starts_with('+') {
            return Err(VmArgsError::MalformedFlag { line: line_no });
        }
        flags.push(VmFlag {
            line: line_no,
            name,
            args: tokens.map(OsString::from).collect(),
        });
    }

    Ok(VmArgs { flags })
}

/// Split `text` into logical lines on `\n`, `\r\n`, and bare `\r`.
///
/// `str::lines` recognises only `\n` and `\r\n`; a bare `\r` (classic
/// Mac OS) would otherwise stay embedded in a token and pollute the
/// line-level flag-name and comment checks. OTP's launcher treats `\r`
/// as ordinary whitespace, so a bare `\r` ends a token (and here, a
/// logical line) like any other line ending. A `\r\n` pair counts as a
/// single line ending, not two empty lines.
fn logical_lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n')
        .flat_map(|line| line.strip_suffix('\r').unwrap_or(line).split('\r'))
}

/// Tokenize one logical line into its flag name and argument tokens,
/// applying OTP's quoting / escaping / comment rules.
fn tokenize_line(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        // Skip leading intra-line whitespace before the next token.
        while matches!(chars.peek(), Some(' ' | '\t' | '\x0c' | '\x0b')) {
            chars.next();
        }
        match chars.peek() {
            None => break,
            // An unquoted, unescaped `#` comments out the rest of the
            // line. No further tokens.
            Some('#') => break,
            _ => {}
        }
        tokens.push(read_token(&mut chars));
    }
    tokens
}

/// Read one token starting at the current position, consuming through
/// quoted runs and escapes, stopping at unquoted whitespace, an
/// unquoted `#`, or end of line.
fn read_token(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut token = String::new();
    while let Some(&c) = chars.peek() {
        match c {
            ' ' | '\t' | '\x0c' | '\x0b' | '#' => break,
            '"' => {
                chars.next();
                read_quoted(chars, &mut token, '"');
            }
            '\'' => {
                chars.next();
                read_quoted(chars, &mut token, '\'');
            }
            '\\' => {
                // AcceptNext: take the next char literally within this
                // logical line, if any.
                chars.next();
                if let Some(next) = chars.next() {
                    token.push(next);
                }
            }
            _ => {
                token.push(c);
                chars.next();
            }
        }
    }
    token
}

/// Collect a quoted run into `token`, stopping at the matching closing
/// `quote` (consumed) or end of line (OTP's `\0`). Quote characters are
/// stripped; the closing quote, if present, is consumed.
fn read_quoted(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    token: &mut String,
    quote: char,
) {
    for c in chars.by_ref() {
        if c == quote {
            return;
        }
        token.push(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<VmArgs, VmArgsError> {
        parse_vm_args(src.as_bytes())
    }

    #[test]
    fn erlexec_tokens_follow_otp_quoting_comment_and_escape_rules() {
        let text = |bytes: &[u8], comments| -> Vec<String> {
            tokenize_erlexec_bytes(bytes, comments)
                .unwrap()
                .into_iter()
                .map(|token| String::from_utf8(token).unwrap())
                .collect()
        };
        for (input, expected) in [
            ("", &[][..]),
            (" \x0b\x0c\r\n", &[]),
            ("a \t b", &["a", "b"]),
            ("a#b\nc", &["a", "c"]),
            ("# only a comment", &[]),
            ("a\\#b \\ c", &["a#b", " c"]),
            ("'x\ny' \"\" ''", &["x\ny", "", ""]),
            // The second quote closes the string, so ` b` starts a new token.
            (r#""a\" b""#, &["a\\", "b"]),
            ("a'b c'd", &["ab cd"]),
            ("'open # end", &["open # end"]),
            ("a\\", &["a"]),
            ("\\", &[""]),
        ] {
            assert_eq!(text(input.as_bytes(), true), expected, "{input:?}");
        }
        assert_eq!(text(b"a#b # c", false), ["a#b", "#", "c"]);
        assert_eq!(
            tokenize_erlexec_bytes(b"-pa \xff/ebin", false).unwrap(),
            [&b"-pa"[..], b"\xff/ebin"]
        );
        assert_eq!(
            tokenize_erlexec_bytes(b"a 'b\0c'", true),
            Err(VmArgsError::EmbeddedNul { offset: 4 })
        );
    }

    #[test]
    fn empty_input_yields_no_flags() {
        assert!(parse("").unwrap().flags.is_empty());
        assert!(parse("\n\n").unwrap().flags.is_empty());
    }

    #[test]
    fn comments_and_blank_lines_are_elided() {
        let v = parse("# comment\n\n# another\n-name foo@host\n").unwrap();
        assert_eq!(v.flags.len(), 1);
        assert_eq!(v.flags[0].name, "-name");
        assert_eq!(v.flags[0].args, ["foo@host"]);
    }

    #[test]
    fn line_numbers_are_one_based() {
        // Line 1 is a comment; line 2 blank; line 3 is the flag.
        let v = parse("# c\n\n-name n@h\n").unwrap();
        assert_eq!(v.flags[0].line, 3);
    }

    #[test]
    fn plus_flags_recognised() {
        let v = parse("+K true\n+P 1048576\n").unwrap();
        assert_eq!(v.flags.len(), 2);
        assert_eq!(v.flags[0].name, "+K");
        assert_eq!(v.flags[0].args, ["true"]);
        assert_eq!(v.flags[1].name, "+P");
        assert_eq!(v.flags[1].args, ["1048576"]);
    }

    #[test]
    fn malformed_flag_errors() {
        let err = parse("not_a_flag value\n").unwrap_err();
        assert_eq!(err, VmArgsError::MalformedFlag { line: 1 });
    }

    #[test]
    fn a_malformed_line_is_reported_without_its_text() {
        let err = parse("-noshell\nhunter2 -setcookie\n").unwrap_err();
        let shown = format!("{err} {err:?}");
        assert!(shown.contains("line 2"), "{shown}");
        assert!(!shown.contains("hunter2"), "{shown}");
    }

    #[test]
    fn debug_output_hides_arguments_that_may_be_secrets() {
        let args = parse(
            "-setcookie hunter2\n-setcookie peer@h -hunter2\n-env API_TOKEN hunter2\n\
             -env MODE -visible-value hunter2\n-eval set_cookie(hunter2)\n\
             -name visible@h -setcookie hunter2\n+P 4096 -setcookie hunter2\n",
        )
        .unwrap();
        let shown = format!("{args:?} {args:#?}");
        assert!(!shown.contains("hunter2"), "{shown}");
        for visible in [
            "-setcookie",
            "API_TOKEN",
            "-visible-value",
            "visible@h",
            "4096",
        ] {
            assert!(shown.contains(visible), "{visible}: {shown}");
        }
    }

    #[test]
    fn invalid_utf8_errors() {
        let bytes = [0x2du8, 0x6e, 0xff, 0xfe];
        let err = parse_vm_args(&bytes).unwrap_err();
        assert!(matches!(err, VmArgsError::InvalidUtf8 { .. }));
    }

    #[test]
    fn flags_named_yields_all_occurrences() {
        let v = parse("-pa lib1\n-pa lib2\n-pa lib3\n").unwrap();
        let pa: Vec<_> = v.flags_named("-pa").collect();
        assert_eq!(pa.len(), 3);
        assert_eq!(pa[0].args, ["lib1"]);
        assert_eq!(pa[2].args, ["lib3"]);
    }

    #[test]
    fn no_args_flag_has_empty_args() {
        let v = parse("-noshell\n").unwrap();
        assert_eq!(v.flags[0].name, "-noshell");
        assert!(v.flags[0].args.is_empty());
    }

    #[test]
    fn whitespace_runs_collapse() {
        let v = parse("-name   n@h\t\textra\n").unwrap();
        assert_eq!(v.flags[0].args, ["n@h", "extra"]);
    }

    #[test]
    fn crlf_line_endings_handled() {
        let v = parse("-name n@h\r\n+K true\r\n").unwrap();
        assert_eq!(v.flags.len(), 2);
        assert_eq!(v.flags[0].name, "-name");
    }

    #[test]
    fn mixed_lf_and_crlf_line_endings_handled() {
        // A file edited across OSes often interleaves `\n` and `\r\n`.
        // `str::lines()` handles both; pin the contract end-to-end.
        let v = parse("-name n@h\n+K true\r\n-noshell\n").unwrap();
        assert_eq!(v.flags.len(), 3);
        assert_eq!(v.flags[0].name, "-name");
        assert_eq!(v.flags[1].name, "+K");
        assert_eq!(v.flags[2].name, "-noshell");
    }

    #[test]
    fn double_quoted_arg_strips_quotes() {
        // OTP's erlexec.c build_args_from_string BuildDQuoted state
        // strips the surrounding quotes and takes the content literally.
        let v = parse("-name \"node@host\"\n").unwrap();
        assert_eq!(v.flags[0].name, "-name");
        assert_eq!(v.flags[0].args, ["node@host"]);
    }

    #[test]
    fn single_quoted_arg_preserves_inner_whitespace() {
        // BuildSQuoted collects everything up to the closing quote,
        // including spaces. The quotes are stripped, the space stays.
        let v = parse("-name 'a b'\n").unwrap();
        assert_eq!(v.flags[0].name, "-name");
        assert_eq!(v.flags[0].args, ["a b"]);
    }

    #[test]
    fn mid_line_comment_is_dropped() {
        // An unquoted `#` starts a comment to end-of-line; the rest of
        // the line is discarded (Build -> Start -> BuildComment in OTP).
        let v = parse("-pa lib/foo # comment\n").unwrap();
        assert_eq!(v.flags[0].name, "-pa");
        assert_eq!(v.flags[0].args, ["lib/foo"]);
    }

    #[test]
    fn mid_token_hash_terminates_token_and_comments_rest_of_line() {
        // OTP's `Build` state (erlexec.c:1837-1855) treats an unquoted
        // `#` as BOTH a token terminator and a comment opener: `p` is not
        // advanced, the token is closed, and `Start` -> `Build0` then
        // enters `BuildComment`. So `-name node#1` yields the argument
        // `node`, not `node#1`, and everything after is discarded.
        // OTP's own erlexec_SUITE relies on this: an args file line
        // `+\#500#anothercomment -MiscArg11` keeps `-#500` (escaped) and
        // drops `-MiscArg11` (erlexec_SUITE.erl:220, 241-242, 251).
        let v = parse("-name node#1 -setcookie c\n-pa a#b\n").unwrap();
        assert_eq!(v.flags.len(), 2);
        assert_eq!(v.flags[0].name, "-name");
        assert_eq!(
            v.flags[0].args,
            ["node"],
            "mid-token # terminates the token"
        );
        assert_eq!(v.flags[1].name, "-pa");
        assert_eq!(v.flags[1].args, ["a"]);
    }

    #[test]
    fn quoted_hash_is_literal() {
        // BuildDQuoted / BuildSQuoted copy `#` verbatim (erlexec.c:1875-1902).
        let v = parse("-name \"node#1\"\n-pa 'a#b'\n").unwrap();
        assert_eq!(v.flags[0].args, ["node#1"]);
        assert_eq!(v.flags[1].args, ["a#b"]);
    }

    #[test]
    fn backslash_escape_takes_next_char_literally() {
        // AcceptNext: `\X` yields a literal X. `\#` escapes the comment
        // delimiter; `\ ` escapes the whitespace delimiter.
        let v = parse("-name a\\#b\n-foo a\\ b\n").unwrap();
        assert_eq!(v.flags[0].args, ["a#b"]);
        assert_eq!(v.flags[1].args, ["a b"]);
    }

    #[test]
    fn trailing_backslash_is_line_local_escape() {
        let v = parse("-name foo\\\n").unwrap();
        assert_eq!(v.flags[0].name, "-name");
        assert_eq!(v.flags[0].args, ["foo"]);
    }

    #[test]
    fn bare_cr_separates_lines() {
        // Classic-Mac line endings: a bare `\r` ends a logical line.
        let v = parse("-name n@h\r-K true\r").unwrap();
        assert_eq!(v.flags.len(), 2);
        assert_eq!(v.flags[0].name, "-name");
        assert_eq!(v.flags[0].args, ["n@h"]);
        assert_eq!(v.flags[1].name, "-K");
        assert_eq!(v.flags[1].args, ["true"]);
    }

    #[test]
    fn bare_minus_or_plus_yields_named_flag_with_no_args() {
        // The current contract: `-` and `+` alone are accepted as flag
        // names (they pass the starts_with('-')/starts_with('+') check).
        // Pin the observed behaviour so a future tighten-to-MalformedFlag
        // refactor is a deliberate decision.
        let v = parse("-\n+\n").unwrap();
        assert_eq!(v.flags.len(), 2);
        assert_eq!(v.flags[0].name, "-");
        assert!(v.flags[0].args.is_empty());
        assert_eq!(v.flags[1].name, "+");
        assert!(v.flags[1].args.is_empty());
    }
}
