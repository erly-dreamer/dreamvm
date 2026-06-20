//! Differential battery (ADR 0008) for the live `logger` *handler runtime* vs
//! OTP 29.0.1 -- the layer beneath the formatter/filter/level surface that
//! `dream_logger_surface_diff` already pins.
//!
//! ## What this pins and why
//!
//! DREAM runs OTP's own `logger.beam` / `logger_std_h.beam` /
//! `logger_h_common.beam` / `logger_olp.beam` / `logger_disk_log_h.beam`
//! bytecode and installs itself only as an *additive* handler
//! (`dream_ring_buffer`, the option-(a) refactor -- see
//! `crates/dreamvm-logging`). The handler *runtime* -- the callback contract a
//! user handler observes, the file output / rotation `logger_std_h` produces,
//! and the disk_log wrap-log `logger_disk_log_h` produces -- is therefore
//! byte-faithful *by construction* only if DREAM's VM primitives (process
//! machinery, file BIFs, persistent_term, timers) drive that bytecode exactly
//! as C BEAM does. This battery is the standing proof, run once per probe
//! through one escript on each VM:
//!
//! 1. **Custom `logger_handler` callback contract.** A handler whose callback
//!    module is the escript itself (`?MODULE`) is added, fed real events, has
//!    its config updated, and is removed. Each callback echoes back the load-
//!    bearing shape it received: `adding_handler/1` / `removing_handler/1` see
//!    the full handler-config key set; `log/2` receives the `#{level, msg,
//!    meta}` `LogEvent` (asserted via its level, msg-shape, and sorted meta
//!    keys) plus a `Config` carrying `id` + `module`; `changing_config/3` sees
//!    `{update, OldLevel, NewLevel}`.
//! 2. **`logger_std_h` file output.** A `{type, {file, _}}` handler writes five
//!    events; the file bytes + resolved `config.type` are diffed.
//! 3. **`logger_std_h` size rotation.** `max_no_bytes` + `max_no_files` armed,
//!    50 events; the resulting `rot.log` + `rot.log.0..2` file set and each
//!    file's byte size are diffed (the wrap-log algorithm in `logger_h_common`
//!    running on DREAM's file BIFs).
//! 4. **`logger_disk_log_h` wrap log.** A `type => wrap` disk_log handler
//!    writes 20 events; the `dl.1` / `dl.idx` / `dl.siz` file set + sizes and
//!    the resolved `config.type` are diffed (OTP's `disk_log` running on DREAM).
//!
//! The overload-protection mode machinery (`logger_olp` sync/drop/flush under a
//! burst) is exercised by `crates/dreamvm-logging/tests/logger_olp_smoke.rs`
//! (its BIF primitives) and is functionally correct here (the handler survives
//! and renders every event); the *drop accounting under a fixed-time flood*
//! differs only because DREAM's interpreted dispatch is the documented
//! substrate perf ceiling (ADR 0017/0018), not a handler-runtime defect, so it
//! is deliberately not asserted as a byte diff -- a perf gap is not a
//! correctness divergence and pinning a drop count would pin the perf cliff.
//!
//! ## Normalisation
//!
//! The only per-run nondeterminism the diffed lines carry is the escript module
//! name's per-run timestamp suffix (`battery_escript__escript__<ts>`), which
//! appears in the `log/2` callback's `Config.module` field (it is `?MODULE`).
//! `collapse_escript_modules` scrubs it to `MOD` on both sides; it is not a
//! BEAM-compat observable.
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

/// One escript exercising the whole handler runtime. The escript module itself
/// is the custom `logger_handler` callback module (its `-export`ed
/// `adding_handler/1` etc.). Every observable is printed as a stable, line-keyed
/// row (`CB ...`, `STDH_*`, `ROTFILE ...`, `DL*`) using `~w` so no row wraps.
/// Takes a scratch directory as its single argument.
const PROBE: &str = r#"#!/usr/bin/env escript
%%! -noshell
-export([adding_handler/1, removing_handler/1, changing_config/3,
         filter_config/1, log/2]).

main([Dir]) ->
    logger:set_primary_config(level, all),
    custom_handler_contract(),
    std_h_file(Dir),
    std_h_rotation(Dir),
    disk_log_h(Dir),
    halt(0).

%% --- 1. custom handler (this escript module is the callback module) ----------
adding_handler(Config) ->
    emit_cb("adding_handler", lists:sort(maps:keys(Config))),
    {ok, Config}.
removing_handler(Config) ->
    emit_cb("removing_handler", lists:sort(maps:keys(Config))),
    ok.
changing_config(SetOrUpdate, Old, New) ->
    emit_cb("changing_config",
            {SetOrUpdate, maps:get(level, Old, undef), maps:get(level, New, undef)}),
    {ok, New}.
