//! KA-5: the REAL `application_controller` gen_server on the non-`--boot`
//! `dream erl` scripted paths.
//!
//! ## What this lane pins
//!
//! KA-5's DoD says: on a plain (non-`--boot`) `dream` run the registered
//! `application_controller` must be the REAL OTP gen_server -- a supervised pid
//! running `application_controller.beam`, NOT the retired Rust shim (ADR 0012).
//! The interactive `dream erl` REPL and the `dream elixir`/`dream escript`
//! launchers already boot it; the gap this lane caught is the SCRIPTED
//! `erl -noshell -eval` / `-run` / `-s` path of the `dream erl` SUBCOMMAND.
//!
//! OTP's `erl` always boots from a `.boot` script (`start.boot` by default),
//! which starts `kernel` and registers `application_controller`. A scripted
//! `erl -noshell -eval Expr` therefore runs with a live AC. DREAM's basename-
//! `erl` shim injects `-boot no_dot_erlang` when it sees `-eval`/`-run`/`-s`,
//! so it matches; but `dream erl` (the clap subcommand) bypassed that injection
//! and ran with NO boot -> `whereis(application_controller)` was `undefined`,
//! and `sys:get_state(application_controller)` raised `{noproc, ...}`. That is
//! a BEAM-compat divergence on a pure-Erlang scripted invocation.
//!
//! ## Method (differential, OTP is the oracle)
//!
//! The same `-eval` expression runs through OTP-29's `erl` and DREAM's
//! `dream erl`, each printing load-bearing observations as `KA5:key=term`
//! lines. The lines must match. Observations:
//!   - `ac_pid` -- `is_pid(whereis(application_controller))` (the real
//!     gen_server is registered, not the placeholder/shim).
//!   - `state_tag` -- `element(1, sys:get_state(application_controller))`
//!     (`sys:get_state` round-trips through the real gen_server; the tag is
//!     OTP's `#state{}` record name -- the Rust shim could not answer this).
//!   - `state_arity` -- the `#state{}` record tuple size (10 in OTP 29).
//!   - `set_get` -- an `application:set_env/3` + `application:get_env/2`
//!     round-trip through `ac_tab`.
//!   - `ensure` -- `application:ensure_all_started(stdlib)` returns `{ok, _}`.
//!   - `which_kernel` -- `kernel` appears in `application:which_applications/0`.
//!
//! ## Gating
//!
//! `#[ignore]` (spawns the heavyweight daemon); run with `--ignored`.
//! Skipped (clean) when the `mise`-pinned OTP 29.0.1 is not installed.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed.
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

/// The `-eval` expression both VMs evaluate. It probes the real AC and prints
/// `KA5:` lines. `halt()` closes the scripted run cleanly.
const PROBE: &str = "\
    io:format(\"KA5:ac_pid=~p~n\", [is_pid(whereis(application_controller))]),\
    io:format(\"KA5:state_tag=~p~n\", [element(1, sys:get_state(application_controller))]),\
    io:format(\"KA5:state_arity=~p~n\", [tuple_size(sys:get_state(application_controller))]),\
    ok = application:set_env(kernel, ka5_probe, smeg),\
    io:format(\"KA5:set_get=~p~n\", [application:get_env(kernel, ka5_probe)]),\
    {EnsTag, _} = application:ensure_all_started(stdlib),\
    io:format(\"KA5:ensure=~p~n\", [EnsTag]),\
    io:format(\"KA5:which_kernel=~p~n\", \
        [lists:keymember(kernel, 1, application:which_applications())]),\
    halt().";

/// Collect the `KA5:` observation lines, in order.
fn ka5_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter(|l| l.starts_with("KA5:"))
        .map(str::to_owned)
        .collect()
}

fn run_otp(otp_root: &Path) -> String {
    let out = Command::new(otp_bin(otp_root, "erl"))
        .arg("-noshell")
        .arg("-eval")
        .arg(PROBE)
        .output()
        .expect("spawn OTP erl");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn run_dream(otp_root: &Path) -> String {
    let out = Command::new(dream_bin())
        .arg("erl")
        .arg("-noshell")
        .arg("-eval")
        .arg(PROBE)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dream erl");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `dream erl -noshell -eval Expr` must boot the real `application_controller`
/// gen_server and match OTP-29 on every `KA5:` observation. RED before KA-5:
/// `dream erl` did not inject `-boot no_dot_erlang` for the scripted (`-eval`/
/// `-run`/`-s`) non-shell path, so the AC never started and the probe produced
/// a `{noproc, ...}` crash with no `KA5:` lines.
#[test]
#[ignore = "heavy: spawns the daemon; run with --ignored"]
fn dream_erl_scripted_boots_real_application_controller() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_erl_scripted_boots_real_application_controller needs mise OTP 29.0.1"
        );
        return;
    };

    let otp = ka5_lines(&run_otp(&otp_root));
    let dream = ka5_lines(&run_dream(&otp_root));

    // A no-output DREAM run (AC missing -> {noproc} crash) reds loudly against
    // the OTP oracle rather than passing an empty-vs-empty compare.
    assert!(
        !otp.is_empty(),
        "OTP oracle produced no KA5: lines -- the probe itself is broken"
    );
    assert!(
        !dream.is_empty(),
        "dream erl -noshell -eval produced NO KA5: lines -- the real \
         application_controller did not boot on the scripted path (the AC \
         gen_server is required for whereis/sys:get_state/get_env to answer)"
    );

    // The headline pins: the real AC is a live pid and its state is the OTP
    // `#state{}` record. The Rust shim (ADR 0012, retired) could never answer
    // `sys:get_state` with the `state`/arity-10 record shape.
    assert!(
        dream.contains(&"KA5:ac_pid=true".to_string()),
        "application_controller must be a live pid on dream erl -eval; got {dream:?}"
    );
    assert!(
        dream.contains(&"KA5:state_tag=state".to_string()),
        "sys:get_state(application_controller) must return the OTP #state{{}} \
         record (tag `state`); got {dream:?}"
    );

    // Full differential: every observation matches OTP-29 byte-for-byte.
    assert_eq!(
        dream, otp,
        "dream erl -noshell -eval must match OTP-29 on the real-AC probe.\n\
         DREAM: {dream:#?}\nOTP:   {otp:#?}"
    );
}
