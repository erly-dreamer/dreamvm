//! Differential pin for runtime module re-loading (meck-style code swap) on
//! DREAM vs the pinned OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! ## The bug this guards
//!
//! Repeatedly redefining the SAME module at runtime -- `Code.compile_string`
//! over a module that is already loaded, the mechanism meck / Mox-with-passthrough
//! and ExUnit's per-test module swaps all use -- silently failed on DREAM after
//! the FIRST redefinition. The second and later loads served the stale code.
//!
//! Root cause was a three-part code-loading divergence, all surfaced by a
//! telemetry+meck `mix test` suite (`tests/fixtures/telemock`):
//!
//!  1. `code:load_binary/3` (the primitive `Code.compile_string` ->
//!     `elixir_module` reaches) did NOT honour its `Purge=true` flag: when both
//!     the `current` and `old` generation slots were full it returned
//!     `{error, not_purged}` instead of purging the old generation first the way
//!     OTP's `code_server` does (`code_server.erl:323-329` `do_purge/1`). So the
//!     SECOND in-place reload never installed.
//!  2. `erlang:finish_loading/1` returned `ok` when the load could not commit
//!     (old slot occupied) instead of OTP's `{not_purged, [Module]}`
//!     (`erts/preloaded/src/erlang.erl` finish_loading/1 spec) -- a silent
//!     "load succeeded" lie that defeated `code_server`'s purge-and-retry.
//!  3. `erts_code_purger:purge/1` (the registered system process OTP code reaches
//!     via `erts_code_purger ! {purge, Mod, self(), Ref}`) had no live process to
//!     answer it in DREAM, so a direct call hung. DREAM now routes it -- and its
//!     `{WasOld, DidKill}` 2-tuple result -- to the same live-frame purge
//!     orchestrator as `code:purge/1`.
//!
//! The `telemock` mix suite is the integration fixture; this is the fast focused
//! differential that pins the individual gaps without booting ExUnit.
//!
//! ## Why `#[ignore]`
//!
//! Each run boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP
//! reference. Too heavy for the default `cargo test` inner loop; run with
//! `cargo test -p dreamvm-cli --test dream_code_reload_diff -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn mise_elixir_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/elixir/1.20.0-rc.6-otp-29");
    root.join("lib")
        .join("elixir")
        .join("ebin")
        .is_dir()
        .then_some(root)
}

