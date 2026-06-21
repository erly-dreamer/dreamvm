//! Differential sweep of `io_lib:format/2,3` control sequences vs OTP 29.0.1.
//!
//! DREAM's `io`/`io_lib` BIF surface (`dreamvm-bif-erlang::io_format`) extracts
//! the format string + args and delegates all control-sequence rendering to the
//! erly-owned format engine (`erly_io_lib::format`). This test exercises the
//! whole stack end-to-end through `dream escript` -- the real bytecode path that
//! runs OTP's own `io_lib.beam` / the erly format engine -- and asserts the
//! rendered bytes match OTP 29.0.1's `escript` on the same battery.
//!
//! ## Surface covered
//!
//! Every `~` control the differential sweep (2026-06-20) probed and DREAM
//! renders byte-for-byte like OTP: `~w` `~p` `~W` `~P` (term print, depth),
//! `~s` `~ts` (string/unicode), `~e` `~f` `~g` (float forms with precision and
//! the `~g` science-form exponent thresholds), `~b` `~B` `~.16b/B` `~.2b/B`
//! `~.36b/B` (base-N integers, lower/upper digit case), `~x` `~X` `~#` `~+`
//! (base with prefix), `~c` `~tc` (char + count), `~n` `~i` `~~` `~*` (newline,
//! ignore-arg, literal tilde, field-width-from-arg), field width / precision /
//! pad-char modifiers, and the `badarg` paths (missing arg, wrong arg type,
//! unknown control, truncated control).
//!
//! ## What is deliberately NOT in the battery
//!
//! Atom-keyed map iteration order in `~p`/`~w`/`~P`/`~W`. OTP's flatmap stores
//! atom keys by atom-table index (a per-run, non-portable order); DREAM stores
//! them in stable term-sorted order. Erlang documents map iteration order as
//! undefined, so there is no deterministic oracle to match -- this is a pinned
//! known-divergence (`docs/process/backlog.md`), not a bug. Integer- and
//! string-keyed maps (where term order == OTP's storage order) DO match and are
//! included.
//!
//! Each case is `(format, args_literal, expected)` where `expected` is the
//! OTP-29.0.1-pinned rendered string. The test runs OTP live as a sanity gate
//! (so a baseline shift fails loudly) and then asserts DREAM matches OTP.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_bin(otp_root: &Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

/// One differential case: a format string, an Erlang term literal for the args
/// list, and the OTP-29.0.1-pinned rendered output.
struct Case {
    fmt: &'static str,
    args: &'static str,
    expected: &'static str,
}

const fn c(fmt: &'static str, args: &'static str, expected: &'static str) -> Case {
    Case {
        fmt,
        args,
        expected,
    }
}

