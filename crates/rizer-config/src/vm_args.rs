//! `vm.args` parser and typed model.

use thiserror::Error;

/// One `vm.args` file's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmArgs {
    /// Flag entries in source order. Comments and blank lines are
    /// elided.
    pub flags: Vec<VmFlag>,
}

/// One flag entry from a `vm.args` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmFlag {
    /// 1-based source line.
    pub line: u32,
    /// The flag name as it appeared (`-name`, `+P`, etc.).
    pub name: String,
    /// Whitespace-separated arguments to the flag. May be empty.
    pub args: Vec<String>,
}

impl VmArgs {
    /// All flags whose name exactly matches `name`. Source-ordered.
    pub fn flags_named<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a VmFlag> + 'a {
        let owned = name.to_string();
        self.flags.iter().filter(move |f| f.name == owned)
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
    #[error("malformed flag at line {line}: {token:?}")]
    MalformedFlag {
        /// 1-based source line.
        line: u32,
        /// The offending token.
        token: String,
    },
}

/// Parse a `vm.args` file into a typed [`VmArgs`] value.
pub fn parse_vm_args(bytes: &[u8]) -> Result<VmArgs, VmArgsError> {
    let text = std::str::from_utf8(bytes).map_err(|e| VmArgsError::InvalidUtf8 {
        offset: e.valid_up_to(),
    })?;

    let mut flags = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line_no = u32::try_from(idx + 1).unwrap_or(u32::MAX);
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut tokens = trimmed.split_whitespace();
        // `trimmed.is_empty()` was checked above, so the tokeniser
        // always yields at least one token here.
        let name = tokens
            .next()
            .expect("non-empty trimmed line yields at least one token");
        if !name.starts_with('-') && !name.starts_with('+') {
            return Err(VmArgsError::MalformedFlag {
                line: line_no,
                token: name.to_string(),
            });
        }
        let args: Vec<String> = tokens.map(str::to_string).collect();
        flags.push(VmFlag {
            line: line_no,
            name: name.to_string(),
            args,
        });
    }

    Ok(VmArgs { flags })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<VmArgs, VmArgsError> {
        parse_vm_args(src.as_bytes())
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
        assert_eq!(v.flags[0].args, vec!["foo@host".to_string()]);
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
        assert_eq!(v.flags[0].args, vec!["true".to_string()]);
        assert_eq!(v.flags[1].name, "+P");
        assert_eq!(v.flags[1].args, vec!["1048576".to_string()]);
    }

    #[test]
    fn malformed_flag_errors() {
        let err = parse("not_a_flag value\n").unwrap_err();
        assert!(matches!(err, VmArgsError::MalformedFlag { line: 1, .. }));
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
        assert_eq!(pa[0].args, vec!["lib1".to_string()]);
        assert_eq!(pa[2].args, vec!["lib3".to_string()]);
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
        assert_eq!(
            v.flags[0].args,
            vec!["n@h".to_string(), "extra".to_string()]
        );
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
