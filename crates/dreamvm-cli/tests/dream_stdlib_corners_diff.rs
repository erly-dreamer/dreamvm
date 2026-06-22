//! Differential sweep of stdlib edge cases discovered in the 2026-06-22 sweep.
//!
//! Surfaces covered:
//!
//! - `re:run/3` with `{capture, named, Type}`: OTP raises `badarg` for the
//!   atom `named` as a capture spec (no such spec in PCRE2/OTP); DREAM was
//!   silently treating it as `all`.
//!
//! - `lists:sort/2` with a non-function comparator and a 2+-element list:
//!   OTP pure-Erlang's third clause `[X, Y | T]` has NO `is_function` guard;
//!   the runtime attempts the call and raises `{badfun, Fun}`. DREAM's native
//!   HO BIF was raising `function_clause` uniformly.
//!   Empty-list and single-element clauses in OTP DO have `is_function(Fun,2)`
//!   guards, so those raise `function_clause` -- that path was already correct.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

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

fn write_escript(tag: &str, body: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "dream-stdlib-corners-{tag}-{}-{stamp}.escript",
        std::process::id()
    ));
    std::fs::write(&path, body).expect("write escript");
    path
}

fn run_escript(bin: &Path, prefix: &[&str], script: &Path, otp_root: &Path) -> String {
    use std::process::Stdio;
    let mut cmd = Command::new(bin);
    cmd.args(prefix)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = cmd.output().expect("spawn escript");
    // Keep only tag=value lines (lines containing '=')
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains('='))
        .map(|l| format!("{l}\n"))
        .collect()
}

// ---------------------------------------------------------------------------
// re:run/3 {capture, named, Type} must raise badarg
// ---------------------------------------------------------------------------

/// `re:run/3` with `{capture, named, list}` must raise `badarg`.
///
/// OTP 29.0.1 source: `erl_bif_re.c` `build_capture` -- the recognised atoms
/// for the capture spec position of `{capture, ATOM}` are `all`, `first`,
/// `none`, `all_but_first`, `all_names`. Any other atom (including `named`,
/// which is not a valid PCRE2 term) raises `badarg`.
///
/// Pre-fix DREAM: the `_ => CaptureSpec::All` fallthrough in `parse_capture_spec`
/// silently mapped `named` to `All`, producing a successful match instead of
/// `badarg`.
#[test]
fn re_run_named_capture_spec_raises_badarg() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let body = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    {ok, MP} = re:compile("(?P<first>\\w+)\\s+(?P<second>\\w+)"),
    Bg = fun(F) -> try F() catch error:Error -> {error, Error} end end,
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,
    %% {capture, named, list}: named is NOT a valid capture-spec atom
    Pr("named_list", Bg(fun() -> re:run("hello world", MP, [{capture, named, list}]) end)),
    Pr("named_binary", Bg(fun() -> re:run("hello world", MP, [{capture, named, binary}]) end)),
    Pr("named_index", Bg(fun() -> re:run("hello world", MP, [{capture, named, index}]) end)),
    %% Contrast: valid atoms must still work
    Pr("all_names_ok", element(1, re:run("hello world", MP, [{capture, all_names, list}]))),
    Pr("all_ok", element(1, re:run("hello world", MP, [{capture, all, list}]))),
    halt(0).
"#;
    let script = write_escript("re-named", body);
    let wall = Duration::from_secs(60);
    // Run OTP as oracle.
    let otp_out = run_escript(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    let dream_out = run_escript(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert!(!otp_out.is_empty(), "OTP produced no output; wall={wall:?}");
    assert_eq!(
        dream_out, otp_out,
        "DREAM re:run diverged from OTP 29.0.1 on {{capture, named, ...}}\n\
         --- OTP ---\n{otp_out}\n--- DREAM ---\n{dream_out}"
    );
}

// ---------------------------------------------------------------------------
// lists:sort/2 badfun semantics
// ---------------------------------------------------------------------------

/// `lists:sort/2` raises `{{badfun, Fun}}` (not `function_clause`) when given a
/// non-function comparator and a list of 2+ elements.
///
/// OTP 29.0.1 source: `lib/stdlib/src/lists.erl` -- the third head clause
/// `sort(Fun, [X, Y | T])` has NO `is_function(Fun, 2)` guard. The BEAM runtime
/// attempts `Fun(X, Y)` and raises `{badfun, Fun}` when `Fun` is not callable.
///
/// The zero-element and single-element head clauses DO have `is_function(Fun, 2)`
/// guards, so those paths raise `function_clause` (and DREAM was already correct
/// for those).
///
/// Pre-fix DREAM: `lists_sort_2_ho` checked `is_fun_arity(fun, 2)` at the top
/// and raised `function_clause` uniformly. For the 2+-element path it should
/// instead raise `{badfun, Fun}`.
#[test]
fn lists_sort2_badfun_on_non_function() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let body = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    Pr = fun(Tag, V) -> io:format("~s=~0tp~n", [Tag, V]) end,
    Bg = fun(F) -> try F() catch error:Error -> {error, Error} end end,
    %% 2-element list: OTP raises {badfun, not_fun}
    Pr("sort2_atom_badfun",  Bg(fun() -> lists:sort(not_fun,    [1, 2]) end)),
    Pr("sort2_int_badfun",   Bg(fun() -> lists:sort(42,         [1, 2]) end)),
    Pr("sort2_tuple_badfun", Bg(fun() -> lists:sort({a, b},     [1, 2]) end)),
    Pr("sort2_bin_badfun",   Bg(fun() -> lists:sort(<<"nope">>, [1, 2]) end)),
    %% 3-element list: same badfun
    Pr("sort2_three_badfun", Bg(fun() -> lists:sort(not_fun, [1, 2, 3]) end)),
    %% Empty list: OTP raises function_clause (is_function guard fires)
    Pr("sort2_empty_fc",     Bg(fun() -> lists:sort(not_fun, []) end)),
    %% Single-element list: OTP raises function_clause
    Pr("sort2_single_fc",    Bg(fun() -> lists:sort(not_fun, [1]) end)),
    halt(0).
"#;
    let script = write_escript("sort2-badfun", body);
    let otp_out = run_escript(&otp_bin(&otp_root, "escript"), &[], &script, &otp_root);
    let dream_out = run_escript(&dream_bin(), &["escript"], &script, &otp_root);
    let _ = std::fs::remove_file(&script);
    assert!(!otp_out.is_empty(), "OTP produced no output; check escript");
    assert_eq!(
        dream_out, otp_out,
        "DREAM lists:sort/2 diverged from OTP 29.0.1 on non-function comparator\n\
         --- OTP ---\n{otp_out}\n--- DREAM ---\n{dream_out}"
    );
}
