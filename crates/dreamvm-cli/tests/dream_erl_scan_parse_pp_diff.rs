//! Differential sweep of the source-tooling backbone -- `erl_scan`,
//! `erl_parse`, `erl_pp`, and `erl_anno` -- vs OTP 29.0.1.
//!
//! These four stdlib modules are the tokenizer / parser / pretty-printer /
//! annotation surface that `escript`, the compiler, `dialyzer`, and every
//! Erlang formatter sit on top of. DREAM runs them as OTP's own stdlib
//! bytecode over its term / list / binary / `io_lib` BIF surface, so a
//! divergence here means a divergence in a primitive BIF underneath -- not in
//! the Erlang source of these modules. This test exercises the whole stack
//! end-to-end through `dream escript` (the real bytecode path) and asserts the
//! tokens, AST, error tuples, pretty-printed text, and annotation accessors
//! match OTP 29.0.1 on the same battery.
//!
//! ## Surface covered
//!
//! - `erl_scan:string/1,2,3`: integer bases (`16#FF`, `2#101`, `36#ZZ`),
//!   digit separators (`1_000_000`, `16#1_000`), char literals (`$\n`,
//!   `$\^A`, `$\x{1F600}`, `$\101`), float forms (`1.0e10`, `1.0E-5`), the
//!   `.5` dot-then-integer split, string + quoted-atom escapes, column
//!   tracking (`{Line,Col}` anchored scans), and the exact `{error, Info, End}`
//!   tuple on bad tokens (`16#G`, unterminated string/atom, `1e`, `1.e5`).
//! - `erl_scan` token accessors: `category/1`, `symbol/1`, `location/1`,
//!   `text/1`, `end_location/1`.
//! - `erl_parse:parse_exprs/1`: operator precedence + associativity (the
//!   classic fiddly area -- `1 + 2 * 3`, `andalso`/`orelse`, unary minus,
//!   right-assoc `=` and `!`, `--`/`++`, non-assoc `==`), and the AST node
//!   shapes for matches, cons, maps, records, binaries, comprehensions, and
//!   funs. Plus the `{error, _}` tuple on a syntax error.
//! - `erl_parse:parse_term/1`, `abstract/1`, `normalise/1` round-trips.
//! - `erl_pp:expr/1` pretty-printed output text (canonical for simple forms).
//! - `erl_anno:new/1`, `line/1`, `column/1`, `location/1`, `is_anno/1`,
//!   `to_term/1`.
//!
//! Each case is `(expr, expected)` where `expr` is the body of a zero-arity
//! Erlang fun spliced into the generated escript verbatim, and `expected` is
//! the OTP-29.0.1-pinned `~0tp` render of that fun's result. The `~0tp`
//! (unlimited line width) keeps every result on one line so the pinned strings
//! stay readable. The test runs OTP live as a sanity gate (so a baseline shift
//! fails loudly) and then asserts DREAM matches OTP.
//!
//! The 2026-06-18 differential sweep that authored this battery found ZERO
//! divergences across this surface -- the scan/parse/pp/anno backbone and the
//! BIF primitives underneath it are fully BEAM-compatible at OTP 29.0.1. This
//! test locks that in against regression.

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

/// One differential case: the body of a zero-arity Erlang fun (spliced
/// verbatim into the escript) and the OTP-29.0.1-pinned `~0tp` render of its
/// result.
struct Case {
    expr: &'static str,
    expected: &'static str,
}

const fn c(expr: &'static str, expected: &'static str) -> Case {
    Case { expr, expected }
}

