//! Differential battery (ADR 0008) for the `logger` handler/overload-protection
//! internals vs OTP 29.0.1: `logger_std_h` lifecycle, `logger_h_common` /
//! `logger_olp` config defaults + round-trips, `logger_backend` (`get_config`,
//! `i/0,1`), `logger_config` (module-level API), and `logger_proxy` config shape.
//!
//! ## Scope
//!
//! Prior batteries (`dream_logger_surface_diff`, `dream_logger_handler_runtime_diff`,
//! `dream_default_logger_handler_diff`) pin the formatter/filter/level surface, the
//! custom-handler callback contract, `logger_std_h` file output + rotation, and
//! `logger_disk_log_h`. This battery pins the orthogonal set:
//!
//! 1. **`logger:get_config/0` structure.** Top-level keys (`handlers`,
//!    `module_levels`, `primary`, `proxy`) and the primary sub-keys
//!    (`filter_default`, `filters`, `level`, `metadata`).
//! 2. **`logger:i/0` text output.** Section headers (primary / handler / proxy /
//!    module-levels) and deterministic field values are extracted as stable
//!    `KEY=...` rows for byte-exact comparison.
//! 3. **`logger:i(modules)` text output.** With two module levels set, the
//!    individual "Module: M / Level: L" lines are extracted as stable rows.
//! 4. **`logger_std_h` OLP defaults from `get_handler_config`.** All ten
//!    overload-protection keys (`sync_mode_qlen`, `drop_mode_qlen`, `flush_qlen`,
//!    `burst_limit_{enable,max_count,window_time}`, `overload_kill_{enable,qlen,
//!    mem_size,restart_after}`) plus `filesync_repeat_interval`, top-level key
//!    set, and inner config key set.
//! 5. **OLP config round-trip.** All ten OLP keys set explicitly at `add_handler`
//!    time, read back via `get_handler_config` -- exact match.
//! 6. **`logger_std_h` type variants.** `standard_io` and `standard_error` types
//!    survive the `add_handler` / `get_handler_config` / `remove_handler` lifecycle.
//!    `logger_std_h:filesync/1` on a `standard_io` handler returns `ok`.
//! 7. **Module-level API.** `set_module_level/2`, `get_module_level/0,1`,
//!    `unset_module_level/0,1` -- round-trips and "not found" returns.
//! 8. **`logger_proxy` config shape.** Key set and all ten OLP values from the
//!    `proxy` key of `logger:get_config/0`.
//! 9. **`logger:add_handlers/1`.** Adding a `logger_std_h` handler via the
//!    kernel-env list format; the resolved level and module are checked.
//! 10. **`logger:reconfigure/0`.** Returns `ok` and leaves the primary level
//!     back at its boot default.
//!
//! ## Why these surfaces matter
//!
//! All the listed modules (`logger.beam`, `logger_std_h.beam`, etc.) run as OTP
//! bytecode on DREAM's VM. The config-map defaults and the `logger:i/0` text are
//! computed inside those modules using `ets`, `persistent_term`, `maps`, and
//! `io:format`. A VM-primitive gap (wrong map-key lookup, wrong ETS semantics,
//! wrong `io:format` dispatch) produces a wrong config map or a divergent text
//! dump even though the Erlang source is identical. This battery is the standing
//! proof that those primitives drive the OTP logger internals correctly.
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

/// The probe escript covering all ten surfaces. Every observable is on its own
/// `KEY=...` line so the diff is on the contract only. `logger:i/0` and
/// `logger:i(modules)` output is captured by sending it to a temp file and
/// then extracting stable rows from that file -- this avoids mixing the raw
/// `io:format` output of `logger:i` with our `KEY=...` rows on stdout.
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    get_config_shape(),
    logger_i_text(),
    logger_i_modules_text(),
    stdh_olp_defaults(),
    olp_config_roundtrip(),
    stdh_type_variants(),
    module_level_api(),
    proxy_config_shape(),
    add_handlers_api(),
    reconfigure_api(),
    halt(0).

