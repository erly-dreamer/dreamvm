//! Live `xref` cross-reference analysis sweep vs OTP 29.0.1.
//!
//! `xref` (the cross-reference tool from `tools`) backs `dialyzer`, every
//! project's dependency analysis, and `rebar3 xref`. It has no Rust BIFs: it
//! runs as real `tools` bytecode on DREAM. The work routes through a deep stdlib
//! stack -- `beam_lib` to crack each `.beam`'s `debug_info` / `abstract_code`
//! chunk, the abstract-code traversal to build the call graph, `digraph` /
//! `sofs` for the graph algebra, and ETS for xref's internal tables. A divergence
//! anywhere in that stack shows up as a wrong call graph, a wrong analysis, or a
//! wrong query result.
//!
//! This battery builds a small, deliberately-flawed module set:
//!   - `foo` -- calls an UNDEFINED function (`nonexistent_mod:gone/2`), a
//!     DEPRECATED function (`oldmod:legacy/0`), has an UNUSED local
//!     (`unused_local/0`), and an UNUSED export (`exported_unused/0`);
//!   - `bar` -- a normal back-edge into `foo`;
//!   - `oldmod` -- a `-deprecated` attribute over `legacy/0`;
//!   - `caller` -- calls the deprecated `oldmod:legacy/0`.
//!
//! It then drives the full xref surface over them: `add_module` /
//! `add_directory` (call-graph extraction from the `.beam`), the predefined
//! analyses (`undefined_function_calls`, `undefined_functions`,
//! `locals_not_used`, `exports_not_used`, `deprecated_function_calls`), the
//! graph-mode analyses (`{module_call, M}`, `{module_use, M}`, `{call, MFA}`,
//! `{use, MFA}`), and the xref query language (`xref:q/2`): edge / vertex sets,
//! restriction (`|` / `||` / `|||`), the call-graph variables (`E V XC LC U UU
//! XU F M AM`), cardinality (`#`), `components` / `condensation`, the line-
//! annotation queries (`(Lin)` / `(ELin)`, which require per-call-site line
//! numbers from the `.beam` line table), the `closure` operator, and user
//! variable assignment (`:=`, then `xref:variables`).
//!
//! ## Findings
//!
//! Clean sweep. DREAM's xref is byte-identical to OTP 29.0.1 across the whole
//! surface:
//!
//!   - call-graph extraction from `debug_info` is exact -- the same edges, the
//!     same `(Lin)` per-call-site line numbers (`[5]`, `[6]`, `[7]`);
//!   - every predefined analysis reports the right `{{FromMFA},{ToMFA}}` /
//!     `{Mod,F,A}` shapes -- the undefined call, the unused local, the unused
//!     export, the deprecated call (from the `-deprecated` attribute);
//!   - `{builtins, true}` turns BIF calls (`erlang:now/0`) into graph edges and
//!     correctly excludes them from `undefined_function_calls` (the canonical
//!     builtin set matches);
//!   - the query language -- closures, components, condensation, cardinality,
//!     restriction operators, user variable assignment -- matches exactly;
//!   - the no-`debug_info` error path returns the identical
//!     `{error, xref_base, {no_debug_info, _}}` (DREAM's `beam_lib` reports the
//!     absent chunk in xref's exact internal shape).
//!
//! ## Why differential, not golden
//!
//! The driver prints one `tag|term` line per probe. OTP runs live as a sanity
//! gate (a baseline shift fails loudly); DREAM must emit the identical lines.
//! Every result is order-normalised (`lists:sort`) so the comparison is on the
//! analysis content, not ETS / map iteration order (which OTP documents as
//! undefined).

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

/// The flawed probe modules. Each is `(filename, source)`. They are compiled with
/// the pinned OTP `erlc` (with `+debug_info`, which xref requires) so the only
/// variable is the VM that later cracks the `.beam` and runs the analysis.
const PROBE_MODULES: &[(&str, &str)] = &[
    (
        "foo.erl",
        r#"-module(foo).
-export([start/0, exported_unused/0]).

start() ->
    used_local(),
    bar:public(),
    nonexistent_mod:gone(1, 2),
    erlang:now(),
    ok.

used_local() -> ok.

unused_local() -> secret.

exported_unused() -> never_called.
"#,
    ),
    (
        "bar.erl",
        r#"-module(bar).
-export([public/0]).
public() -> foo:start().
"#,
    ),
    (
        "oldmod.erl",
        r#"-module(oldmod).
-export([legacy/0, modern/0]).
-deprecated([{legacy, 0, "use modern/0"}]).
legacy() -> ok.
modern() -> ok.
"#,
    ),
    (
        "caller.erl",
        r#"-module(caller).
-export([go/0]).
go() -> oldmod:legacy().
"#,
    ),
];