/// The battery. `expr` is an Erlang expression returning the value to render;
/// `expected` is the pinned OTP 29.0.1 `~0tp` output for that value. The `\\`
/// in the Rust string is one backslash reaching the escript source.
#[rustfmt::skip]
const CASES: &[Case] = &[
    // --- erl_scan: tokens, bases, separators, char/float/string literals ---
    c(r#"erl_scan:string("1 + 2 * 3.")"#,
      "{ok,[{integer,1,1},{'+',1},{integer,1,2},{'*',1},{integer,1,3},{dot,1}],1}"),
    c(r#"erl_scan:string("16#FF.")"#, "{ok,[{integer,1,255},{dot,1}],1}"),
    c(r#"erl_scan:string("2#101.")"#, "{ok,[{integer,1,5},{dot,1}],1}"),
    c(r#"erl_scan:string("$\\n.")"#, "{ok,[{char,1,10},{dot,1}],1}"),
    c(r#"erl_scan:string("$\\^A.")"#, "{ok,[{char,1,1},{dot,1}],1}"),
    c(r#"erl_scan:string("$\\x{1F600}.")"#, "{ok,[{char,1,128512},{dot,1}],1}"),
    c(r#"erl_scan:string("$\\101.")"#, "{ok,[{char,1,65},{dot,1}],1}"),
    c(r#"erl_scan:string("1.0e10.")"#, "{ok,[{float,1,1.0e10},{dot,1}],1}"),
    c(r#"erl_scan:string("1.0E-5.")"#, "{ok,[{float,1,1.0e-5},{dot,1}],1}"),
    // `.5` is NOT a float: the dot is a standalone token, `5` an integer.
    c(r#"erl_scan:string(".5.")"#, "{ok,[{'.',1},{integer,1,5},{dot,1}],1}"),
    c(r#"erl_scan:string("\"\\t\\n\\\\\\\".\"")"#, r#"{ok,[{string,1,"\t\n\\\"."}],1}"#),
    c(r#"erl_scan:string("'a b'.")"#, "{ok,[{atom,1,'a b'},{dot,1}],1}"),
    c(r#"erl_scan:string("'\\101'.")"#, "{ok,[{atom,1,'A'},{dot,1}],1}"),
    c(r#"erl_scan:string("1_000_000.")"#, "{ok,[{integer,1,1000000},{dot,1}],1}"),
    c(r#"erl_scan:string("16#1_000.")"#, "{ok,[{integer,1,4096},{dot,1}],1}"),
    c(r#"erl_scan:string("36#ZZ.")"#, "{ok,[{integer,1,1295},{dot,1}],1}"),
    // column-tracking scan: {Line,Col} anchors carry through every token + end.
    c(r#"erl_scan:string("foo bar.\nbaz.", {1,1})"#,
      "{ok,[{atom,{1,1},foo},{atom,{1,5},bar},{dot,{1,8}},{atom,{2,1},baz},{dot,{2,4}}],{2,5}}"),
    // --- erl_scan: exact error tuple {error, ErrorInfo, EndLocation} ---
    c(r#"erl_scan:string("16#G.")"#, "{error,{1,erl_scan,{illegal,integer}},1}"),
    c(r#"erl_scan:string("\"unterminated.")"#,
      r#"{error,{1,erl_scan,{unterminated,string,"unterminated."}},1}"#),
    c(r#"erl_scan:string("'unterminated.")"#,
      r#"{error,{1,erl_scan,{unterminated,atom,"unterminated."}},1}"#),
    c(r#"erl_scan:string("1e.")"#, "{error,{1,erl_scan,{illegal,integer}},1}"),
    c(r#"erl_scan:string("1.e5.")"#, "{error,{1,erl_scan,{illegal,float}},1}"),
    // --- erl_parse: precedence + associativity ---
    c(r#"pe("1 + 2 * 3.")"#,
      "{ok,[{op,1,'+',{integer,1,1},{op,1,'*',{integer,1,2},{integer,1,3}}}]}"),
    c(r#"pe("a andalso b orelse c.")"#,
      "{ok,[{op,1,'orelse',{op,1,'andalso',{atom,1,a},{atom,1,b}},{atom,1,c}}]}"),
    c(r#"pe("-1 + 2.")"#, "{ok,[{op,1,'+',{op,1,'-',{integer,1,1}},{integer,1,2}}]}"),
    c(r#"pe("X = Y = Z.")"#,
      "{ok,[{match,1,{var,1,'X'},{match,1,{var,1,'Y'},{var,1,'Z'}}}]}"),
    c(r#"pe("catch X + 1.")"#,
      "{ok,[{'catch',1,{op,1,'+',{var,1,'X'},{integer,1,1}}}]}"),
    c(r#"pe("1 - 2 - 3.")"#,
      "{ok,[{op,1,'-',{op,1,'-',{integer,1,1},{integer,1,2}},{integer,1,3}}]}"),
    c(r#"pe("2 bsl 3 + 1.")"#,
      "{ok,[{op,1,'+',{op,1,'bsl',{integer,1,2},{integer,1,3}},{integer,1,1}}]}"),
    c(r#"pe("not A and B.")"#,
      "{ok,[{op,1,'and',{op,1,'not',{var,1,'A'}},{var,1,'B'}}]}"),
    c(r#"pe("A ! B ! C.")"#,
      "{ok,[{op,1,'!',{var,1,'A'},{op,1,'!',{var,1,'B'},{var,1,'C'}}}]}"),
    c(r#"pe("X--Y.")"#, "{ok,[{op,1,'--',{var,1,'X'},{var,1,'Y'}}]}"),
    c(r#"pe("X ++ Y ++ Z.")"#,
      "{ok,[{op,1,'++',{var,1,'X'},{op,1,'++',{var,1,'Y'},{var,1,'Z'}}}]}"),
    // `==` is non-associative: `a =:= b == c` is a syntax error in OTP.
    c(r#"pe("a =:= b == c.")"#,
      r#"{error,{1,erl_parse,["syntax error before: ","'=='"]}}"#),
    // --- erl_parse: AST node shapes ---
    c(r#"pe("[H|T] = L.")"#,
      "{ok,[{match,1,{cons,1,{var,1,'H'},{var,1,'T'}},{var,1,'L'}}]}"),
    c(r##"pe("#{a => 1, b := 2}.")"##,
      "{ok,[{map,1,[{map_field_assoc,1,{atom,1,a},{integer,1,1}},{map_field_exact,1,{atom,1,b},{integer,1,2}}]}]}"),
    c(r##"pe("#rec{a = 1}.")"##,
      "{ok,[{record,1,rec,[{record_field,1,{atom,1,a},{integer,1,1}}]}]}"),
    c(r#"pe("<<1, 2:8, X/binary>>.")"#,
      "{ok,[{bin,1,[{bin_element,1,{integer,1,1},default,default},{bin_element,1,{integer,1,2},{integer,1,8},default},{bin_element,1,{var,1,'X'},default,[binary]}]}]}"),
    c(r#"pe("[X || X <- L, X > 0].")"#,
      "{ok,[{lc,1,{var,1,'X'},[{generate,1,{var,1,'X'},{var,1,'L'}},{op,1,'>',{var,1,'X'},{integer,1,0}}]}]}"),
    c(r#"pe("fun(X) -> X + 1 end.")"#,
      "{ok,[{'fun',1,{clauses,[{clause,1,[{var,1,'X'}],[],[{op,1,'+',{var,1,'X'},{integer,1,1}}]}]}}]}"),
    c(r#"pe("fun foo/1.")"#, "{ok,[{'fun',1,{function,foo,1}}]}"),
    // --- erl_parse: exact syntax-error tuple ---
    c(r#"pe("1 +.")"#, r#"{error,{1,erl_parse,["syntax error before: ","'.'"]}}"#),
    c(r#"pe("case X of end.")"#, r#"{error,{1,erl_parse,["syntax error before: ","'end'"]}}"#),
    // --- erl_parse: parse_term + abstract / normalise round-trips ---
    c(r#"begin {ok,T,_}=erl_scan:string("{1, [2, 3], <<\"abc\">>}."), erl_parse:parse_term(T) end"#,
      r#"{ok,{1,[2,3],<<"abc">>}}"#),
    c(r#"begin A=erl_parse:abstract([1,2,3]), {A, erl_parse:normalise(A)} end"#,
      "{{string,0,[1,2,3]},[1,2,3]}"),
    c(r##"begin A=erl_parse:abstract(#{x=>1}), {A, erl_parse:normalise(A)} end"##,
      "{{map,0,[{map_field_assoc,0,{atom,0,x},{integer,0,1}}]},#{x => 1}}"),
    // --- erl_pp: pretty-printed text (canonical for simple forms) ---
    c(r#"pp("1 + 2 * 3.")"#, r#""1 + 2 * 3""#),
    c(r#"pp("case X of 1 -> a; _ -> b end.")"#,
      r#""case X of\n    1 ->\n        a;\n    _ ->\n        b\nend""#),
    c(r##"pp("#{a => 1, b => 2}.")"##, r##""#{a => 1, b => 2}""##),
    // --- erl_anno: annotation surface ---
    c(r#"begin A=erl_anno:new({5,9}), {erl_anno:line(A), erl_anno:column(A), erl_anno:location(A), erl_anno:is_anno(A), erl_anno:to_term(A)} end"#,
      "{5,9,{5,9},true,{5,9}}"),
    c(r#"begin A=erl_anno:new(42), {erl_anno:location(A), erl_anno:column(A)} end"#,
      "{42,undefined}"),
    // --- erl_scan: token accessors ---
    c(r#"begin {ok,[T1,T2,T3|_],_}=erl_scan:string("foo + 42", {1,1}, [text]), {erl_scan:category(T1), erl_scan:symbol(T2), erl_scan:location(T3), erl_scan:text(T1), erl_scan:end_location(T1)} end"#,
      r#"{atom,'+',{1,7},"foo",{1,4}}"#),
];

/// Build an escript that evaluates every case's `expr` and prints one
/// `Idx|Body` line per case, where `Body` is the `~0tp` render of the result
/// (unlimited width -> one line) or `{caught, Class, Reason}` if it raised.
/// `pe/1` parses an expr-string; `pp/1` pretty-prints it back to text.
fn build_battery_escript() -> String {
    let mut body = String::from("#!/usr/bin/env escript\n%%! -noshell\nmain(_) ->\n");
    for (i, case) in CASES.iter().enumerate() {
        body.push_str(&format!("    run({i}, fun() -> {} end),\n", case.expr));
    }
    body.push_str("    halt(0).\n");
    body.push_str(
        "run(I, F) ->\n\
         \x20   R = try F() of V -> V catch C:E -> {caught, C, E} end,\n\
         \x20   io:format(\"~b|~0tp~n\", [I, R]).\n\
         pe(S) -> {ok,T,_}=erl_scan:string(S), erl_parse:parse_exprs(T).\n\
         pp(S) ->\n\
         \x20   {ok,T,_}=erl_scan:string(S),\n\
         \x20   {ok,E}=erl_parse:parse_exprs(T),\n\
         \x20   lists:flatten([erl_pp:expr(X) || X <- E]).\n",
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
        "dream-erl-scan-parse-pp-{}-{nanos}.escript",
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

/// Run `escript script` under the given binary, returning the `Idx|Body`
/// result lines. `prefix_args` lets the dream binary take the `escript`
/// subcommand. Only leading-digit `idx|...` lines are kept (escript's own
/// compile warnings start with `%`, never a digit).
fn run_battery(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let out = cmd.output().expect("spawn escript battery");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|')
                .is_some_and(|(idx, _)| !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|l| l.to_string())
        .collect()
}

/// The expected `Idx|Body` line for a case.
fn expected_line(i: usize) -> String {
    format!("{i}|{}", CASES[i].expected)
}

/// Every scan / parse / pp / anno case renders identically on DREAM
/// (`dream escript`, the real bytecode + BIF path) and OTP 29.0.1 (`escript`).
/// This locks in the source-tooling backbone against regression: token
/// annotations, scan/parse error-tuple locations, operator precedence in the
/// AST, char/float/integer literal scanning, and the pretty-printer output.
#[test]
fn dream_erl_scan_parse_pp_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_erl_scan_parse_pp_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_escript(&build_battery_escript());
    let want: Vec<String> = (0..CASES.len()).map(expected_line).collect();

    // Sanity gate: OTP 29.0.1 must produce the pinned baseline. A failure here
    // means the pinned oracle drifted (deliberate OTP bump) and the `expected`
    // constants need regenerating -- never silently re-pin.
    let otp_lines = run_battery(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    assert_eq!(
        otp_lines, want,
        "sanity: OTP 29.0.1 erl_scan/erl_parse/erl_pp/erl_anno baseline drifted \
         from the pinned expected strings"
    );

    // The contract: DREAM matches OTP byte-for-byte across the whole battery.
    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM erl_scan/erl_parse/erl_pp/erl_anno diverged from OTP 29.0.1"
    );
}
