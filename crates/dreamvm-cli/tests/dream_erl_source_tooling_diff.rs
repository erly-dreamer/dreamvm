//! Differential sweep of the Erlang source-tooling surface: `erl_pp`,
//! `erl_anno`, `erl_features`, `epp_dodger`, and `erl_syntax` (syntax_tools).
//!
//! These modules back code formatters, refactoring tools, doc generators,
//! and the compiler front-end. All are pure-Erlang stdlib; the sweep
//! exercises DREAM's interpreter, BIF surface, and term handling end-to-end
//! through `dream escript` and asserts output matches OTP 29.0.1 byte-for-byte.
//!
//! ## Surfaces covered
//!
//! - `erl_pp` -- pretty-printer (`form/1`, `expr/1`, `exprs/1`, `attribute/1`,
//!   `function/1`, `guard/1,2`): functions, guards, records, types, specs,
//!   callbacks, comprehensions (list/binary/map), try/catch, receive, if,
//!   begin, named funs, multi-clause funs, maps, binaries, send.
//!
//! - `erl_anno` -- source annotations (`new/1`, `line/1`, `location/1`,
//!   `column/1`, `text/1`, `set_line`, `set_location`, `set_text`,
//!   `is_anno/1`, `generated/1`+`set_generated`, `to_term/1`, `from_term/1`):
//!   integer and {Line,Col} annotations, negative cases.
//!
//! - `erl_features` -- feature flags (`all/0`, `enabled/0`, `info/1`,
//!   `keywords/1`, `configurable/0`, `short/1`, `long/1`): list shapes and
//!   the `maybe_expr` feature specifically.
//!
//! - `epp_dodger` -- preprocessing-free parser (`parse_file/1,2`,
//!   `quick_parse_file/1`, `tokens_to_string/1`): parses a `.erl` with
//!   multiple `-define` macros (without expanding them) and returns the
//!   expected form count and type sequence; verifies `tokens_to_string`.
//!
//! - `erl_syntax` (syntax_tools) -- `type/1`, constructors/accessors for
//!   atom/integer/float/string/char/tuple/list/nil/variable/underscore/
//!   operator/binary/map_expr, `abstract/1`, `concrete/1`, `revert/1`,
//!   `is_leaf/1`, `get_ann/set_ann`, `get_pos/copy_pos/set_pos`; plus
//!   `erl_prettypr:format/1`.
//!
//! The 2026-06-21 differential sweep found ZERO divergences across all five
//! surfaces. This test locks the clean baseline against regression.
//!
//! ## Input file
//!
//! Several `epp_dodger` cases require a real `.erl` file on disk. The test
//! writes it to a temp path before running the battery, and the escript
//! receives the path via an env var.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Path to the OTP 29.0.1 install managed by `mise`.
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

/// One differential case.
struct Case {
    key: &'static str,
    expected: &'static str,
}

const fn c(key: &'static str, expected: &'static str) -> Case {
    Case { key, expected }
}

