//! Format command results through the VM's real OTP pretty printer.

use dreamvm_core_code::{CodePath, CodePathSources, EmbeddedArchive};
use dreamvm_host_runtime::core_vm::{ExecOutcome, VmIsolate};
use erly_etf::Term;

/// Run `io_lib:format("~p~n", [Result])` after the user entry returns, taking a
/// proven byte-identical fast path for trivial scalars and short flat tuples.
///
/// Any term outside the proven trivial subset (lists, quoted/reserved atoms,
/// nested or wide tuples, floats, binaries, maps, pids, refs, funs) delegates
/// directly to `io_lib:format("~p~n", [Result])`.
pub(crate) fn pretty_format_result(
    vm: &mut VmIsolate,
    result: &Term,
    embedded_otp: Option<&EmbeddedArchive>,
) -> Option<String> {
    if embedded_otp.is_some()
        && let Some(fast) = try_format_trivial_otp_pretty(result)
    {
        return Some(fast);
    }
    pretty_format_result_via_io_lib(vm, result, embedded_otp)
}

fn pretty_format_result_via_io_lib(
    vm: &mut VmIsolate,
    result: &Term,
    embedded_otp: Option<&EmbeddedArchive>,
) -> Option<String> {
    if vm.check_module_export("io_lib", "format", 2).is_err() {
        let embedded = embedded_otp?.clone();
        let mut code_path = CodePath::from_sources(&CodePathSources::default());
        code_path.set_path(embedded.lib_ebin_dirs());
        code_path.add_embedded_archive(embedded);
        vm.configure_code_path(code_path);
        vm.ensure_kernel_io().ok()?;
        vm.check_module_export("io_lib", "format", 2).ok()?;
    }
    let args = [
        Term::List {
            elements: "~p~n".bytes().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        },
        Term::List {
            elements: vec![result.clone()],
            tail: Box::new(Term::Nil),
        },
    ];
    let ExecOutcome::Value(rendered) = vm.run_scheduled_etf("io_lib", "format", &args).ok()? else {
        return None;
    };
    flatten_chardata(&rendered)
}

const MAX_TRIVIAL_PRETTY_LEN: usize = 60;

fn try_format_trivial_otp_pretty(term: &Term) -> Option<String> {
    let mut out = String::with_capacity(32);
    match term {
        Term::Tuple(elements) if elements.len() <= 8 => {
            out.push('{');
            for (idx, elem) in elements.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_trivial_scalar(elem, &mut out)?;
                if out.len() > MAX_TRIVIAL_PRETTY_LEN {
                    return None;
                }
            }
            out.push('}');
        }
        scalar => {
            write_trivial_scalar(scalar, &mut out)?;
        }
    }
    if out.len() > MAX_TRIVIAL_PRETTY_LEN {
        return None;
    }
    out.push('\n');
    Some(out)
}

fn write_trivial_scalar(term: &Term, out: &mut String) -> Option<()> {
    use std::fmt::Write as _;
    match term {
        Term::SmallInteger(n) => {
            let _ = write!(out, "{n}");
            Some(())
        }
        Term::Integer(n) => {
            let _ = write!(out, "{n}");
            Some(())
        }
        Term::BigInt(_) => {
            let start_len = out.len();
            let _ = write!(out, "{}", erly_syntax::dialect::Dialect::Erlang.term(term));
            (out.len() - start_len <= MAX_TRIVIAL_PRETTY_LEN).then_some(())
        }
        Term::Nil => {
            out.push_str("[]");
            Some(())
        }
        Term::Atom(atom) if is_trivial_unquoted_otp_atom(atom.as_str()) => {
            out.push_str(atom.as_str());
            Some(())
        }
        _ => None,
    }
}

fn is_trivial_unquoted_otp_atom(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_TRIVIAL_PRETTY_LEN {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'@')
    {
        return false;
    }
    !matches!(
        name,
        "after"
            | "and"
            | "andalso"
            | "band"
            | "begin"
            | "bnot"
            | "bor"
            | "bsl"
            | "bsr"
            | "bxor"
            | "case"
            | "catch"
            | "cond"
            | "div"
            | "else"
            | "end"
            | "fun"
            | "if"
            | "let"
            | "maybe"
            | "not"
            | "of"
            | "or"
            | "orelse"
            | "receive"
            | "rem"
            | "try"
            | "when"
            | "xor"
    )
}