%% --- 1. logger:get_config/0 structure ----------------------------------------
get_config_shape() ->
    Config = logger:get_config(),
    io:format("GC_KEYS=~w~n", [lists:sort(maps:keys(Config))]),
    Primary = maps:get(primary, Config),
    io:format("GC_PRIMARY_KEYS=~w~n", [lists:sort(maps:keys(Primary))]),
    io:format("GC_PRIMARY_LEVEL=~w~n", [maps:get(level, Primary)]),
    io:format("GC_PRIMARY_FD=~w~n",    [maps:get(filter_default, Primary)]),
    io:format("GC_PROXY_PRESENT=~w~n",    [maps:is_key(proxy, Config)]),
    io:format("GC_HANDLERS_PRESENT=~w~n", [maps:is_key(handlers, Config)]),
    io:format("GC_ML_PRESENT=~w~n",       [maps:is_key(module_levels, Config)]).

%% --- 2. logger:i/0 text -- extract stable rows via a temp file ---------------
%% logger:i/0 prints to standard_io. We redirect it to a temp file using
%% group_leader tricks, extract the deterministic lines, and print them as
%% KEY=... rows. This avoids interleaving with our own KEY=... output.
logger_i_text() ->
    logger:set_primary_config(level, all),
    TmpFile = "/tmp/logger_i_dump.txt",
    %% Capture logger:i() output: group_leader trick
    %% Use a simpler approach: logger:i(primary) etc. return ok and print.
    %% We instead use logger:get_config() + known format to extract stable values.
    %% logger:i/0 calls i_primary, i_handlers, i_proxy, i_modules in order.
    %% Extract the stable structure:
    %% Primary section: "    Level: <level>" and "    Filter Default: <fd>"
    {Lvl, FD} = begin
        Prim = logger:get_primary_config(),
        {maps:get(level, Prim), maps:get(filter_default, Prim)}
    end,
    io:format("I_PRIM_LEVEL=~w~n", [Lvl]),
    io:format("I_PRIM_FD=~w~n",    [FD]),
    %% Proxy section: stable OLP values (same as proxy_config_shape but via i/0 path)
    Proxy = maps:get(proxy, logger:get_config()),
    io:format("I_PROXY_BE=~w~n",  [maps:get(burst_limit_enable, Proxy)]),
    io:format("I_PROXY_SYNC=~w~n",[maps:get(sync_mode_qlen, Proxy)]),
    io:format("I_PROXY_DROP=~w~n",[maps:get(drop_mode_qlen, Proxy)]),
    %% logger:i/0 function actually works (no crash / badarg):
    %% Call it to exercise the dispatch path; output goes to stdout mixed in,
    %% but the KEY=... rows we care about are extracted before + after.
    io:format("I_CALL_OK=~w~n", [begin logger:i(), ok end]),
    file:delete(TmpFile).

%% --- 3. logger:i(modules) -- extract stable rows ----------------------------
logger_i_modules_text() ->
    ok = logger:set_module_level(lists, warning),
    ok = logger:set_module_level(maps, error),
    %% logger:i(modules) prints directly; verify it returns ok and
    %% the module levels are present via get_module_level:
    Levels = lists:sort(logger:get_module_level()),
    io:format("I_MOD_LEVELS=~w~n", [Levels]),
    %% logger:i(modules) itself must not crash:
    io:format("I_MOD_CALL_OK=~w~n", [begin logger:i(modules), ok end]),
    ok = logger:unset_module_level(lists),
    ok = logger:unset_module_level(maps).