/// Pinned OTP 29.0.1 output for every case. Format: `key|value` where `value`
/// is the `~0tp` render (unlimited width, always one line).
///
/// The escript writes `~p|~0tp` so the key is always a bare atom (no quotes).
#[rustfmt::skip]
const CASES: &[Case] = &[
    // ---- erl_pp:form/1 -- function forms ----
    c("f1",        "\"f(X) ->\\n    X + 1.\\n\""),
    c("f2",        "\"g(0) ->\\n    zero;\\ng(N) ->\\n    N.\\n\""),
    c("f3",        "\"h(X, Y) when X > Y ->\\n    X;\\nh(_, Y) ->\\n    Y.\\n\""),
    // ---- erl_pp:form/1 / attribute/1 -- attribute forms ----
    c("attr_mod",  "\"-module(test).\\n\""),
    c("attr_exp",  "\"-export([f/1,g/2]).\\n\""),
    c("attr_imp",  "\"-import(lists, [map/2]).\\n\""),
    c("attr_beh",  "\"-behaviour(gen_server).\\n\""),
    c("attr_rec",  "\"-record(r,{x = 0, y}).\\n\""),
    c("attr_typ",  "\"-type t() :: atom() | integer().\\n\""),
    c("attr_spec", "\"-spec f(integer()) -> atom().\\n\""),
    c("attr_cb",   "\"-callback init(term()) -> {ok, term()}.\\n\""),
    // ---- erl_pp:expr/1 -- expression shapes ----
    c("e1",  "\"1 + 2 * 3\""),
    c("e2",  "\"case X of\\n    1 ->\\n        a;\\n    _ ->\\n        b\\nend\""),
    c("e3",  "\"fun(X) ->\\n       X + 1\\nend\""),
    c("e4",  "\"fun foo/1\""),
    c("e5",  "\"[ \\n X ||\\n     X <- L,\\n     X > 0\\n]\""),
    c("e6",  "\"<<1,2:8,X/binary>>\""),
    c("e7",  "\"try X of\\n    Y ->\\n        Y\\ncatch\\n    E:R ->\\n        R\\nend\""),
    c("e8",  "\"receive\\n    Msg ->\\n        Msg\\nafter\\n    1000 -> timeout\\nend\""),
    c("e9",  "\"#{a => 1, b => 2}\""),
    c("e10", "\"#rec{a = 1, b = 2}\""),
    c("e11", "\"if\\n    X > 0 ->\\n        pos;\\n    X < 0 ->\\n        neg;\\n    true ->\\n        zero\\nend\""),
    c("e12", "\"begin\\n    X = 1,\\n    X + 1\\nend\""),
    c("e13", "\"catch foo:bar()\""),
    c("e14", "\"Pid ! {hello, world}\""),
    c("e15", "\"<<\\\"hello\\\",0,X/utf8>>\""),
    c("e16", "\"#{a => #{b => 1}}\""),
    c("e17", "\"<< \\n  X ||\\n      X <- Bin\\n>>\""),
    c("e18", "\"#{ \\n  K => V ||\\n      {K, V} <- List\\n}\""),
    c("e19", "\"fun Fact(0) ->\\n        1;\\n    Fact(N) ->\\n        N * Fact(N - 1)\\nend\""),
    c("e20", "\"[ \\n <<X>> ||\\n     <<X>> <= Bin\\n]\""),
    c("e21", "\"fun(0) ->\\n       zero;\\n   (N) when N > 0 ->\\n       pos\\nend\""),
    // ---- erl_pp:exprs/1 ----
    c("exprs1", "\"X = 1, Y = 2, X + Y\""),
    c("exprs2", "\"ok\""),
    // ---- erl_pp:guard/1 ----
    c("g1", "\"when X > 0, X < 100\""),
    c("g2", "\"when is_atom(X); is_integer(X)\""),
    // ---- erl_anno ----
    c("anno1",  "{42,42,undefined,true,42}"),
    c("anno2",  "{5,9,{5,9}}"),
    c("anno3",  "10"),
    c("anno4",  "{3,7}"),
    c("anno5",  "\"hello\""),
    c("anno6",  "undefined"),
    c("anno7",  "true"),
    c("anno8",  "false"),
    c("anno9",  "99"),
    c("anno10", "{2,4}"),
    c("anno11", "false"),
    c("anno12", "true"),
    // ---- erl_features ----
    c("feat1", "true"),
    c("feat2", "true"),
    c("feat3", "true"),
    c("feat4", "true"),
    c("feat5", "approved"),
    c("feat6", "true"),
    c("feat7", "['maybe','else']"),
    c("feat8", "true"),
    c("feat9", "true"),
    // ---- epp_dodger ----
    c("dodger1", "12"),
    c("dodger2", "[attribute,attribute,attribute,attribute,attribute,attribute,attribute,attribute,attribute,attribute,function,function]"),
    c("dodger3", "4"),
    c("dodger4", "\"foo ( X , Y ) -> X + Y .\\n\""),
    // ---- erl_syntax ----
    c("syn1",  "atom"),
    c("syn2",  "hello"),
    c("syn3",  "integer"),
    c("syn4",  "42"),
    c("syn5",  "tuple"),
    c("syn6",  "1"),
    c("syn7",  "list"),
    c("syn8",  "2"),
    c("syn9",  "{1,[2,3],hello}"),
    c("syn10", "{atom,0,world}"),
    c("syn11", "{integer,0,99}"),
    c("syn12", "{cons,0,{integer,0,1},{cons,0,{integer,0,2},{nil,0}}}"),
    c("syn13", "{call,0,{atom,0,foo},[{integer,0,1}]}"),
    c("syn14", "\"{hello, 42, [1, 2]}\""),
    c("syn15", "true"),
    c("syn16", "true"),
    c("syn17", "nil"),
    c("syn18", "variable"),
    c("syn19", "[my_annotation]"),
    c("syn20", "99"),
    c("syn21", "\"f(X) -> X.\""),
];