/// The battery. Args are Erlang term literals spliced into the generated
/// escript verbatim. `expected` is the pinned OTP 29.0.1 `io_lib:format/2`
/// output for that pair (rendered with `~ts` so the bytes survive a roundtrip).
#[rustfmt::skip]
const CASES: &[Case] = &[
    // ~w / ~p term print
    c("~w", "[foo]", "foo"),
    c("~w", "[[1,2,3]]", "[1,2,3]"),
    c("~w", "[\"hello\"]", "[104,101,108,108,111]"),
    c("~p", "[\"hello\"]", "\"hello\""),
    c("~p", "[{a,\"str\",[1,2]}]", "{a,\"str\",[1,2]}"),
    // ~W / ~P depth-limited
    c("~W", "[[1,[2,[3,[4]]]], 2]", "[1|...]"),
    c("~P", "[[1,[2,[3,[4]]]], 2]", "[1|...]"),
    c("~P", "[{a,b,c,d,e}, 3]", "{a,b,...}"),
    // field width / precision / pad char
    c("~10w", "[foo]", "       foo"),
    c("~-10w", "[foo]", "foo       "),
    c("~10.5w", "[foobar]", "     *****"),
    c("~5s", "[\"abcdefgh\"]", "abcde"),
    c("~-10s", "[\"ab\"]", "ab        "),
    c("~10.3s", "[\"abcdef\"]", "       abc"),
    c("~10..*s", "[$x, \"ab\"]", "xxxxxxxxab"),
    c("~10.5.*s", "[$-, \"abcdefgh\"]", "-----abcde"),
    // ~s / ~ts string + unicode
    c("~s", "[<<\"binstr\">>]", "binstr"),
    c("~s", "[hello]", "hello"),
    c("~ts", "[\"unicode\"]", "unicode"),
    // floats: ~f
    c("~f", "[3.14159]", "3.141590"),
    c("~.2f", "[3.14159]", "3.14"),
    c("~.4f", "[3.14159]", "3.1416"),
    c("~f", "[0.0]", "0.000000"),
    c("~f", "[-2.5]", "-2.500000"),
    c("~10.4f", "[3.14159]", "    3.1416"),
    // floats: ~e (science form)
    c("~e", "[3.14159]", "3.14159e+0"),
    c("~.2e", "[3.14159]", "3.1e+0"),
    c("~.10e", "[1.0]", "1.000000000e+0"),
    c("~e", "[12345.678]", "1.23457e+4"),
    c("~e", "[0.00012345]", "1.23450e-4"),
    c("~e", "[1.0e100]", "1.00000e+100"),
    c("~12.4e", "[3.14159]", "    3.142e+0"),
    // floats: ~g (chooses ~f or ~e by exponent threshold)
    c("~g", "[3.14159]", "3.14159"),
    c("~g", "[0.0001]", "1.00000e-4"),
    c("~g", "[0.001]", "1.00000e-3"),
    c("~g", "[100000.0]", "1.00000e+5"),
    c("~g", "[1000000.0]", "1.00000e+6"),
    c("~g", "[123.456]", "123.456"),
    c("~.3g", "[3.14159]", "3.14"),
    // integers in base, lower vs upper digit case
    c("~b", "[255]", "255"),
    c("~B", "[255]", "255"),
    c("~.16b", "[255]", "ff"),
    c("~.16B", "[255]", "FF"),
    c("~.2b", "[10]", "1010"),
    c("~.36b", "[1295]", "zz"),
    c("~.36B", "[1295]", "ZZ"),
    c("~b", "[-42]", "-42"),
    c("~.16b", "[-255]", "-ff"),
    // ~x / ~X / ~# / ~+ base with prefix
    c("~x", "[255, \"0x\"]", "0x255"),
    c("~X", "[255, \"0x\"]", "0x255"),
    c("~.16x", "[255, \"16#\"]", "16#ff"),
    c("~.16X", "[255, \"16#\"]", "16#FF"),
    c("~#", "[8]", "10#8"),
    c("~+", "[8]", "10#8"),
    c("~.16#", "[255]", "16#FF"),
    c("~.16+", "[255]", "16#ff"),
    // ~c / ~tc char + count
    c("~c", "[$A]", "A"),
    c("~3c", "[$A]", "AAA"),
    // ~n / ~i / ~~ / ~*
    c("a~ib", "[ignored]", "ab"),
    c("100~~", "[]", "100~"),
    c("~*w", "[10, foo]", "       foo"),
    c("~*.*f", "[10, 2, 3.14159]", "      3.14"),
    c("~-*s", "[8, \"hi\"]", "hi      "),
    // ~p printable-list detection
    c("~p", "[[104,105]]", "\"hi\""),
    c("~p", "[[104,105,0]]", "[104,105,0]"),
    // atom quoting in ~w / ~p
    c("~w", "['Atom With Space']", "'Atom With Space'"),
    c("~p", "['normal_atom']", "normal_atom"),
    // ~s on a deep iolist
    c("~s", "[[104, [105], <<\"!\">>]]", "hi!"),
    // integer-keyed map: term order == OTP storage order, so this matches
    c("~p", "[#{1 => x, 2 => y, 3 => z}]", "#{1 => x,2 => y,3 => z}"),
    // binary print
    c("~p", "[<<1,2,3>>]", "<<1,2,3>>"),
    c("~p", "[<<\"text\">>]", "<<\"text\">>"),
    // bignum
    c("~w", "[123456789012345678901234567890]", "123456789012345678901234567890"),
];

/// The error battery: format strings that must raise `error:badarg` on both
/// VMs. The escript wraps each in `try/catch` and prints `ERR` on `badarg`.
#[rustfmt::skip]
const ERROR_CASES: &[(&str, &str)] = &[
    ("~w", "[]"),            // missing arg
    ("~w~w", "[a]"),         // arg count short
    ("~d", "[foo]"),         // wrong type for ~d
    ("~f", "[notfloat]"),    // wrong type for ~f
    ("~q", "[foo]"),         // unknown control
    ("~s", "[123]"),         // ~s on a bare integer
    ("~c", "[foo]"),         // ~c wants integer
    ("~t", "[x]"),           // bare ~t, truncated control
    ("~5", "[x]"),           // number then EOF
    ("~p", "[]"),            // missing arg
    ("~*c", "[bad, $a]"),    // non-integer field-width arg
    // ~d takes NO field-width / precision / pad modifiers (unlike ~b/~B);
    // any modifier makes the control invalid -> badarg. Verified OTP 29.0.1.
    ("~5d", "[42]"),         // field width on ~d
    ("~-5d", "[42]"),        // negative field width on ~d
    ("~5..0d", "[42]"),      // pad char on ~d
];

