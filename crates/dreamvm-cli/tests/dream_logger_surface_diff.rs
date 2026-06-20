//! Differential battery (ADR 0008) for the `logger` / `error_logger` / `sasl`
//! report surface vs OTP 29.0.1.
//!
//! ## What this pins and why a single battery
//!
//! DREAM runs OTP's own `logger.beam` / `error_logger.beam` /
//! `logger_formatter.beam` / `sasl` bytecode and installs itself only as an
//! *additive* handler (`dream_ring_buffer`, the option-(a) refactor -- see
//! `crates/dreamvm-logging`). So the formatting, filtering, level comparison and
//! report shaping are byte-faithful *by construction*: they ARE the OTP modules
//! executing on DREAM. This battery is the standing differential proof of that,
//! run once per probe through one escript on each VM:
//!
//! 1. `logger:compare_levels/2` over the eight levels (+ the `badarg` clause).
//! 2. `logger_formatter:format/2` template output -- the default `time level
//!    msg` template for a `{string,_}` msg, a `{Format,Args}` msg, and a
//!    `{report, Map}` msg, plus a custom template (`[level, ": ", msg]`).
//! 3. End-to-end handler output: install a capturing `logger_std_h` on stdout
//!    with a deterministic template, emit through `logger:Level/1,2,3` and the
//!    `?LOG_*` macros, and diff the rendered lines.
//! 4. Filter return semantics: `stop` drops, `ignore` passes (filter_default =
//!    log), a modifying filter's returned event is used.
//! 5. `error_logger` -> `logger` forwarding: `error_msg` / `info_msg` /
//!    `warning_msg` / `error_report` / `info_report` / `warning_report/2`
//!    route to the right level with the right shape.
//! 6. SASL `supervisor_report`: a `child_terminated` report routes through
//!    logger to the handler with OTP's `Supervisor: ...` shape.
//!
//! ## Normalisation
//!
//! Two per-run nondeterminisms are scrubbed before comparison, neither of which
//! is a BEAM-compat observable:
//!
//! - Pids (`<0.NN.0>`) -- collapsed to `<0.PID.0>`.
//! - The escript module name carries a per-run timestamp suffix
//!   (`mod_escript__escript__<ts>`) -- collapsed to `MOD`.
//!
//! Atom-keyed map iteration order is a documented `known_divergence` (Erlang
//! leaves it undefined; OTP's order is non-deterministic across runs), so the
//! report probes that would expose it use single-key maps / keylists, keeping
//! the assertion on shape and routing rather than on a non-portable order.
//!
//! Skips cleanly when the mise-pinned OTP 29.0.1 is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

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

/// One escript exercising the whole surface. Every line is a `KEY=...` row so
/// the comparison is line-keyed and robust to interleaved boot/log output.
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-include_lib("kernel/include/logger.hrl").
-export([stopf/2, ignoref/2, modf/2, init/1, start_worker/0, worker_loop/0]).

main(_) ->
    compare_levels(),
    formatter(),
    handler_chain(),
    filters(),
    error_logger_forwarding(),
    supervisor_report(),
    halt(0).

p(Label, Fun) ->
    R = try Fun() catch C:E -> {caught, C, E} end,
    io:format("~s=~p~n", [Label, R]).

%% --- 1. compare_levels -------------------------------------------------------
compare_levels() ->
    p("cmp_eq",    fun() -> logger:compare_levels(info, info) end),
    p("cmp_lt",    fun() -> logger:compare_levels(debug, info) end),
    p("cmp_gt",    fun() -> logger:compare_levels(error, info) end),
    p("cmp_emerg", fun() -> logger:compare_levels(emergency, debug) end),
    p("cmp_alert", fun() -> logger:compare_levels(alert, critical) end),
    p("cmp_bad",   fun() -> logger:compare_levels(info, bogus) end).