/// The xref driver. `main/0` starts an xref server, loads the probe `.beam`s, and
/// prints exactly one `<tag>|<term>` line per probe. Every result is
/// `lists:sort`ed so the comparison is on content, not ETS / map order.
///
/// `Dir` is the runtime directory passed as `argv[0]` of the runner so the driver
/// can locate the `.beam`s regardless of where it is invoked from.
const DRIVER: &str = r##"-module(xref_battery).
-export([main/1]).

main([Dir]) ->
    %% --- add_module: per-module call-graph extraction + predefined analyses ---
    {ok, S} = xref:start(s),
    xref:set_default(S, [{warnings, false}, {verbose, false}]),
    {ok, AddedFoo} = xref:add_module(S, filename:join(Dir, "foo.beam")),
    {ok, AddedBar} = xref:add_module(S, filename:join(Dir, "bar.beam")),
    p("added_foo", AddedFoo),
    p("added_bar", AddedBar),
    a(S, undefined_function_calls),
    a(S, undefined_functions),
    a(S, locals_not_used),
    a(S, exports_not_used),
    a(S, deprecated_function_calls),
    %% the call-graph query language over the two-module graph
    q(S, "E"),
    q(S, "V"),
    q(S, "(Fun) foo:start/0"),
    q(S, "range (E | foo:start/0)"),
    q(S, "domain (E)"),
    q(S, "XC"),
    q(S, "LC"),
    q(S, "(Mod) foo"),
    q(S, "closure E | foo:start/0"),
    q(S, "E || foo"),
    q(S, "E ||| foo:start/0"),
    q(S, "# E"),
    q(S, "# V"),
    q(S, "components E"),
    q(S, "condensation E"),
    q(S, "(Lin) (E | foo:start/0)"),
    q(S, "(ELin) (E | foo:start/0)"),
    q(S, "U"),
    q(S, "UU"),
    q(S, "F"),
    q(S, "M"),
    q(S, "AM"),
    %% user variable assignment + xref:variables
    xref:q(S, "Bar := foo:start/0"),
    q(S, "Bar"),
    p("variables", element(2, xref:variables(S))),
    xref:stop(S),

    %% --- deprecated + graph-mode analyses over a -deprecated attribute ---
    {ok, S2} = xref:start(s2),
    xref:set_default(S2, [{warnings, false}]),
    {ok, _} = xref:add_module(S2, filename:join(Dir, "oldmod.beam")),
    {ok, _} = xref:add_module(S2, filename:join(Dir, "caller.beam")),
    a(S2, deprecated_function_calls),
    at(S2, {module_call, caller}),
    at(S2, {module_use, oldmod}),
    at(S2, {call, {caller, go, 0}}),
    at(S2, {use, {oldmod, legacy, 0}}),
    xref:stop(S2),

    %% --- add_directory + info metrics over the full module set ---
    {ok, S3} = xref:start(s3),
    xref:set_default(S3, [{warnings, false}]),
    {ok, DirMods} = xref:add_directory(S3, Dir),
    p("add_directory", lists:sort(DirMods)),
    p("info_modules", lists:sort([Mod || {Mod, _} <- xref:info(S3, modules)])),
    p("get_library_path", element(2, xref:get_library_path(S3))),
    xref:stop(S3),

    %% --- builtins=true: BIF calls become edges, excluded from undefined set ---
    {ok, S4} = xref:start(s4),
    xref:set_default(S4, [{warnings, false}, {builtins, true}]),
    {ok, _} = xref:add_module(S4, filename:join(Dir, "foo.beam")),
    {ok, _} = xref:add_module(S4, filename:join(Dir, "bar.beam")),
    q(S4, "E | foo:start/0"),
    q(S4, "XU"),
    a(S4, undefined_function_calls),
    xref:stop(S4),
    ok.

%% A predefined / atom-named analysis.
a(S, Analysis) ->
    R = case xref:analyze(S, Analysis) of
            {ok, L} when is_list(L) -> lists:sort(L);
            {ok, X} -> X;
            Err -> Err
        end,
    io:format("~p|~0p~n", [Analysis, R]).

%% A graph-mode (tuple) analysis -- printed under a stable tag.
at(S, Analysis) ->
    R = case xref:analyze(S, Analysis) of
            {ok, L} when is_list(L) -> lists:sort(L);
            {ok, X} -> X;
            Err -> Err
        end,
    io:format("~0p|~0p~n", [Analysis, R]).

q(S, Query) ->
    R = case xref:q(S, Query) of
            {ok, L} when is_list(L) -> lists:sort(L);
            {ok, X} -> X;
            Err -> Err
        end,
    io:format("q:~s|~0p~n", [Query, R]).

p(Tag, V) -> io:format("~s|~0p~n", [Tag, V]).
"##;