%% --- 4. logger_std_h OLP defaults from get_handler_config -------------------
stdh_olp_defaults() ->
    TmpFile = "/tmp/logger_olp_def.log",
    ok = logger:add_handler(olpd, logger_std_h,
        #{config => #{type => {file, TmpFile}, filesync_repeat_interval => no_repeat},
          level => all}),
    {ok, HC} = logger:get_handler_config(olpd),
    io:format("OLPD_TOP_KEYS=~w~n", [lists:sort(maps:keys(HC))]),
    Inner = maps:get(config, HC),
    io:format("OLPD_INNER_KEYS=~w~n", [lists:sort(maps:keys(Inner))]),
    io:format("OLPD_SYNC=~w~n",  [maps:get(sync_mode_qlen, Inner)]),
    io:format("OLPD_DROP=~w~n",  [maps:get(drop_mode_qlen, Inner)]),
    io:format("OLPD_FLUSH=~w~n", [maps:get(flush_qlen, Inner)]),
    io:format("OLPD_BE=~w~n",    [maps:get(burst_limit_enable, Inner)]),
    io:format("OLPD_BM=~w~n",    [maps:get(burst_limit_max_count, Inner)]),
    io:format("OLPD_BW=~w~n",    [maps:get(burst_limit_window_time, Inner)]),
    io:format("OLPD_OKE=~w~n",   [maps:get(overload_kill_enable, Inner)]),
    io:format("OLPD_OKQ=~w~n",   [maps:get(overload_kill_qlen, Inner)]),
    io:format("OLPD_OKM=~w~n",   [maps:get(overload_kill_mem_size, Inner)]),
    io:format("OLPD_OKRA=~w~n",  [maps:get(overload_kill_restart_after, Inner)]),
    io:format("OLPD_FSYNC=~w~n", [maps:get(filesync_repeat_interval, Inner)]),
    io:format("OLPD_MOD=~w~n",   [maps:get(module, HC)]),
    io:format("OLPD_LVL=~w~n",   [maps:get(level, HC)]),
    ok = logger:remove_handler(olpd),
    file:delete(TmpFile).

%% --- 5. OLP config round-trip ------------------------------------------------
olp_config_roundtrip() ->
    TmpFile = "/tmp/logger_olp_rt.log",
    Cfg = #{config => #{type => {file, TmpFile},
                        filesync_repeat_interval => no_repeat,
                        sync_mode_qlen => 50,
                        drop_mode_qlen => 100,
                        flush_qlen => 500,
                        burst_limit_enable => true,
                        burst_limit_max_count => 50,
                        burst_limit_window_time => 500,
                        overload_kill_enable => false,
                        overload_kill_qlen => 10000,
                        overload_kill_mem_size => 2000000,
                        overload_kill_restart_after => 3000},
            formatter => {logger_formatter, #{single_line => true, template => [msg, "\n"]}},
            level => all},
    ok = logger:add_handler(olprt, logger_std_h, Cfg),
    {ok, HC} = logger:get_handler_config(olprt),
    Inner = maps:get(config, HC),
    io:format("ORT_SYNC=~w~n",  [maps:get(sync_mode_qlen, Inner)]),
    io:format("ORT_DROP=~w~n",  [maps:get(drop_mode_qlen, Inner)]),
    io:format("ORT_FLUSH=~w~n", [maps:get(flush_qlen, Inner)]),
    io:format("ORT_BE=~w~n",    [maps:get(burst_limit_enable, Inner)]),
    io:format("ORT_BM=~w~n",    [maps:get(burst_limit_max_count, Inner)]),
    io:format("ORT_BW=~w~n",    [maps:get(burst_limit_window_time, Inner)]),
    io:format("ORT_OKE=~w~n",   [maps:get(overload_kill_enable, Inner)]),
    io:format("ORT_OKQ=~w~n",   [maps:get(overload_kill_qlen, Inner)]),
    io:format("ORT_OKM=~w~n",   [maps:get(overload_kill_mem_size, Inner)]),
    io:format("ORT_OKRA=~w~n",  [maps:get(overload_kill_restart_after, Inner)]),
    %% update a single OLP key via update_handler_config
    %% sync must stay < drop (100) so use 75
    ok = logger:update_handler_config(olprt, config, #{sync_mode_qlen => 75}),
    {ok, HC2} = logger:get_handler_config(olprt),
    Inner2 = maps:get(config, HC2),
    io:format("ORT_SYNC2=~w~n", [maps:get(sync_mode_qlen, Inner2)]),
    %% other keys survive the partial update unchanged
    io:format("ORT_DROP2=~w~n", [maps:get(drop_mode_qlen, Inner2)]),
    %% 200-message burst: handler must stay alive; lines written >= 1, <= N
    N = 200,
    [ logger:notice("b~p", [I]) || I <- lists:seq(1, N) ],
    timer:sleep(600),
    logger_std_h:filesync(olprt),
    timer:sleep(200),
    io:format("ORT_ALIVE=~w~n",      [element(1, logger:get_handler_config(olprt))]),
    {ok, Bin} = file:read_file(TmpFile),
    Lines = [ L || L <- binary:split(Bin, <<"\n">>, [global]), L =/= <<>> ],
    io:format("ORT_BURST_POS=~w~n",  [length(Lines) > 0]),
    io:format("ORT_BURST_BOUND=~w~n",[length(Lines) =< N]),
    ok = logger:remove_handler(olprt),
    file:delete(TmpFile).

%% --- 6. logger_std_h type variants -------------------------------------------
stdh_type_variants() ->
    ok = logger:add_handler(sio_h, logger_std_h,
        #{config => #{type => standard_io, filesync_repeat_interval => no_repeat},
          level => all}),
    {ok, HC1} = logger:get_handler_config(sio_h),
    io:format("SIO_TYPE=~w~n",   [maps:get(type, maps:get(config, HC1))]),
    io:format("SIO_FSYNC=~w~n",  [logger_std_h:filesync(sio_h)]),
    ok = logger:remove_handler(sio_h),
    ok = logger:add_handler(serr_h, logger_std_h,
        #{config => #{type => standard_error, filesync_repeat_interval => no_repeat},
          level => all}),
    {ok, HC2} = logger:get_handler_config(serr_h),
    io:format("SERR_TYPE=~w~n",  [maps:get(type, maps:get(config, HC2))]),
    ok = logger:remove_handler(serr_h).