/// Build an escript that renders every case and prints one `Idx|Body` line per
/// case: `OK<<...>>` for a successful render (bytes inside the markers), or
/// `ERR` for a `badarg`. The `~ts` print preserves exact bytes including
/// trailing whitespace and unicode escapes.
fn build_battery_escript() -> String {
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, case) in CASES.iter().enumerate() {
        body.push_str(&format!(
            "    run({i}, fun() -> io_lib:format(\"{}\", {}) end),\n",
            case.fmt, case.args
        ));
    }
    let base = CASES.len();
    for (j, (fmt, args)) in ERROR_CASES.iter().enumerate() {
        body.push_str(&format!(
            "    run({}, fun() -> io_lib:format(\"{fmt}\", {args}) end),\n",
            base + j
        ));
    }
    body.push_str("    halt(0).\n");
    body.push_str(
        "run(I, F) ->\n\
         \x20   R = try unicode:characters_to_binary(F()) of\n\
         \x20           B when is_binary(B) -> {ok, B};\n\
         \x20           _ -> {err}\n\
         \x20       catch _:_ -> {err} end,\n\
         \x20   case R of\n\
         \x20       {ok, Bin} -> io:format(\"~b|OK<<~ts>>~n\", [I, Bin]);\n\
         \x20       {err} -> io:format(\"~b|ERR~n\", [I])\n\
         \x20   end.\n",
    );
    body
}

fn write_escript(body: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-io-fmt-sweep-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, body).expect("write escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat escript").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod escript");
    }
    p
}

/// Run `escript script` under the given binary, returning the `Idx|Body` result
/// lines keyed by index. `prefix_args` lets the dream binary take the `escript`
/// subcommand.
fn run_battery(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let out = cmd.output().expect("spawn escript battery");
    // Keep only `<idx>|...` result lines. The OTP `escript` compiler prints
    // `format string invalid` warnings (`%   NN| ...`) to stdout for the
    // intentionally-malformed error cases; those start with `%` and a space,
    // never a digit, so a leading-digit check drops them cleanly.
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|')
                .is_some_and(|(idx, _)| !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|l| l.to_string())
        .collect()
}

/// The expected `Idx|Body` line for a successful render or an error.
fn expected_line(i: usize) -> String {
    if i < CASES.len() {
        format!("{i}|OK<<{}>>", CASES[i].expected)
    } else {
        format!("{i}|ERR")
    }
}

/// Every control sequence in the battery renders byte-for-byte identically on
/// DREAM (`dream escript`, the real bytecode + erly format-engine path) and OTP
/// 29.0.1 (`escript`), and every error case raises `badarg` on both. This locks
/// in the DREAM-owned `io`/`io_lib` BIF surface against regression. Atom-keyed
/// map ordering is deliberately excluded (pinned known-divergence; see the
/// module doc).
#[test]
fn dream_io_lib_format_sweep_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_io_lib_format_sweep_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript(&build_battery_escript());
    let total = CASES.len() + ERROR_CASES.len();
    let want: Vec<String> = (0..total).map(expected_line).collect();

    // Sanity gate: OTP 29.0.1 must produce the pinned baseline. A failure here
    // means the pinned oracle drifted (deliberate OTP bump) and the `expected`
    // constants need regenerating -- never silently re-pin.
    let otp_lines = run_battery(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines, want,
        "sanity: OTP 29.0.1 io_lib:format baseline drifted from the pinned expected strings"
    );

    // The contract: DREAM matches OTP byte-for-byte across the whole battery.
    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM io_lib:format diverged from OTP 29.0.1 on a control sequence"
    );
}