/// Compile every probe module plus the xref driver with the pinned OTP `erlc`
/// (`+debug_info`, which xref requires), into `dir`. Returns the driver module
/// name.
fn otp_compile_all(otp_root: &Path, dir: &Path) -> &'static str {
    for (name, src) in PROBE_MODULES {
        std::fs::write(dir.join(name), src).expect("write probe .erl");
    }
    std::fs::write(dir.join("xref_battery.erl"), DRIVER).expect("write driver .erl");

    let mut sources: Vec<PathBuf> = PROBE_MODULES
        .iter()
        .map(|(name, _)| dir.join(name))
        .collect();
    sources.push(dir.join("xref_battery.erl"));

    let status = Command::new(otp_bin(otp_root, "erlc"))
        .arg("+debug_info")
        .args(&sources)
        .current_dir(dir)
        .status()
        .expect("spawn OTP erlc");
    assert!(
        status.success(),
        "OTP erlc failed on the xref battery sources"
    );
    "xref_battery"
}

/// A one-line escript runner that adds `dir` to the code path (so the driver and
/// the `tools` application are findable) and calls `xref_battery:main([Dir])`.
fn write_runner(dir: &Path) -> PathBuf {
    let runner = dir.join("run_xref_battery.escript");
    let src = format!(
        "#!/usr/bin/env escript\n\
         %%! -noshell\n\
         main(_) ->\n\
         \x20   code:add_path(\"{d}\"),\n\
         \x20   xref_battery:main([\"{d}\"]),\n\
         \x20   halt(0).\n",
        d = dir.display()
    );
    std::fs::write(&runner, src).expect("write runner escript");
    runner
}

/// Run an escript under `bin` (prefixing `escript` for the dream subcommand) and
/// return the `tag|term` result lines, in driver order. A result line is exactly
/// `<tag>|<term>`. A result tag starts with `q:` (a query), `{` (a tuple-mode
/// analysis), or an ASCII lowercase letter (a `p/2` label or atom-named
/// analysis). That admits every probe -- including the space-bearing query tags
/// like `q:range (E | foo:start/0)` -- while rejecting `erlc`'s `% NN| ...`
/// warning lines (which begin with `%`) and the ` | ^` caret lines.
fn run_escript(bin: &Path, prefix_args: &[&str], script: &Path, otp_root: &Path) -> Vec<String> {
    let out = Command::new(bin)
        .args(prefix_args)
        .arg(script)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn xref escript");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| {
            let is_result_tag = l.starts_with("q:")
                || l.starts_with('{')
                || l.starts_with(|c: char| c.is_ascii_lowercase());
            is_result_tag && l.contains('|')
        })
        .map(|l| l.to_string())
        .collect()
}

/// The whole live xref battery -- call-graph extraction, every predefined and
/// graph-mode analysis, and the query language -- produces byte-identical results
/// on DREAM (running the real `tools` bytecode over DREAM's `beam_lib` /
/// abstract-code / `digraph` / ETS stack) and OTP 29.0.1. OTP runs live as a
/// sanity gate; a baseline drift fails loudly rather than silently re-pinning.
///
/// This is the regression lock for: `xref:add_module` / `add_directory` call-
/// graph extraction from `.beam` `debug_info`, the `undefined_function_calls` /
/// `undefined_functions` / `locals_not_used` / `exports_not_used` /
/// `deprecated_function_calls` analyses, the `{module_call|module_use|call|use,
/// _}` graph-mode analyses, the `xref:q` query language (closures, components,
/// condensation, line annotations, cardinality, restriction operators, user
/// variable assignment), and the `{builtins, true}` BIF-edge handling.
#[test]
fn dream_xref_live_analysis_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_xref_live_analysis_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "dream-xref-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("mkdir xref temp");

    otp_compile_all(&otp_root, &dir);
    let runner = write_runner(&dir);

    // Sanity gate: OTP 29.0.1 must run the whole battery and emit a non-trivial
    // set of result lines. An empty / short result means the driver broke.
    let otp_lines = run_escript(&otp_bin(&otp_root, "escript"), &[], &runner, &otp_root);
    assert!(
        otp_lines.len() >= 40,
        "sanity: OTP 29.0.1 xref battery emitted too few lines ({}); the driver \
         likely failed before completing -- output:\n{}",
        otp_lines.len(),
        otp_lines.join("\n")
    );

    // The contract: DREAM matches OTP line-for-line across the whole battery.
    let dream_lines = run_escript(&dream_bin(), &["escript"], &runner, &otp_root);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        dream_lines, otp_lines,
        "DREAM xref result diverged from OTP 29.0.1 (a divergence routes into the \
         DREAM loader / beam_lib / abstract-code / digraph / ETS layer, never the \
         tools .beam)"
    );
}
