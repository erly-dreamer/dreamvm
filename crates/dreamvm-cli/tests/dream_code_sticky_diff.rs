//! Differential pin for the sticky-directory code-loading contract on DREAM vs
//! the pinned OTP 29.0.1.
//!
//! ## The gap this guards
//!
//! OTP refuses to (re)load a module that lives in a sticky directory: an
//! ordinary `code:load_binary/3` / `code:load_file/1` of a sticky-flagged,
//! already-loaded module returns `{error, sticky_directory}` (the kernel/stdlib
//! ebins are stuck during `code_server` init so the OTP system modules cannot be
//! clobbered at runtime; `code:stick_dir/1` and `code:stick_mod/1` extend the
//! same protection to user modules). DREAM tracked the per-module sticky flag
//! (`code:is_sticky/1`, `code:stick_dir/1`) but NEVER consulted it on the load
//! path, so every load went through -- `{module, M}` where OTP says
//! `{error, sticky_directory}`. Two coupled divergences surfaced by a
//! differential sweep:
//!
//!  1. `code:load_binary/3`, `code:load_file/1` and `code:load_abs/1` did not
//!     reject a sticky module. OTP's `code_server.erl` `do_load_binary/4` /
//!     `try_finish_module_2` checks `is_sticky(Mod, Db)` first and returns
//!     `{error, sticky_directory}` for a loaded sticky module.
//!  2. `code:stick_mod/1` / `code:unstick_mod/1` fell through to the Erlang
//!     `code.erl`, which wrote the real `code_server` gen_server's `?moddb` ETS
//!     -- a store DREAM's native `code:is_sticky/1` / load-path intercepts never
//!     read. So `code:stick_mod(M)` returned `true` yet `code:is_sticky(M)`
//!     still answered `false`: two parallel sticky stores that did not agree.
//!     Routing them to the same Rust `CodeServer.sticky_modules` the native
//!     intercepts consult makes `stick_mod` -> `is_sticky` -> load-rejection a
//!     single coherent story.
//!
//! Note the precise OTP boundary (differential-verified, see the BATTERY): a
//! sticky-flagged but NOT-yet-loaded module loads cleanly (the first load is
//! allowed; `is_sticky/1` is `module_loaded andalso flagged`). Only a reload of
//! an already-loaded sticky module is rejected.
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full DREAM runtime to execute an escript (compiling tiny
//! modules in-process) plus the OTP reference. Heavier than the default unit
//! loop; run with
//! `cargo test -p dreamvm-cli --test dream_code_sticky_diff -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
}

fn run_bounded(mut cmd: Command, wall: Duration) -> Run {
    let start = Instant::now();
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bounded command");

    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll bounded command") {
            Some(_) => break,
            None if start.elapsed() >= wall => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
    }
}

/// Keep only the `label => value` contract lines, dropping the `error_logger`
/// "Can't load module ... resides in sticky dir" ERROR REPORT that OTP's
/// `code_server` emits to stdout when it refuses a sticky load. That report is a
/// log message, not part of the return-value contract DREAM must match (DREAM
/// routes the same event through `tracing`, not the script's stdout); comparing
/// only the `=>` lines pins the return values without coupling to OTP's logger
/// formatting.
fn contract_lines(s: &str) -> String {
    let mut out: Vec<&str> = s.lines().filter(|l| l.contains(" => ")).collect();
    out.push(""); // trailing newline parity
    out.join("\n")
}