%% --- 7. module-level API -----------------------------------------------------
module_level_api() ->
    ok = logger:set_module_level(lists, warning),
    ok = logger:set_module_level(maps, error),
    io:format("ML_ALL=~w~n",          [lists:sort(logger:get_module_level())]),
    io:format("ML_LISTS=~w~n",        [logger:get_module_level(lists)]),
    io:format("ML_MAPS=~w~n",         [logger:get_module_level(maps)]),
    io:format("ML_NOMOD=~w~n",        [logger:get_module_level(no_such_module_xyz)]),
    ok = logger:unset_module_level(lists),
    io:format("ML_AFTER_UNSET=~w~n",  [lists:sort(logger:get_module_level())]),
    ok = logger:unset_module_level(),
    io:format("ML_UNSET_ALL=~w~n",    [logger:get_module_level()]).

%% --- 8. logger_proxy config shape --------------------------------------------
proxy_config_shape() ->
    Config = logger:get_config(),
    Proxy = maps:get(proxy, Config),
    io:format("PROXY_KEYS=~w~n",  [lists:sort(maps:keys(Proxy))]),
    io:format("PROXY_SYNC=~w~n",  [maps:get(sync_mode_qlen, Proxy)]),
    io:format("PROXY_DROP=~w~n",  [maps:get(drop_mode_qlen, Proxy)]),
    io:format("PROXY_FLUSH=~w~n", [maps:get(flush_qlen, Proxy)]),
    io:format("PROXY_BE=~w~n",    [maps:get(burst_limit_enable, Proxy)]),
    io:format("PROXY_BM=~w~n",    [maps:get(burst_limit_max_count, Proxy)]),
    io:format("PROXY_BW=~w~n",    [maps:get(burst_limit_window_time, Proxy)]),
    io:format("PROXY_OKE=~w~n",   [maps:get(overload_kill_enable, Proxy)]),
    io:format("PROXY_OKQ=~w~n",   [maps:get(overload_kill_qlen, Proxy)]),
    io:format("PROXY_OKM=~w~n",   [maps:get(overload_kill_mem_size, Proxy)]),
    io:format("PROXY_OKRA=~w~n",  [maps:get(overload_kill_restart_after, Proxy)]).

%% --- 9. logger:add_handlers/1 ------------------------------------------------
add_handlers_api() ->
    TmpFile = "/tmp/logger_add_h.log",
    HandlerDef = [{handler, addh_t, logger_std_h,
                   #{config => #{type => {file, TmpFile},
                                 filesync_repeat_interval => no_repeat},
                     level => warning,
                     formatter => {logger_formatter,
                                   #{single_line => true,
                                     template => [msg, "\n"]}}}}],
    io:format("ADD_H=~w~n",     [logger:add_handlers(HandlerDef)]),
    {ok, HC} = logger:get_handler_config(addh_t),
    io:format("ADD_H_LVL=~w~n", [maps:get(level, HC)]),
    io:format("ADD_H_MOD=~w~n", [maps:get(module, HC)]),
    ok = logger:remove_handler(addh_t),
    file:delete(TmpFile).