fn flatten_chardata(root: &Term) -> Option<String> {
    let mut output = String::new();
    let mut pending = Vec::new();
    pending.try_reserve(1).ok()?;
    pending.push(root);
    while let Some(value) = pending.pop() {
        match value {
            Term::Nil => {}
            Term::SmallInteger(value) => {
                output.try_reserve(4).ok()?;
                output.push(char::from(*value));
            }
            Term::Integer(value) => {
                let character = char::from_u32(u32::try_from(*value).ok()?)?;
                output.try_reserve(character.len_utf8()).ok()?;
                output.push(character);
            }
            Term::Binary(bytes) => {
                let text = std::str::from_utf8(bytes).ok()?;
                output.try_reserve(text.len()).ok()?;
                output.push_str(text);
            }
            Term::List { elements, tail } => {
                pending.try_reserve(elements.len().checked_add(1)?).ok()?;
                pending.push(tail);
                pending.extend(elements.iter().rev());
            }
            _ => return None,
        }
    }
    Some(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_etf::{BigInt, Sign};
    use erly_symbols::Atom;

    fn atom(name: &str) -> Atom {
        Atom::known(name)
    }

    fn big_u128(sign: Sign, value: u128) -> Term {
        let mut digits = value.to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(BigInt { sign, digits })
    }

    #[test]
    fn trivial_fast_path_matches_real_otp_io_lib_format() {
        let accepted = vec![
            Term::SmallInteger(0),
            Term::SmallInteger(255),
            Term::Integer(-42),
            Term::Integer(24_157_817),
            big_u128(Sign::Positive, 123_456_789_012_345_678_901_234_567_890_u128),
            big_u128(Sign::Negative, 98_765_432_109_876_543_210_987_654_321_u128),
            Term::Nil,
            Term::Atom(atom("ok")),
            Term::Atom(atom("true")),
            Term::Atom(atom("false")),
            Term::Atom(atom("undefined")),
            Term::Atom(atom("error")),
            Term::Atom(atom("query")),
            Term::Atom(atom("foo_bar@baz9")),
            Term::Tuple(vec![]),
            Term::Tuple(vec![Term::Atom(atom("ok")), Term::Integer(42)]),
            Term::Tuple(vec![
                Term::SmallInteger(4),
                Term::Integer(3_000_000),
                Term::Integer(12_000_000),
            ]),
            Term::Tuple(vec![
                Term::SmallInteger(0),
                Term::Integer(-42),
                Term::Atom(atom("ok")),
                Term::Nil,
            ]),
        ];

        assert_eq!(
            try_format_trivial_otp_pretty(&accepted[0]).as_deref(),
            Some("0\n")
        );
        assert_eq!(
            try_format_trivial_otp_pretty(&accepted[16]).as_deref(),
            Some("{4,3000000,12000000}\n")
        );

        if let Some(archive) = crate::embedded_otp::embedded_otp() {
            let mut vm = VmIsolate::new();
            for term in &accepted {
                let fast = try_format_trivial_otp_pretty(term)
                    .unwrap_or_else(|| panic!("expected fast path for {term:?}"));
                let oracle = pretty_format_result_via_io_lib(&mut vm, term, Some(&archive))
                    .unwrap_or_else(|| panic!("expected io_lib format for {term:?}"));
                assert_eq!(fast, oracle, "mismatch on {term:?}");
            }
        }
    }

    #[test]
    fn trivial_fast_path_declines_reserved_words_lists_floats_and_wide_terms() {
        for reserved in [
            "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor",
            "case", "catch", "cond", "div", "else", "end", "fun", "if", "let", "maybe", "not",
            "of", "or", "orelse", "receive", "rem", "try", "when", "xor",
        ] {
            assert_eq!(
                try_format_trivial_otp_pretty(&Term::Atom(atom(reserved))),
                None,
                "reserved word {reserved} must fall through to io_lib"
            );
        }

        let declined = vec![
            Term::Atom(atom("")),
            Term::Atom(atom("Upper")),
            Term::Atom(atom("foo-bar")),
            Term::Atom(atom("foo bar")),
            Term::Atom(atom(&"a".repeat(61))),
            Term::BigInt(BigInt {
                sign: Sign::Positive,
                digits: vec![0xFF; 32],
            }),
            Term::Float(erly_etf::EtfFloat::try_from(1.5_f64).unwrap()),
            Term::List {
                elements: vec![Term::SmallInteger(97), Term::SmallInteger(98)],
                tail: Box::new(Term::Nil),
            },
            Term::Binary(vec![1, 2, 3]),
            Term::Map(vec![]),
            // Nested tuple
            Term::Tuple(vec![Term::Tuple(vec![Term::SmallInteger(1)])]),
            // > 8 tuple elements
            Term::Tuple(vec![Term::SmallInteger(1); 9]),
            // Rendered tuple > 60 chars
            Term::Tuple(vec![
                Term::Atom(atom("aaaaaaaaaa")),
                Term::Atom(atom("bbbbbbbbbb")),
                Term::Atom(atom("cccccccccc")),
                Term::Atom(atom("dddddddddd")),
                Term::Atom(atom("eeeeeeeeee")),
                Term::Atom(atom("ffffffffff")),
            ]),
        ];

        for term in &declined {
            assert_eq!(
                try_format_trivial_otp_pretty(term),
                None,
                "expected fast path refusal for {term:?}"
            );
        }
    }
}