/// The probe compiles tiny real `.beam` modules in-process (`compile:forms/2`
/// over `erl_scan`/`erl_parse` output -- a real `.beam` fixture, ADR 0008) and
/// drives the sticky load-path contract. Each line prints `label => value`;
/// the OTP reference and DREAM must agree byte-for-byte.
///
/// Failing-first (pre-fix) DREAM output, for the record:
///   - `reload.sticky => {module, M}`       (should be `{error, sticky_directory}`)
///   - `is_sticky.after_stick_mod => false` (should be `true`)
///   - `load_file.sticky => {module, M}`    (should be `{error, sticky_directory}`)
const BATTERY: &str = r#"#!/usr/bin/env escript
%%! -noshell
main(_) ->
    %% A fresh dynamic module, loaded once.
    M = mod("stk"),
    pp("load.v1", element(1, code:load_binary(M, "m.beam", cv(M, 1)))),
    pp("is_sticky.fresh", code:is_sticky(M)),

    %% stick_mod must drive the SAME store code:is_sticky/1 reads.
    pp("stick_mod", code:stick_mod(M)),
    pp("is_sticky.after_stick_mod", code:is_sticky(M)),

    %% A reload of a loaded sticky module is rejected.
    pp("reload.sticky", code:load_binary(M, "m.beam", cv(M, 2))),
    %% The old code is still callable (the reload never installed v2).
    pp("call.still_v1", M:v()),

    %% unstick_mod clears it; the reload then succeeds.
    pp("unstick_mod", code:unstick_mod(M)),
    pp("is_sticky.after_unstick", code:is_sticky(M)),
    pp("reload.after_unstick", element(1, code:load_binary(M, "m.beam", cv(M, 3)))),

    %% stick_dir + load_file path (the other load entry point). The module must
    %% be LOADED before sticking for the reload to be rejected (is_sticky is
    %% `module_loaded andalso flagged`); a first load of a flagged-but-unloaded
    %% module is allowed.
    M2 = mod("sdf"),
    Dir = make_beam_on_disk(M2),
    pp("load_file.first", element(1, code:load_file(M2))),
    pp("stick_dir", code:stick_dir(Dir)),
    pp("load_file.sticky", code:load_file(M2)),
    pp("unstick_dir", code:unstick_dir(Dir)),
    pp("load_file.after_unstick", element(1, code:load_file(M2))),

    %% A sticky-flagged but NOT-loaded module loads cleanly (first load OK).
    M3 = mod("frs"),
    pp("stick_mod.unloaded", code:stick_mod(M3)),
    pp("is_sticky.unloaded", code:is_sticky(M3)),
    pp("first_load.flagged", element(1, code:load_binary(M3, "m.beam", cv(M3, 1)))),

    %% An auto-loaded stdlib module (callable via dispatch, not registered in the
    %% code-server `curr` slot): stick_mod + is_sticky + a reload refusal must
    %% still agree. This is the module_loaded-union facet -- DREAM's registry
    %% `curr`-slot view alone does not see `lists`, so `is_sticky` has to consult
    %% the wider union the way OTP's `module_loaded` does.
    {lists, ListsBin, _} = code:get_object_code(lists),
    pp("lists.stick_mod", code:stick_mod(lists)),
    pp("lists.is_sticky", code:is_sticky(lists)),
    pp("lists.reload", code:load_binary(lists, "lists.beam", ListsBin)),
    pp("lists.unstick", code:unstick_mod(lists)),
    pp("lists.is_sticky.after", code:is_sticky(lists)),
    ok.

mod(P) ->
    list_to_atom(P ++ "_" ++ integer_to_list(erlang:unique_integer([positive]))).

cv(M, V) ->
    Src = lists:flatten(
        io_lib:format("-module(~w).\n-export([v/0]).\nv() -> ~w.\n", [M, V])),
    {ok, Tk, _} = erl_scan:string(Src),
    Forms = sf(Tk),
    AS = [begin {ok, F} = erl_parse:parse_form(T), F end || T <- Forms],
    {ok, M, Bin} = compile:forms(AS, [binary]),
    Bin.

make_beam_on_disk(M) ->
    Bin = cv(M, 1),
    Dir = filename:join(
        ["/tmp",
         "dream_sticky_" ++ integer_to_list(erlang:unique_integer([positive]))]),
    ok = filelib:ensure_dir(filename:join(Dir, "x")),
    File = filename:join(Dir, atom_to_list(M) ++ ".beam"),
    ok = file:write_file(File, Bin),
    code:add_patha(Dir),
    Dir.

sf(T) -> sf(T, [], []).
sf([], _, A) -> lists:reverse(A);
sf([{dot, _} = D | R], C, A) -> sf(R, [], [lists:reverse([D | C]) | A]);
sf([X | R], C, A) -> sf(R, [X | C], A).

pp(L, V) -> io:format("~s => ~p~n", [L, V]).
"#;

#[test]
#[ignore = "boots the full DREAM runtime to run an escript; run with --ignored"]
fn code_sticky_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: code_sticky_matches_otp requires mise OTP 29.0.1");
        return;
    };

    let script_path =
        std::env::temp_dir().join(format!("dream_code_sticky_{}.escript", std::process::id()));
    std::fs::write(&script_path, BATTERY).expect("write sticky .escript");

    // Reference: pinned OTP escript. The sticky-dir ERROR REPORTs OTP emits to
    // stderr are not part of the return-value contract; only stdout is compared.
    let mut sys = Command::new(otp_root.join("bin").join("escript"));
    sys.arg(&script_path);
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(!reference.timed_out, "OTP escript timed out");
    assert_eq!(
        reference.code, 0,
        "OTP escript stderr:\n{}",
        reference.stderr
    );

    // DREAM running the same escript through its own runtime.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("escript")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));
    let _ = std::fs::remove_file(&script_path);

    assert!(
        !actual.timed_out,
        "dream escript timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dream escript stderr:\n{}", actual.stderr);

    // The exact OTP contract (asserted directly so a reference drift is caught,
    // not just a DREAM-vs-reference equality).
    for needle in [
        "reload.sticky => {error,sticky_directory}",
        "is_sticky.after_stick_mod => true",
        "call.still_v1 => 1",
        "load_file.sticky => {error,sticky_directory}",
        "is_sticky.unloaded => false",
        "first_load.flagged => module",
        "lists.is_sticky => true",
        "lists.reload => {error,sticky_directory}",
    ] {
        assert!(
            reference.stdout.contains(needle),
            "OTP reference missing expected line `{needle}`:\n{}",
            reference.stdout
        );
    }

    assert_eq!(
        contract_lines(&actual.stdout),
        contract_lines(&reference.stdout),
        "DREAM sticky-load output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout,
        actual.stdout
    );
}