%% --- 2. logger_formatter:format/2 -------------------------------------------
formatter() ->
    M = #{meta => #{time => 0}},
    Str = M#{level => error, msg => {string, "hello world"}},
    p("fmt_string", fun() -> lists:flatten(logger_formatter:format(Str, #{})) end),
    Fmt = M#{level => info, msg => {"~p plus ~p", [1, 2]}},
    p("fmt_format", fun() -> lists:flatten(logger_formatter:format(Fmt, #{})) end),
    %% single-key report keeps map-order (a known_divergence) out of the assert
    Rep = M#{level => warning, msg => {report, #{only => 1}}},
    p("fmt_report", fun() -> lists:flatten(logger_formatter:format(Rep, #{})) end),
    T = [level, ": ", msg],
    p("fmt_tmpl", fun() -> lists:flatten(logger_formatter:format(Str, #{template => T})) end).

%% --- 3. end-to-end handler chain --------------------------------------------
install_cap() ->
    logger:remove_handler(default),
    logger:add_handler(cap, logger_std_h,
        #{config => #{type => standard_io}, level => all,
          filter_default => log,
          formatter => {logger_formatter,
              #{single_line => true, template => [level, "|", msg, "\n"]}}}),
    logger:set_primary_config(level, all).

reinstall_cap() ->
    logger:remove_handler(cap),
    install_cap().

sync() ->
    logger_std_h:filesync(cap),
    timer:sleep(120).

handler_chain() ->
    install_cap(),
    logger:error("h string"),
    logger:info("h fmt ~p and ~p", [foo, 42]),
    logger:warning("h warn ~p", [bar]),
    logger:notice(#{single => key}),
    ?LOG_CRITICAL("h macro ~p", [crit]),
    sync(),
    %% reset for the next phase
    reinstall_cap().

%% --- 4. filter semantics -----------------------------------------------------
stopf(_E, _X) -> stop.
ignoref(_E, _X) -> ignore.
modf(E, _X) -> E#{msg => {string, "f modified"}}.

filters() ->
    logger:add_handler_filter(cap, sf, {fun ?MODULE:stopf/2, []}),
    logger:notice("f dropped"),
    logger:remove_handler_filter(cap, sf),
    logger:add_handler_filter(cap, igf, {fun ?MODULE:ignoref/2, []}),
    logger:notice("f passed"),
    logger:remove_handler_filter(cap, igf),
    logger:add_handler_filter(cap, mf, {fun ?MODULE:modf/2, []}),
    logger:notice("f original"),
    logger:remove_handler_filter(cap, mf),
    sync(),
    reinstall_cap().

%% --- 5. error_logger -> logger forwarding -----------------------------------
error_logger_forwarding() ->
    error_logger:error_msg("el em ~p", [oops]),
    error_logger:info_msg("el im ~p", [note]),
    error_logger:warning_msg("el wm ~p", [careful]),
    error_logger:error_report([{el_tag, v}]),
    error_logger:info_report("el plain info"),
    error_logger:warning_report(some_type, [{el_k, v}]),
    sync(),
    reinstall_cap().

%% --- 6. sasl supervisor_report ----------------------------------------------
init([]) ->
    SupFlags = #{strategy => simple_one_for_one, intensity => 0, period => 1},
    ChildSpec = #{id => worker, start => {?MODULE, start_worker, []},
                  restart => temporary, shutdown => brutal_kill},
    {ok, {SupFlags, [ChildSpec]}}.

start_worker() ->
    {ok, spawn_link(?MODULE, worker_loop, [])}.

worker_loop() ->
    receive please_crash -> exit(deliberate_boom) end.

supervisor_report() ->
    {ok, Sup} = supervisor:start_link({local, sr_sup}, ?MODULE, []),
    {ok, Child} = supervisor:start_child(Sup, []),
    Child ! please_crash,
    timer:sleep(250),
    sync().
"#;

fn write_probe() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-logger-surface-{}-{nanos}.escript",
        std::process::id()
    ));
    std::fs::write(&p, PROBE).expect("write probe escript");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(&p).expect("stat probe").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&p, perm).expect("chmod probe");
    }
    p
}

/// Scrub the two per-run nondeterminisms (pids + the escript module suffix)
/// that are not BEAM-compat observables, so the diff is on the stable content.
fn normalise(out: &str) -> String {
    collapse_escript_modules(&collapse_pids(out))
}

/// `<0.NN.0>` (any pid) -> `<0.PID.0>`. Output is ASCII, so byte indexing into
/// the `<0.` / `>` delimiters is safe.
fn collapse_pids(out: &str) -> String {
    let mut s = String::with_capacity(out.len());
    let mut rest = out;
    while let Some(open) = rest.find("<0.") {
        if let Some(rel_close) = rest[open..].find('>') {
            s.push_str(&rest[..open]);
            s.push_str("<0.PID.0>");
            rest = &rest[open + rel_close + 1..];
        } else {
            break;
        }
    }
    s.push_str(rest);
    s
}

/// Collapse every `..._escript__escript__<digits/underscores>` token (the
/// per-run escript module name, e.g. in `mfa`/stacktrace rows) to `MOD`.
fn collapse_escript_modules(out: &str) -> String {
    const MARK: &str = "_escript__escript__";
    let mut s = String::with_capacity(out.len());
    let mut rest = out;
    while let Some(idx) = rest.find(MARK) {
        // walk back to the token start (alnum / underscore run before MARK)
        let start = rest[..idx]
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(|p| p + 1)
            .unwrap_or(0);
        // walk forward past the trailing digits/underscores of the suffix
        let tail = &rest[idx + MARK.len()..];
        let consumed = tail
            .find(|c: char| !(c.is_ascii_digit() || c == '_'))
            .unwrap_or(tail.len());
        s.push_str(&rest[..start]);
        s.push_str("MOD");
        rest = &rest[idx + MARK.len() + consumed..];
    }
    s.push_str(rest);
    s
}

/// Pull a `KEY=...` line value from normalised output.
fn line_value<'a>(out: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=");
    out.lines().find(|l| l.starts_with(&needle))
}

/// The keyed `p/2` rows that are byte-stable after normalisation. Each must
/// match OTP exactly.
const KEYED_ROWS: &[&str] = &[
    "cmp_eq",
    "cmp_lt",
    "cmp_gt",
    "cmp_emerg",
    "cmp_alert",
    "cmp_bad",
    "fmt_string",
    "fmt_format",
    "fmt_report",
    "fmt_tmpl",
];

/// The handler-rendered lines (`level|msg`). The whole set must match OTP after
/// normalisation. These are matched as a content set rather than `KEY=` rows
/// because they are the raw formatter output, not `p/2` rows.
const RENDERED_LINES: &[&str] = &[
    "error|h string",
    "info|h fmt foo and 42",
    "warning|h warn bar",
    "notice|single: key",
    "critical|h macro crit",
    // filters
    "notice|f passed",
    "notice|f modified",
    // error_logger forwarding
    "error|el em oops",
    "notice|el im note",
    "warning|el wm careful",
    "error|el_tag: v",
    "notice|el plain info",
    "warning|el_k: v",
];

fn run(cmd: &mut Command, who: &str) -> String {
    let out = cmd.output().unwrap_or_else(|e| panic!("spawn {who}: {e}"));
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    normalise(&combined)
}

#[test]
fn dream_logger_surface_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_logger_surface_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe();

    // Pin `TZ=UTC` on both children so the `logger_formatter` default-template
    // timestamp (`time level msg`) renders a deterministic `+00:00` offset --
    // otherwise the baseline pin below would depend on the host timezone. The
    // per-row `dream == otp` equality holds regardless of TZ (both children
    // share it); the explicit baseline only needs a fixed zone.
    let otp = run(
        Command::new(otp_bin(&otp_root, "escript"))
            .arg(&script)
            .env("TZ", "UTC"),
        "OTP escript",
    );
    let dream = run(
        Command::new(dream_bin())
            .arg("escript")
            .arg(&script)
            .env("TZ", "UTC")
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off"),
        "dream escript",
    );

    let _ = std::fs::remove_file(&script);

    // --- the keyed p/2 rows: each must match exactly -------------------------
    for key in KEYED_ROWS {
        let o = line_value(&otp, key).unwrap_or_else(|| panic!("OTP missing {key}:\nOTP:\n{otp}"));
        let d = line_value(&dream, key)
            .unwrap_or_else(|| panic!("DREAM missing {key}:\nDREAM:\n{dream}"));
        assert_eq!(
            d, o,
            "logger surface row `{key}` diverges from OTP 29.0.1:\n  \
             dream={d}\n  otp={o}\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
        );
    }

    // Sanity-pin a couple of OTP baselines so a broken reference cannot pass a
    // vacuous diff.
    assert_eq!(
        line_value(&otp, "cmp_bad"),
        Some("cmp_bad={caught,error,badarg}"),
        "OTP 29.0.1 compare_levels/2 badarg baseline changed:\n{otp}"
    );
    assert_eq!(
        line_value(&otp, "fmt_string"),
        Some("fmt_string=\"1970-01-01T00:00:00.000000+00:00 error: hello world\\n\""),
        "OTP 29.0.1 logger_formatter default-template baseline changed:\n{otp}"
    );

    // --- the rendered handler lines: each must be present on both ------------
    for line in RENDERED_LINES {
        assert!(
            otp.lines().any(|l| l == *line),
            "OTP did not render expected line `{line}`:\n{otp}"
        );
        assert!(
            dream.lines().any(|l| l == *line),
            "DREAM did not render handler line `{line}` (logger chain / \
             error_logger forwarding diverged):\n--- DREAM ---\n{dream}\n--- OTP ---\n{otp}"
        );
    }

    // The `stop` filter must DROP its event on both VMs (negative assertion).
    assert!(
        !otp.lines().any(|l| l == "notice|f dropped"),
        "OTP `stop` filter did not drop the event:\n{otp}"
    );
    assert!(
        !dream.lines().any(|l| l == "notice|f dropped"),
        "DREAM `stop` filter must drop the event but it was rendered:\n{dream}"
    );

    // --- sasl supervisor_report: shape match after pid scrub -----------------
    let sr_otp = otp
        .lines()
        .find(|l| l.contains("Supervisor: {local,sr_sup}"))
        .unwrap_or_else(|| panic!("OTP did not emit the supervisor report:\n{otp}"));
    let sr_dream = dream
        .lines()
        .find(|l| l.contains("Supervisor: {local,sr_sup}"))
        .unwrap_or_else(|| {
            panic!("DREAM did not route the supervisor_report through logger:\n{dream}")
        });
    assert_eq!(
        sr_dream, sr_otp,
        "supervisor_report shape diverges from OTP 29.0.1:\n  dream={sr_dream}\n  otp={sr_otp}"
    );
    // Pin the OTP baseline shape so the equality above is not vacuous.
    assert_eq!(
        sr_otp,
        "error|Supervisor: {local,sr_sup}. Context: child_terminated. \
         Reason: deliberate_boom. Offender: id=worker,pid=<0.PID.0>.",
        "OTP 29.0.1 supervisor_report baseline changed:\n{otp}"
    );
}