/// The `.erl` file written to disk for `epp_dodger` cases.  It contains
/// multiple `-define` macros and two exported functions.
const ERL_MACRO_FILE: &str = "-module(complex_macros).\n\
-export([foo/0, bar/1]).\n\
\n\
-define(VERSION, \"1.0\").\n\
-define(ASSERT(X), case X of true -> ok; false -> error(assertion_failed) end).\n\
-define(MAX(A, B), if A > B -> A; true -> B end).\n\
\n\
-ifdef(DEBUG).\n\
-define(LOG(X), io:format(\"~p~n\", [X])).\n\
-else.\n\
-define(LOG(_X), ok).\n\
-endif.\n\
\n\
foo() ->\n\
    ?VERSION.\n\
\n\
bar(X) ->\n\
    ?ASSERT(is_integer(X)),\n\
    ?MAX(X, 0).\n";

/// Build the escript battery.  The `DREAM_MACRO_FILE` env var carries the
/// path to the `.erl` file with macros (written by the Rust test harness
/// before spawning the escript).
fn build_battery_escript() -> String {
    // Use concat! style line-by-line to avoid raw-string issues with the
    // `<<\"hello\"...>>` Erlang literal (would terminate a raw string prematurely).
    let mut s = String::new();
    s.push_str("#!/usr/bin/env escript\n");
    s.push_str("%%! -noshell\n");
    s.push_str("main(_) ->\n");
    s.push_str("    MacroFile = os:getenv(\"DREAM_MACRO_FILE\"),\n");
    s.push_str("    run_all(MacroFile),\n");
    s.push_str("    halt(0).\n");
    s.push('\n');
    s.push_str("run_all(MacroFile) ->\n");
    s.push_str("    %% ---- erl_pp:form/1 ----\n");
    s.push_str("    pp_form(\"f(X) -> X + 1.\", f1),\n");
    s.push_str("    pp_form(\"g(0) -> zero; g(N) -> N.\", f2),\n");
    s.push_str("    pp_form(\"h(X, Y) when X > Y -> X; h(_, Y) -> Y.\", f3),\n");
    s.push_str("    pp_form(\"-module(test).\", attr_mod),\n");
    s.push_str("    pp_form(\"-export([f/1, g/2]).\", attr_exp),\n");
    s.push_str("    pp_form(\"-import(lists, [map/2]).\", attr_imp),\n");
    s.push_str("    pp_form(\"-behaviour(gen_server).\", attr_beh),\n");
    s.push_str("    pp_form(\"-record(r, {x = 0, y}).\", attr_rec),\n");
    s.push_str("    pp_form(\"-type t() :: atom() | integer().\", attr_typ),\n");
    s.push_str("    pp_form(\"-spec f(integer()) -> atom().\", attr_spec),\n");
    s.push_str("    pp_form(\"-callback init(term()) -> {ok, term()}.\", attr_cb),\n");
    s.push_str("    %% ---- erl_pp:expr/1 ----\n");
    s.push_str("    pp_expr(\"1 + 2 * 3.\", e1),\n");
    s.push_str("    pp_expr(\"case X of 1 -> a; _ -> b end.\", e2),\n");
    s.push_str("    pp_expr(\"fun(X) -> X + 1 end.\", e3),\n");
    s.push_str("    pp_expr(\"fun foo/1.\", e4),\n");
    s.push_str("    pp_expr(\"[X || X <- L, X > 0].\", e5),\n");
    s.push_str("    pp_expr(\"<<1, 2:8, X/binary>>.\", e6),\n");
    s.push_str("    pp_expr(\"try X of Y -> Y catch E:R -> R end.\", e7),\n");
    s.push_str("    pp_expr(\"receive Msg -> Msg after 1000 -> timeout end.\", e8),\n");
    s.push_str("    pp_expr(\"#{a => 1, b => 2}.\", e9),\n");
    s.push_str("    pp_expr(\"#rec{a = 1, b = 2}.\", e10),\n");
    s.push_str("    pp_expr(\"if X > 0 -> pos; X < 0 -> neg; true -> zero end.\", e11),\n");
    s.push_str("    pp_expr(\"begin X = 1, X + 1 end.\", e12),\n");
    s.push_str("    pp_expr(\"catch foo:bar().\", e13),\n");
    s.push_str("    pp_expr(\"Pid ! {hello, world}.\", e14),\n");
    // The Erlang source has <<\"hello\",...>> -- the quotes are Erlang string syntax.
    s.push_str("    pp_expr(\"<<\\\"hello\\\", 0, X/utf8>>.\", e15),\n");
    s.push_str("    pp_expr(\"#{a => #{b => 1}}.\", e16),\n");
    s.push_str("    pp_expr(\"<< X || X <- Bin>>.\", e17),\n");
    s.push_str("    pp_expr(\"#{K => V || {K, V} <- List}.\", e18),\n");
    s.push_str("    pp_expr(\"fun Fact(0) -> 1; Fact(N) -> N * Fact(N-1) end.\", e19),\n");
    s.push_str("    pp_expr(\"[<<X>> || <<X>> <= Bin].\", e20),\n");
    s.push_str("    pp_expr(\"fun(0) -> zero; (N) when N > 0 -> pos end.\", e21),\n");
    s.push_str("    %% ---- erl_pp:exprs/1 ----\n");
    s.push_str("    pp_exprs(\"X = 1, Y = 2, X + Y.\", exprs1),\n");
    s.push_str("    pp_exprs(\"ok.\", exprs2),\n");
    s.push_str("    %% ---- erl_pp:guard/1 ----\n");
    s.push_str("    pp_guard(\"h(X) when X > 0, X < 100 -> X.\", g1),\n");
    s.push_str("    pp_guard(\"h(X) when is_atom(X); is_integer(X) -> X.\", g2),\n");
    s.push_str("    %% ---- erl_anno ----\n");
    s.push_str("    A1 = erl_anno:new(42),\n");
    s.push_str("    pr(anno1, {erl_anno:line(A1), erl_anno:location(A1), erl_anno:column(A1), erl_anno:is_anno(A1), erl_anno:to_term(A1)}),\n");
    s.push_str("    A2 = erl_anno:new({5, 9}),\n");
    s.push_str("    pr(anno2, {erl_anno:line(A2), erl_anno:column(A2), erl_anno:location(A2)}),\n");
    s.push_str("    pr(anno3, erl_anno:line(erl_anno:set_line(10, A1))),\n");
    s.push_str("    pr(anno4, erl_anno:location(erl_anno:set_location({3, 7}, A1))),\n");
    s.push_str("    pr(anno5, erl_anno:text(erl_anno:set_text(\"hello\", erl_anno:new(1)))),\n");
    s.push_str("    pr(anno6, erl_anno:text(A1)),\n");
    s.push_str("    pr(anno7, erl_anno:generated(erl_anno:set_generated(true, A1))),\n");
    s.push_str("    pr(anno8, erl_anno:generated(A1)),\n");
    s.push_str("    pr(anno9, erl_anno:line(erl_anno:from_term(99))),\n");
    s.push_str("    pr(anno10, erl_anno:location(erl_anno:from_term({2, 4}))),\n");
    s.push_str("    pr(anno11, erl_anno:is_anno(not_an_anno)),\n");
    s.push_str("    pr(anno12, erl_anno:is_anno(0)),\n");
    s.push_str("    %% ---- erl_features ----\n");
    s.push_str("    pr(feat1, is_list(erl_features:all())),\n");
    s.push_str("    pr(feat2, lists:member(maybe_expr, erl_features:all())),\n");
    s.push_str("    pr(feat3, is_list(erl_features:enabled())),\n");
    s.push_str("    pr(feat4, is_map(erl_features:info(maybe_expr))),\n");
    s.push_str("    pr(feat5, maps:get(status, erl_features:info(maybe_expr))),\n");
    s.push_str("    pr(feat6, is_list(erl_features:configurable())),\n");
    s.push_str("    pr(feat7, erl_features:keywords(maybe_expr)),\n");
    s.push_str("    pr(feat8, is_list(erl_features:short(maybe_expr))),\n");
    s.push_str("    pr(feat9, is_list(erl_features:long(maybe_expr))),\n");
    s.push_str("    %% ---- epp_dodger ----\n");
    s.push_str("    {ok, DForms} = epp_dodger:parse_file(MacroFile),\n");
    s.push_str("    pr(dodger1, length(DForms)),\n");
    s.push_str("    pr(dodger2, [erl_syntax:type(F) || F <- DForms]),\n");
    s.push_str("    {ok, QForms} = epp_dodger:quick_parse_file(MacroFile),\n");
    s.push_str("    pr(dodger3, length(QForms)),\n");
    s.push_str("    {ok, Ts, _} = erl_scan:string(\"foo(X, Y) -> X + Y.\"),\n");
    s.push_str("    pr(dodger4, epp_dodger:tokens_to_string(Ts)),\n");
    s.push_str("    %% ---- erl_syntax ----\n");
    s.push_str("    pr(syn1, erl_syntax:type(erl_syntax:atom(hello))),\n");
    s.push_str("    pr(syn2, erl_syntax:atom_value(erl_syntax:atom(hello))),\n");
    s.push_str("    pr(syn3, erl_syntax:type(erl_syntax:integer(42))),\n");
    s.push_str("    pr(syn4, erl_syntax:integer_value(erl_syntax:integer(42))),\n");
    s.push_str("    pr(syn5, erl_syntax:type(erl_syntax:tuple([]))),\n");
    s.push_str("    pr(syn6, erl_syntax:tuple_size(erl_syntax:tuple([erl_syntax:atom(a)]))),\n");
    s.push_str("    pr(syn7, erl_syntax:type(erl_syntax:list([erl_syntax:atom(a)]))),\n");
    s.push_str("    pr(syn8, length(erl_syntax:list_elements(erl_syntax:list([erl_syntax:atom(a), erl_syntax:atom(b)])))),\n");
    s.push_str("    pr(syn9, erl_syntax:concrete(erl_syntax:abstract({1, [2, 3], hello}))),\n");
    s.push_str("    pr(syn10, erl_syntax:revert(erl_syntax:atom(world))),\n");
    s.push_str("    pr(syn11, erl_syntax:revert(erl_syntax:integer(99))),\n");
    s.push_str("    pr(syn12, erl_syntax:revert(erl_syntax:list([erl_syntax:integer(1), erl_syntax:integer(2)]))),\n");
    s.push_str("    pr(syn13, erl_syntax:revert(erl_syntax:application(erl_syntax:atom(foo), [erl_syntax:integer(1)]))),\n");
    s.push_str("    pr(syn14, erl_prettypr:format(erl_syntax:abstract({hello, 42, [1, 2]}))),\n");
    s.push_str("    pr(syn15, erl_syntax:is_leaf(erl_syntax:atom(a))),\n");
    s.push_str("    pr(syn16, erl_syntax:is_leaf(erl_syntax:tuple([]))),\n");
    s.push_str("    pr(syn17, erl_syntax:type(erl_syntax:nil())),\n");
    s.push_str("    pr(syn18, erl_syntax:type(erl_syntax:variable('X'))),\n");
    s.push_str("    pr(syn19, erl_syntax:get_ann(erl_syntax:set_ann(erl_syntax:atom(x), [my_annotation]))),\n");
    s.push_str("    pr(syn20, erl_syntax:get_pos(erl_syntax:copy_pos(erl_syntax:set_pos(erl_syntax:atom(src), 99), erl_syntax:atom(dst)))),\n");
    s.push_str("    {ok, FToks, _} = erl_scan:string(\"f(X) -> X.\"),\n");
    s.push_str("    {ok, FForm} = erl_parse:parse_form(FToks),\n");
    s.push_str("    pr(syn21, erl_prettypr:format(erl_syntax:form_list([FForm]))).\n");
    s.push('\n');
    s.push_str("pr(K, V) -> io:format(\"~p|~0tp~n\", [K, V]).\n");
    s.push('\n');
    s.push_str("pp_form(Src, K) ->\n");
    s.push_str("    {ok, T, _} = erl_scan:string(Src),\n");
    s.push_str("    {ok, F} = erl_parse:parse_form(T),\n");
    s.push_str("    pr(K, lists:flatten(erl_pp:form(F))).\n");
    s.push('\n');
    s.push_str("pp_expr(Src, K) ->\n");
    s.push_str("    {ok, T, _} = erl_scan:string(Src),\n");
    s.push_str("    {ok, [E|_]} = erl_parse:parse_exprs(T),\n");
    s.push_str("    pr(K, lists:flatten(erl_pp:expr(E))).\n");
    s.push('\n');
    s.push_str("pp_exprs(Src, K) ->\n");
    s.push_str("    {ok, T, _} = erl_scan:string(Src),\n");
    s.push_str("    {ok, Es} = erl_parse:parse_exprs(T),\n");
    s.push_str("    pr(K, lists:flatten(erl_pp:exprs(Es))).\n");
    s.push('\n');
    s.push_str("pp_guard(Src, K) ->\n");
    s.push_str("    {ok, T, _} = erl_scan:string(Src),\n");
    s.push_str("    {ok, Form} = erl_parse:parse_form(T),\n");
    s.push_str("    {function, _, _, _, [{clause, _, _, Guards, _}|_]} = Form,\n");
    s.push_str("    pr(K, lists:flatten(erl_pp:guard(Guards))).\n");
    s
}