/// A *local closure* (`fun(X) -> X + N end`) printed with `~p`/`~w` via the
/// BIF-side fast path must render as OTP's `#Fun<Module.OldIndex.OldUniq>` form,
/// not the placeholder `#Fun<...>`.
///
/// ## Why `standard_error`, not `standard_io`
///
/// `io:format/2` to the group leader (the escript's default device) forwards the
/// request UNEVALUATED to the io_server pid, which renders `~p` itself via OTP's
/// bytecode `io_lib_pretty` -- the erly fast path is never reached. Writing to
/// `standard_error` routes through `Device::Stderr`, which renders BIF-side via
/// `erly_io_lib::format` -> `write::print_single_line`/`write_limited` -> the
/// `Term::NewFun` arm. That is the arm under test, so the case targets it
/// directly. (Pre-fix, this rendered the literal `#Fun<...>`.)
///
/// ## Why a structural assertion, not byte-equality with OTP
///
/// The fun's defining-module atom and `OldUniq` are derived from the escript's
/// auto-generated module name, which DREAM and OTP build with different internal
/// suffixes -- so the exact bytes are NOT portable across VMs. The contract the
/// fix establishes is the *shape*: `#Fun<atom.int.int>` (module . OldIndex .
/// OldUniq), with real numeric fields rather than the `...` placeholder. OTP
/// runs as a sanity gate that the shape itself is correct for 29.0.1.
///
/// OTP source: `erts/emulator/beam/erl_printf_term.c:674-690` (FUN_DEF,
/// is_local_fun) -- `#Fun<`, module atom, `.`, `old_index`, `.`, `old_uniq`,
/// `>`. `~p` and `~w` render identically.
#[test]
fn dream_local_closure_renders_otp_fun_form() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_local_closure_renders_otp_fun_form requires mise OTP 29.0.1");
        return;
    };

    // Capture a free variable so the fun is a genuine local closure (not an
    // export). Render to standard_error (the BIF fast path) with ~p and ~w.
    let body = "#!/usr/bin/env escript\n\
                %%! -noshell\n\
                main(_) ->\n\
                \x20   N = 7,\n\
                \x20   F = fun(X) -> X + N end,\n\
                \x20   io:format(standard_error, \"P|~p~n\", [F]),\n\
                \x20   io:format(standard_error, \"W|~w~n\", [F]),\n\
                \x20   halt(0).\n";
    let script = write_escript(body);

    // The render is written to stderr; capture stderr, keep the `P|`/`W|` lines.
    let run = |bin: &Path, prefix: &[&str]| -> Vec<String> {
        let mut cmd = Command::new(bin);
        cmd.args(prefix)
            .arg(&script)
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off");
        let out = cmd.output().expect("spawn closure escript");
        String::from_utf8_lossy(&out.stderr)
            .lines()
            .filter(|l| l.starts_with("P|") || l.starts_with("W|"))
            .map(str::to_string)
            .collect()
    };

    let otp_lines = run(&otp_bin(&otp_root, "escript"), &[]);
    let dream_lines = run(&dream_bin(), &["escript"]);
    let _ = std::fs::remove_file(&script);

    // `#Fun<atom.int.int>`: module atom non-empty, then OldIndex and OldUniq,
    // each a (possibly negative) integer with at least one digit. rsplitn from
    // the right yields [uniq, index, module-with-any-dots-in-atom].
    let is_local_fun_render = |s: &str| -> bool {
        let Some(inner) = s.strip_prefix("#Fun<").and_then(|s| s.strip_suffix('>')) else {
            return false;
        };
        let parts: Vec<&str> = inner.rsplitn(3, '.').collect();
        let is_int = |f: &str| {
            !f.is_empty()
                && f.bytes().any(|b| b.is_ascii_digit())
                && f.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        };
        parts.len() == 3 && !parts[2].is_empty() && is_int(parts[1]) && is_int(parts[0])
    };

    // Sanity gate: OTP 29.0.1 renders the local-fun shape on both controls.
    assert_eq!(otp_lines.len(), 2, "OTP stderr output: {otp_lines:?}");
    for line in &otp_lines {
        let render = line.split_once('|').expect("Tag|Body").1;
        assert!(
            is_local_fun_render(render),
            "sanity: OTP 29.0.1 closure render not #Fun<atom.int.int>: {render:?}"
        );
    }

    // The contract: DREAM renders both controls as a well-formed local-fun
    // `#Fun<atom.int.int>`, never the `#Fun<...>` placeholder. ~p and ~w match.
    assert_eq!(dream_lines.len(), 2, "DREAM stderr output: {dream_lines:?}");
    let dream_renders: Vec<&str> = dream_lines
        .iter()
        .map(|l| l.split_once('|').expect("Tag|Body").1)
        .collect();
    for render in &dream_renders {
        assert!(
            is_local_fun_render(render),
            "DREAM closure render not #Fun<atom.int.int> (placeholder #Fun<...>?): {render:?}"
        );
    }
    // ~p and ~w render identically (OTP has no print-mode branch for funs).
    assert_eq!(
        dream_renders[0], dream_renders[1],
        "DREAM ~p and ~w closure renders differ: {dream_renders:?}"
    );
}