/// PATH pinned to the explicit OTP 29.0.1 + Elixir 1.20.0-rc.6 install bins.
///
/// The pinned `bin/elixir` resolves `erl` from PATH (ERL_EXEC="erl"), so the
/// oracle must front-load the pinned `erl`. Without this the oracle silently
/// inherits whatever `erl`/`elixir` the ambient mise context resolves -- and
/// `mise exec elixir` from outside the project tree falls back to a GLOBAL
/// default (Elixir 1.19.4 / OTP 28), the WRONG oracle. Pin explicitly so no
/// ambient-PATH drift can swap the reference version under us.
fn oracle_path(otp_root: &Path, elixir_root: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![otp_root.join("bin"), elixir_root.join("bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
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

/// Each line prints `label => value`. The battery isolates the three
/// code-loading gaps. Failing-first (pre-fix) DREAM output, for the record:
///  - `reload.v0..v3` printed `0 1 1 1` (only the first redefinition took);
///  - `finish.not_purged` printed `ok` (should be `{not_purged, [Mod]}`);
///  - `purger.tuple` hung (no `erts_code_purger` process).
const BATTERY: &str = r#"
defmodule B do
  def p(label, val), do: IO.puts(label <> " => " <> inspect(val))
end

# Gap 1: repeated in-place redefinition of the SAME module. Each
# Code.compile_string must take effect (auto-purge the old generation).
defmodule Reload do
  def v, do: 0
end
B.p("reload.v0", Reload.v())
[{Reload, _}] = Code.compile_string("defmodule Reload do\n def v, do: 1\nend")
B.p("reload.v1", Reload.v())
[{Reload, _}] = Code.compile_string("defmodule Reload do\n def v, do: 2\nend")
B.p("reload.v2", Reload.v())
[{Reload, _}] = Code.compile_string("defmodule Reload do\n def v, do: 3\nend")
B.p("reload.v3", Reload.v())

# Gap 2: raw erlang:finish_loading/1 of a fresh version while the OLD slot is
# still occupied must report {not_purged, [Mod]}, NOT ok.
defmodule Np do
  def v, do: :a
end
[{Np, _}] = Code.compile_string("defmodule Np do\n def v, do: :b\nend")
# Now Np has current(:b) + old(:a). A finish_loading WITHOUT a purge is rejected.
[{Np, bin_c}] = Code.compile_string("defmodule NpTmp do\n def v, do: :c\nend") |> then(fn _ ->
  Code.compile_string("defmodule Np do\n def v, do: :c\nend")
end)
prep = :erlang.prepare_loading(Np, bin_c)
B.p("finish.not_purged", :erlang.finish_loading([prep]))

# Gap 3: erts_code_purger:purge/1 returns the {WasOld, DidKill} 2-tuple and
# frees the old generation (a direct call must not hang on a missing process).
defmodule Pg do
  def v, do: 1
end
[{Pg, _}] = Code.compile_string("defmodule Pg do\n def v, do: 2\nend")
B.p("purger.has_old", :erlang.check_old_code(Pg))
B.p("purger.tuple", :erts_code_purger.purge(Pg))
B.p("purger.after", :erlang.check_old_code(Pg))

# code:purge/1 keeps its bare-boolean shape (true iff a process was killed).
defmodule Cp do
  def v, do: 1
end
[{Cp, _}] = Code.compile_string("defmodule Cp do\n def v, do: 2\nend")
B.p("code_purge.bool", :code.purge(Cp))

# Gap 4: the prepared-code handle IS A REFERENCE.
#
# OTP declares `-opaque prepared_code() :: reference()` (erlang.erl:394), and
# erlang:load_module/2 -- which is OTP BYTECODE, not a BIF -- guards on exactly
# that: `Prep when erlang:is_reference(Prep)` (erlang.erl:7513). DREAM returned a
# `{'$dream_prepared_code', Mod, Beam}` TUPLE, so erlang:load_module/2 raised
# case_clause on DREAM where C BEAM returns {module, Mod}.
[{Lm, lm_bin}] = Code.compile_string("defmodule Lm do\n def v, do: 1\nend")
B.p("prepare_loading.is_ref", is_reference(:erlang.prepare_loading(Lm, lm_bin)))
B.p("load_module.ret", :erlang.load_module(Lm, lm_bin))
B.p("load_module.v", Lm.v())
"#;

#[test]
fn code_reload_matches_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: code_reload_matches_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    let script_path =
        std::env::temp_dir().join(format!("dream_code_reload_{}.exs", std::process::id()));
    std::fs::write(&script_path, BATTERY).expect("write reload .exs");

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
        .env("PATH", oracle_path(&otp_root, &elixir_root))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    // Generous caps: the scenario is eval-heavy (the erl_eval double-interp
    // tax makes the DREAM side ~15s in isolation) and full-workspace parallel
    // sweeps slow it 3x+ -- it deterministically blew a 40s cap at 30+
    // concurrent differential siblings (2/2 sweeps, 2026-07-11) while passing
    // alone. 10x-isolation headroom matches the sftp/bandit sibling precedent;
    // the scoped nextest override keeps the binary's hard cap above the sum.
    let reference = run_bounded(sys, Duration::from_secs(60));
    assert!(!reference.timed_out, "system elixir timed out");
    assert_eq!(
        reference.code, 0,
        "system elixir stderr:\n{}",
        reference.stderr
    );

    // DREAM consuming the same pinned Elixir ebins.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(150));
    let _ = std::fs::remove_file(&script_path);

    assert!(
        !actual.timed_out,
        "dreamvm elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm elixir stderr:\n{}", actual.stderr);

    // The exact OTP contract (also asserted directly so a reference drift is
    // caught, not just a DREAM-vs-reference equality).
    assert!(
        reference.stdout.contains("reload.v0 => 0")
            && reference.stdout.contains("reload.v1 => 1")
            && reference.stdout.contains("reload.v2 => 2")
            && reference.stdout.contains("reload.v3 => 3"),
        "unexpected OTP reload sequence:\n{}",
        reference.stdout
    );
    assert!(
        reference
            .stdout
            .contains("finish.not_purged => {:not_purged, [Np]}"),
        "unexpected OTP finish_loading shape:\n{}",
        reference.stdout
    );
    assert!(
        reference.stdout.contains("prepare_loading.is_ref => true")
            && reference
                .stdout
                .contains("load_module.ret => {:module, Lm}"),
        "unexpected OTP prepared-code contract (erlang.erl:394 / :7513):\n{}",
        reference.stdout
    );

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM code-reload output diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );
}