filter_config(Config) -> Config.
log(LogEvent, Config) ->
    LevelKey = case maps:is_key(level, LogEvent) of
                   true -> has_level; false -> no_level end,
    MsgShape = case maps:get(msg, LogEvent, undefined) of
                   {string, _} -> string;
                   {report, _} -> report;
                   {Fmt, _} when is_list(Fmt) -> format;
                   _ -> other
               end,
    MetaKeys = lists:sort(maps:keys(maps:get(meta, LogEvent, #{}))),
    emit_cb("log",
            {maps:get(level, LogEvent, undefined), LevelKey, MsgShape, MetaKeys,
             maps:get(id, Config, undefined), maps:get(module, Config, undefined)}),
    ok.

emit_cb(What, Data) ->
    case whereis(cb_parent) of
        undefined -> ok;
        P -> P ! {cb, What, Data}
    end.

drain_cb() ->
    receive {cb, What, Data} ->
        io:format("CB ~s ~w~n", [What, Data]), drain_cb()
    after 800 -> ok end.

custom_handler_contract() ->
    register(cb_parent, self()),
    ok = logger:add_handler(cust, ?MODULE, #{level => all, config => #{tag => probe}}),
    logger:log(error, "custom ~p", [world], #{custom_meta => 42}),
    logger:log(info, #{what => started}),
    logger:update_handler_config(cust, level, info),
    logger:remove_handler(cust),
    drain_cb(),
    unregister(cb_parent).

%% --- 2. logger_std_h file output --------------------------------------------
std_h_file(Dir) ->
    File = filename:join(Dir, "stdh.log"),
    Cfg = #{config => #{type => {file, File}, filesync_repeat_interval => no_repeat},
            formatter => {logger_formatter, #{single_line => true, template => [msg, "\n"]}},
            level => all},
    io:format("STDH_ADD=~p~n", [logger:add_handler(stdh, logger_std_h, Cfg)]),
    [ logger:notice("line ~p", [N]) || N <- lists:seq(1, 5) ],
    timer:sleep(250), logger_std_h:filesync(stdh), timer:sleep(120),
    {ok, Bin} = file:read_file(File),
    io:format("STDH_CONTENT=~w~n", [Bin]),
    {ok, C} = logger:get_handler_config(stdh),
    io:format("STDH_TYPE=~p~n", [maps:get(type, maps:get(config, C))]),
    logger:remove_handler(stdh).

%% --- 3. logger_std_h size rotation ------------------------------------------
std_h_rotation(Dir) ->
    File = filename:join(Dir, "rot.log"),
    Cfg = #{config => #{type => {file, File}, max_no_bytes => 200, max_no_files => 3,
                        filesync_repeat_interval => no_repeat},
            formatter => {logger_formatter, #{single_line => true, template => [msg, "\n"]}},
            level => all},
    logger:add_handler(rot, logger_std_h, Cfg),
    [ logger:notice("rotation-line-number-~4..0b", [N]) || N <- lists:seq(1, 50) ],
    timer:sleep(400), logger_std_h:filesync(rot), timer:sleep(200),
    Files = lists:sort(filelib:wildcard(File ++ "*")),
    [ io:format("ROTFILE ~s ~p~n", [filename:basename(F), filelib:file_size(F)])
      || F <- Files ],
    logger:remove_handler(rot).

%% --- 4. logger_disk_log_h wrap log ------------------------------------------
disk_log_h(Dir) ->
    File = filename:join(Dir, "dl"),
    Cfg = #{config => #{file => File, type => wrap, max_no_bytes => 4096, max_no_files => 3},
            formatter => {logger_formatter, #{single_line => true, template => [msg, "\n"]}},
            level => all},
    io:format("DL_ADD=~p~n", [logger:add_handler(dl, logger_disk_log_h, Cfg)]),
    [ logger:notice("disklog ~p", [N]) || N <- lists:seq(1, 20) ],
    timer:sleep(300), logger_disk_log_h:filesync(dl), timer:sleep(200),
    Files = lists:sort(filelib:wildcard(File ++ "*")),
    [ io:format("DLFILE ~s ~p~n", [filename:basename(F), filelib:file_size(F)])
      || F <- Files ],
    {ok, C} = logger:get_handler_config(dl),
    io:format("DL_TYPE=~p~n", [maps:get(type, maps:get(config, C))]),
    logger:remove_handler(dl).
"#;

fn write_probe() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!(
        "dream-logger-handler-runtime-{}-{nanos}.escript",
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

/// Collapse the per-run escript module name (the `log/2` callback's
/// `Config.module` field via `?MODULE`) to `MOD`. The escript module name is
/// derived from the temp filename and so differs per run (pid + nanos); when
/// the filename contains characters that need atom-quoting (e.g. the hyphens in
/// `dream-logger-handler-runtime-<pid>-<nanos>_escript__escript__<n>`) it prints
/// as a `'...'`-quoted atom, so the whole quoted token must be scrubbed, not
/// just the `_escript__escript__<n>` suffix.
fn collapse_escript_modules(out: &str) -> String {
    const MARK: &str = "_escript__escript__";
    let mut s = String::with_capacity(out.len());
    let mut rest = out;
    while let Some(idx) = rest.find(MARK) {
        // Quoted form: the module renders as `'...MARK...'`. If the byte before
        // the token start is a single quote, swallow the whole quoted atom.
        let unquoted_start = rest[..idx]
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
            .map(|p| p + 1)
            .unwrap_or(0);
        let quoted = unquoted_start > 0 && rest.as_bytes()[unquoted_start - 1] == b'\'';
        let (start, after) = if quoted {
            // Consume through the closing quote.
            let close = rest[idx + MARK.len()..]
                .find('\'')
                .map(|rel| idx + MARK.len() + rel + 1)
                .unwrap_or(rest.len());
            (unquoted_start - 1, close)
        } else {
            // Bare atom: consume the trailing digits/underscores of the suffix.
            let tail = &rest[idx + MARK.len()..];
            let consumed = tail
                .find(|c: char| !(c.is_ascii_digit() || c == '_'))
                .unwrap_or(tail.len());
            (unquoted_start, idx + MARK.len() + consumed)
        };
        s.push_str(&rest[..start]);
        s.push_str("MOD");
        rest = &rest[after..];
    }
    s.push_str(rest);
    s
}

/// Keep only the stable, line-keyed observable rows (callback echoes, std_h
/// file/rotation rows, disk_log rows), then scrub the escript-module suffix.
/// Boot/trace noise on either VM is dropped so the diff is on the contract.
fn observable_rows(out: &str) -> Vec<String> {
    let scrubbed = collapse_escript_modules(out);
    scrubbed
        .lines()
        .filter(|l| {
            l.starts_with("CB ")
                || l.starts_with("STDH_")
                || l.starts_with("ROTFILE ")
                || l.starts_with("DL_")
                || l.starts_with("DLFILE ")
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
    observable_rows(&combined)
}

#[test]
fn dream_logger_handler_runtime_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: dream_logger_handler_runtime_matches_otp requires mise OTP 29.0.1");
        return;
    };
    let script = write_probe();

    let otp_dir = tempdir("otp");
    let dream_dir = tempdir("dream");

    let otp = run(
        Command::new(otp_bin(&otp_root, "escript"))
            .arg(&script)
            .arg(&otp_dir),
        "OTP escript",
    );
    let dream = run(
        Command::new(dream_bin())
            .arg("escript")
            .arg(&script)
            .arg(&dream_dir)
            .env("DREAM_LOG", "off")
            .env("RUST_LOG", "off"),
        "dream escript",
    );

    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_dir_all(&otp_dir);
    let _ = std::fs::remove_dir_all(&dream_dir);

    // Sanity-pin the OTP reference so a broken install cannot pass a vacuous
    // diff: the custom-handler callback contract + the std_h/disk_log shapes
    // must all be present on OTP first.
    let otp_has = |needle: &str| otp.iter().any(|l| l.contains(needle));
    assert!(
        otp_has("CB adding_handler [config,filter_default,filters,formatter,id,level,module]"),
        "OTP reference: custom handler adding_handler config keys changed:\n{otp:#?}"
    );
    assert!(
        otp_has("CB log {error,has_level,format,[custom_meta,gl,pid,time],cust,MOD}"),
        "OTP reference: log/2 LogEvent contract for a format msg changed:\n{otp:#?}"
    );
    assert!(
        otp_has("CB log {info,has_level,report,[gl,pid,time],cust,MOD}"),
        "OTP reference: log/2 LogEvent contract for a report msg changed:\n{otp:#?}"
    );
    assert!(
        otp_has("CB changing_config {update,all,info}"),
        "OTP reference: changing_config/3 contract changed:\n{otp:#?}"
    );
    assert!(
        otp.iter().any(|l| l == "STDH_TYPE=file"),
        "OTP reference: logger_std_h resolved config.type changed:\n{otp:#?}"
    );
    assert!(
        otp.iter().any(|l| l == "ROTFILE rot.log.2 208"),
        "OTP reference: logger_std_h rotation file set / sizes changed:\n{otp:#?}"
    );
    assert!(
        otp.iter().any(|l| l == "DL_TYPE=wrap") && otp.iter().any(|l| l == "DLFILE dl.idx 18"),
        "OTP reference: logger_disk_log_h wrap-log file set changed:\n{otp:#?}"
    );

    // The full set of handler-runtime observables must match OTP, row for row,
    // in order. Any divergence in the callback contract, the std_h file/rotation
    // bytes, or the disk_log file set fails here with both sides dumped.
    assert_eq!(
        dream, otp,
        "logger handler runtime diverges from OTP 29.0.1.\n\
         --- DREAM ---\n{dream:#?}\n--- OTP ---\n{otp:#?}"
    );
}

/// A unique scratch directory under the system temp dir, created fresh.
fn tempdir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dream-logger-hrt-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&p).expect("create scratch dir");
    p
}