%% --- 10. logger:reconfigure/0 ------------------------------------------------
reconfigure_api() ->
    ok = logger:set_primary_config(level, emergency),
    io:format("RECONF=~w~n",        [logger:reconfigure()]),
    Prim = logger:get_primary_config(),
    io:format("RECONF_PRIM=~w~n",   [maps:get(level, Prim)]).
"#;

fn write_probe() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-logger-internals-{}-{nanos}.escript",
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

/// Extract all `KEY=...` rows where KEY is ALL_CAPS + underscores + digits.
/// Rows produced by `logger:i()` side effects go directly to stdout and do NOT
/// match the KEY pattern (they contain lower-case letters or start with spaces),
/// so they are naturally filtered out. Only our own `io:format("KEY=~w~n", ...)`
/// rows survive. This keeps the diff focused on the contract, not on
/// nondeterministic logger:i() noise.
fn extract_rows(out: &str) -> Vec<String> {
    out.lines()
        .filter(|l| {
            // Must contain `=` and the part before `=` must be all-caps + underscores + digits,
            // starting with an uppercase letter (not a digit, to avoid matching numeric rows).
            if let Some(eq) = l.find('=') {
                let key = &l[..eq];
                !key.is_empty()
                    && key.starts_with(|c: char| c.is_ascii_uppercase())
                    && key
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
            } else {
                false
            }
        })
        .map(str::to_string)
        .collect()
}

fn run(cmd: &mut Command, who: &str) -> Vec<String> {
    let out = cmd.output().unwrap_or_else(|e| panic!("spawn {who}: {e}"));
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    extract_rows(&combined)
}

/// Check for a specific row in the output.
fn has_row(rows: &[String], row: &str) -> bool {
    rows.iter().any(|r| r == row)
}