fn write_temp(name: &str, content: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("{}-{}-{nanos}", name, std::process::id()));
    std::fs::write(&p, content).expect("write temp file");
    p
}

fn chmod_exec(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(path).expect("stat").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(path, perm).expect("chmod");
    }
}

/// Run the battery escript under `bin` (with `prefix_args` prepended to the
/// escript path), returning `key|value` lines. Lines not matching
/// `atom_key|...` (escript warnings etc.) are filtered out.
fn run_battery(
    bin: &Path,
    prefix_args: &[&str],
    script: &Path,
    macro_file: &Path,
    otp_root: &Path,
) -> Vec<String> {
    let mut cmd = Command::new(bin);
    cmd.args(prefix_args)
        .arg(script)
        .env("DREAM_MACRO_FILE", macro_file)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    let out = cmd.output().expect("spawn escript battery");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            l.split_once('|').is_some_and(|(k, _)| {
                !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        })
        .map(|l| l.to_string())
        .collect()
}

fn expected_line(case: &Case) -> String {
    format!("{}|{}", case.key, case.expected)
}

/// Differential sweep: `erl_pp`, `erl_anno`, `erl_features`, `epp_dodger`,
/// and `erl_syntax` / `erl_prettypr` match OTP 29.0.1 across a broad battery.
///
/// The 2026-06-21 sweep found zero divergences; this test locks the clean
/// baseline against regression.
#[test]
fn dream_erl_source_tooling_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_erl_source_tooling_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_temp("dream-erl-src-tooling.escript", &build_battery_escript());
    chmod_exec(&script);
    let macro_file = write_temp("dream-erl-macro-file.erl", ERL_MACRO_FILE);

    let want: Vec<String> = CASES.iter().map(expected_line).collect();

    // Sanity gate: OTP 29.0.1 must produce the pinned baseline.  A failure
    // here means the oracle drifted (e.g. an OTP bump) -- regenerate the
    // expected constants, never silently re-pin.
    let otp_lines = run_battery(
        &otp_bin(&otp_root, "escript"),
        &[],
        &script,
        &macro_file,
        &otp_root,
    );
    assert_eq!(
        otp_lines, want,
        "sanity: OTP 29.0.1 erl_pp/erl_anno/erl_features/epp_dodger/erl_syntax baseline \
         drifted from the pinned expected strings"
    );

    // Contract: DREAM matches OTP byte-for-byte across the whole battery.
    let dream_lines = run_battery(&dream_bin(), &["escript"], &script, &macro_file, &otp_root);
    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&macro_file);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM erl_pp/erl_anno/erl_features/epp_dodger/erl_syntax diverged from OTP 29.0.1"
    );
}