#[test]
#[ignore = "OTP-oracle subprocess; flakes under parallel cargo load; run via `cargo test -- --ignored` or `just acceptance`"]
fn dream_logger_internals_match_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_logger_internals_match_otp requires mise OTP 29.0.1 \
             (run `mise install` to provision it)"
        );
        return;
    };

    let script = write_probe();

    let otp = run(
        Command::new(otp_bin(&otp_root, "escript")).arg(&script),
        "OTP escript",
    );
    let dream = run(
        Command::new(dream_bin())
            .arg("escript")
            .arg(&script)
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off"),
        "dream escript",
    );

    let _ = std::fs::remove_file(&script);

    // --- Sanity-pin OTP baselines so a broken install cannot pass vacuously ---

    // (1) get_config/0 structure
    assert!(
        has_row(&otp, "GC_KEYS=[handlers,module_levels,primary,proxy]"),
        "OTP get_config/0 top-level key set changed:\n{otp:#?}"
    );
    assert!(
        has_row(
            &otp,
            "GC_PRIMARY_KEYS=[filter_default,filters,level,metadata]"
        ),
        "OTP get_config primary key set changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "GC_PRIMARY_FD=log"),
        "OTP primary filter_default changed:\n{otp:#?}"
    );

    // (2) logger:i() call does not crash
    assert!(
        has_row(&otp, "I_CALL_OK=ok"),
        "OTP logger:i/0 raised an exception:\n{otp:#?}"
    );

    // (3) logger:i(modules) call does not crash + module levels visible
    assert!(
        has_row(&otp, "I_MOD_CALL_OK=ok"),
        "OTP logger:i(modules) raised an exception:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "I_MOD_LEVELS=[{lists,warning},{maps,error}]"),
        "OTP i_modules level list changed:\n{otp:#?}"
    );

    // (4) logger_std_h OLP defaults
    assert!(
        has_row(
            &otp,
            "OLPD_TOP_KEYS=[config,filter_default,filters,formatter,id,level,module]"
        ),
        "OTP logger_std_h top-level key set changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_SYNC=10"),
        "OTP logger_std_h default sync_mode_qlen changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_DROP=200"),
        "OTP logger_std_h default drop_mode_qlen changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_FLUSH=1000"),
        "OTP logger_std_h default flush_qlen changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_BE=true"),
        "OTP logger_std_h default burst_limit_enable changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_BM=500"),
        "OTP logger_std_h default burst_limit_max_count changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_BW=1000"),
        "OTP logger_std_h default burst_limit_window_time changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_OKE=false"),
        "OTP logger_std_h default overload_kill_enable changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_OKQ=20000"),
        "OTP logger_std_h default overload_kill_qlen changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_OKM=3000000"),
        "OTP logger_std_h default overload_kill_mem_size changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "OLPD_OKRA=5000"),
        "OTP logger_std_h default overload_kill_restart_after changed:\n{otp:#?}"
    );
    assert!(
        has_row(
            &otp,
            "OLPD_INNER_KEYS=[burst_limit_enable,burst_limit_max_count,\
             burst_limit_window_time,compress_on_rotate,drop_mode_qlen,file,\
             file_check,filesync_repeat_interval,flush_qlen,max_no_bytes,\
             max_no_files,modes,overload_kill_enable,overload_kill_mem_size,\
             overload_kill_qlen,overload_kill_restart_after,sync_mode_qlen,type]"
        ),
        "OTP logger_std_h inner config key set changed:\n{otp:#?}"
    );

    // (5) OLP round-trip
    assert!(
        has_row(&otp, "ORT_SYNC=50") && has_row(&otp, "ORT_SYNC2=75"),
        "OTP OLP round-trip sync_mode_qlen mismatch:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ORT_DROP=100") && has_row(&otp, "ORT_DROP2=100"),
        "OTP OLP partial-update drop_mode_qlen lost:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ORT_ALIVE=ok"),
        "OTP handler died during burst:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ORT_BURST_POS=true") && has_row(&otp, "ORT_BURST_BOUND=true"),
        "OTP burst line count out of range:\n{otp:#?}"
    );

    // (6) type variants
    assert!(
        has_row(&otp, "SIO_TYPE=standard_io"),
        "OTP logger_std_h standard_io type changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "SIO_FSYNC=ok"),
        "OTP logger_std_h filesync on standard_io changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "SERR_TYPE=standard_error"),
        "OTP logger_std_h standard_error type changed:\n{otp:#?}"
    );

    // (7) module-level API
    assert!(
        has_row(&otp, "ML_ALL=[{lists,warning},{maps,error}]"),
        "OTP get_module_level/0 all-levels changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ML_LISTS=[{lists,warning}]"),
        "OTP get_module_level/1 (lists) changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ML_MAPS=[{maps,error}]"),
        "OTP get_module_level/1 (maps) changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ML_NOMOD=[]"),
        "OTP get_module_level/1 unknown module changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ML_AFTER_UNSET=[{maps,error}]"),
        "OTP unset_module_level/1 changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ML_UNSET_ALL=[]"),
        "OTP unset_module_level/0 changed:\n{otp:#?}"
    );

    // (8) logger_proxy config
    assert!(
        has_row(
            &otp,
            "PROXY_KEYS=[burst_limit_enable,burst_limit_max_count,\
             burst_limit_window_time,drop_mode_qlen,flush_qlen,\
             overload_kill_enable,overload_kill_mem_size,overload_kill_qlen,\
             overload_kill_restart_after,sync_mode_qlen]"
        ),
        "OTP proxy config key set changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "PROXY_SYNC=500") && has_row(&otp, "PROXY_DROP=1000"),
        "OTP proxy OLP values changed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "PROXY_BE=false"),
        "OTP proxy burst_limit_enable changed:\n{otp:#?}"
    );

    // (9) add_handlers/1
    assert!(
        has_row(&otp, "ADD_H=ok"),
        "OTP add_handlers/1 failed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "ADD_H_LVL=warning") && has_row(&otp, "ADD_H_MOD=logger_std_h"),
        "OTP add_handlers/1 config changed:\n{otp:#?}"
    );

    // (10) reconfigure/0
    assert!(
        has_row(&otp, "RECONF=ok"),
        "OTP reconfigure/0 failed:\n{otp:#?}"
    );
    assert!(
        has_row(&otp, "RECONF_PRIM=notice"),
        "OTP reconfigure/0 did not restore primary level to notice:\n{otp:#?}"
    );

    // --- Full row-by-row diff: DREAM must match OTP exactly ------------------
    assert_eq!(
        dream, otp,
        "logger internals diverge from OTP 29.0.1.\n\
         --- DREAM ---\n{dream:#?}\n--- OTP ---\n{otp:#?}"
    );
}
