//! Differential end-to-end test of a real Elixir web stack -- `Plug` + `Bandit`
//! over plain HTTP/1.1 -- the layer BENEATH Phoenix.
//!
//! The committed fixture (`tests/fixtures/plug_bandit`) is a minimal mix app: a
//! `Plug.Router` (plain-text GET, JSON GET, body-echoing POST, query reflector,
//! custom status + header, chunked transfer-encoding, default 404) served by
//! `Bandit` on a loopback ephemeral port. `driver.exs` boots the app, discovers
//! the bound port, and drives a fixed battery of real HTTP/1.1 requests against
//! itself over raw `gen_tcp` (the client side exercises the inet/socket BIF
//! path directly -- the `decode_packet` / packet-framing / active-socket fixes
//! have a real consumer here), printing one normalized `LABEL=VALUE` line per
//! probe.
//!
//! The test runs `driver.exs` under both the pinned OTP `elixir` and `dream
//! mix`, then byte-compares the probe lines. The HTTP response (status,
//! normalized headers, body, chunked encoding, keep-alive) is the contract.
//! JSON-body probes compare the DECODED structure (canonical sorted pairs),
//! not the textual key order -- small-map key order is OTP-undefined
//! (`maps:to_list/1`: "the order ... is not defined"), so DREAM's
//! deterministic term-order serialization is a valid, additive choice.
//!
//! ## Known gap (filed, not yet fixed)
//!
//! On DREAM, `Application.stop/1` HANGS while tearing down the
//! Bandit/ThousandIsland listener supervision tree (the boot driver then trips
//! "run queue drained while boot driver still alive" and exits 3). A plain
//! supervised `gen_tcp` listen-socket close does NOT wedge, so the bug is
//! specific to the ThousandIsland graceful-drain shutdown sequence. `driver.exs`
//! therefore `System.halt/0`s directly instead of stopping the app -- the same
//! way an OTP escript exit tears the node down -- so the request/response cycle
//! is still exercised. Tracked in `docs/process/backlog.md`.
//!
//! ## Gating
//!
//! Runs in the DEFAULT suite (no `#[ignore]`): heavy (provisions deps
//! offline and `mix compile`s Plug+Bandit, then boots the server under both
//! VMs -- tens of seconds), with a scoped nextest slow-timeout override in
//! `.config/nextest.toml` so narrow CI runners get headroom. Run alone:
//!
//! ```text
//! cargo test -p dreamvm-cli --test dream_plug_bandit_diff
//! ```
//!
//! Requires a seeded local hex cache; on a fresh box or CI runner:
//!
//! ```text
//! mise exec -- bash scripts/seed-hex-fixtures.sh
//! ```
//!
//! Self-skips when the reference OTP or Elixir installation is unavailable.

mod support;

use support::{elixir_root, otp_root};

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The DREAM binary under test.
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// The committed fixture project root.
fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("plug_bandit")
}

/// Recursively copy `src` into `dst`, skipping `_build`/`deps` (each temp dir
/// provisions its own offline via `mix deps.get` against the pinned `mix.lock`).
fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("create dst dir");
    for entry in std::fs::read_dir(src).expect("read_dir src") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        if name == "_build" || name == "deps" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_tree(&from, &to);
        } else {
            std::fs::copy(&from, &to).expect("copy file");
        }
    }
}

fn prepend_path(dirs: &[PathBuf]) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut joined: Vec<PathBuf> = dirs.to_vec();
    joined.extend(std::env::split_paths(&existing));
    std::env::join_paths(joined).expect("join PATH")
}

struct Run {
    stdout: String,
    stderr: String,
    code: i32,
    timed_out: bool,
    elapsed: Duration,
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
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        code: out.status.code().unwrap_or(-1),
        timed_out,
        elapsed: start.elapsed(),
    }
}

/// Extract the probe lines (`LABEL.field=...`) in order, dropping banner /
/// warning noise so the comparison is over the contract only.
fn probe_lines(stdout: &str) -> Vec<&str> {
    const LABELS: [&str; 8] = [
        "root.",
        "json.",
        "query.",
        "teapot.",
        "missing.",
        "chunked.",
        "echo.",
        "keepalive.",
    ];
    stdout
        .lines()
        .filter(|l| LABELS.iter().any(|p| l.starts_with(p)))
        .collect()
}

#[test]
fn dream_plug_bandit_http_cycle_matches_oracle() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. Six legs run sequentially -- `provision` is two
    // `mix` calls and it runs for both the oracle tree and the DREAM tree -- so
    // what has to fit under the cap is their SUM. The cap is the scoped one in
    // `.config/nextest.toml`, not the 180s default, for the reason below.
    //
    // These budgets are sized from a SATURATED host, because that is the one
    // the test runs on and the difference is not a margin, it is an order of
    // magnitude. Debug build, arena collector with the JIT on
    // (`dreamvm-cli` defaults to `unsafe-arena` + `unsafe-jit`), per leg:
    //
    //                    isolated   saturated
    //   mix deps.get       0.5-1.1s     29.6s
    //   mix compile        3.0-3.6s    150.1s
    //   oracle mix run       0.5s        19.8s
    //   DREAM run           22.0s       113.9s
    //   whole test          30.9s    254.5s / 409.5s
    //
    // Saturated means 48 spinning processes plus a sibling lane's `rustc` on 32
    // cores, load average 37-62; two runs, the worse of each pair above. That is
    // this pool's normal condition, and it is where the previous 15s toolchain
    // constant failed: `mix compile` beat it by 10x. The isolated column is what
    // the earlier 660s -> 155s resize was sized against -- its recorded numbers
    // (0.70s, 4.9s, 0.70s, 5.3s, 0.90s, 30.4s; 44.5s total) match the isolated
    // column, not either saturated one.
    //
    // Each budget below is about 1.5x its saturated worst case. A `mix` leg that
    // is mostly Elixir and BEAM startup is what contention hurts most, which is
    // why the cheapest leg in isolation moves the furthest under load.
    //
    // Verified at these budgets on a harsher host still -- load average peaking
    // at 125 on 32 cores -- where the whole test took 497.6s and no leg's
    // deadline fired.
    //
    // Only the DREAM run executes on DREAM's interpreter, so only it takes
    // `scaled`, which carries the debug-vs-release build factor.
    // `timeout_scale` deliberately does NOT cover host load -- that is
    // `DREAM_TEST_TIMEOUT_SCALE`'s job -- and nothing in this workspace's sweeps
    // sets it, so the load factor has to live in the constants for the flat legs
    // regardless.
    const DEPS_GET_TIMEOUT: Duration = Duration::from_secs(45);
    const COMPILE_TIMEOUT: Duration = Duration::from_secs(225);
    const ORACLE_RUN_TIMEOUT: Duration = Duration::from_secs(30);
    let dream_timeout = support::scaled(Duration::from_secs(17));

    let scratch = support::tempdir("plug-bandit");

    let elixir_bin = elixir_root.join("bin");

    // Provision (deps.get) + compile each temp dir offline with the OTP
    // toolchain. The compiled `.beam` set is VM-agnostic and is the thing under
    // test on DREAM's side -- ADR 0012: DREAM runs Elixir's own compiled .beam
    // set on its VM. Compiling Plug/Bandit under DREAM's `mix compile` is a
    // separate (slow) concern; this test pins the *runtime* HTTP cycle, so both
    // sides run pre-compiled beams and DREAM only executes them.
    let mix = |dir: &Path, args: &[&str], wall: Duration| -> Run {
        let mut cmd = Command::new(elixir_bin.join("elixir"));
        cmd.arg(elixir_bin.join("mix"))
            .args(args)
            .current_dir(dir)
            .env(
                "PATH",
                prepend_path(&[otp_root.join("bin"), elixir_root.join("bin")]),
            )
            .env("ELIXIR_ERL_OPTIONS", "+fnu")
            .env("HEX_OFFLINE", "1")
            .env("MIX_ENV", "dev");
        run_bounded(cmd, wall)
    };
    let provision = |dir: &Path| {
        for (args, wall) in [
            (["deps.get"].as_slice(), DEPS_GET_TIMEOUT),
            (["compile"].as_slice(), COMPILE_TIMEOUT),
        ] {
            let run = mix(dir, args, wall);
            assert!(
                !run.timed_out && run.code == 0,
                "offline `mix {}` failed (code {}, timed_out {}):\nstdout:\n{}\nstderr:\n{}\n\
                 (the Hex cache must contain the `mix.lock`-pinned deps; run \
                 `mise exec -- bash scripts/seed-hex-fixtures.sh` from the workspace root \
                 while online)",
                args.join(" "),
                run.code,
                run.timed_out,
                run.stdout,
                run.stderr
            );
        }
    };

    // --- oracle: pinned Elixir + OTP via bin/elixir + bin/mix ---
    let oracle_dir = scratch.join("oracle");
    copy_tree(&fixture_root(), &oracle_dir);
    provision(&oracle_dir);

    let mut oracle_cmd = Command::new(elixir_bin.join("elixir"));
    oracle_cmd
        .arg(elixir_bin.join("mix"))
        .args(["run", "driver.exs"])
        .current_dir(&oracle_dir)
        .env(
            "PATH",
            prepend_path(&[otp_root.join("bin"), elixir_root.join("bin")]),
        )
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("HEX_OFFLINE", "1")
        .env("MIX_ENV", "dev");
    let oracle = run_bounded(oracle_cmd, ORACLE_RUN_TIMEOUT);
    assert!(
        !oracle.timed_out,
        "oracle mix run timed out after {:?}; stderr:\n{}",
        oracle.elapsed, oracle.stderr
    );
    assert_eq!(
        oracle.code, 0,
        "oracle mix run failed (code {}):\nstdout:\n{}\nstderr:\n{}",
        oracle.code, oracle.stdout, oracle.stderr
    );
    let oracle_probes = probe_lines(&oracle.stdout);
    assert!(
        !oracle_probes.is_empty(),
        "oracle emitted no probe lines:\n{}",
        oracle.stdout
    );

    // --- DREAM: consume the same pinned Elixir .beam set on DREAM's VM ---
    let dream_dir = scratch.join("dream");
    copy_tree(&fixture_root(), &dream_dir);
    provision(&dream_dir);

    let mut dream_cmd = Command::new(dream_bin());
    dream_cmd
        .args(["mix", "run", "driver.exs"])
        .current_dir(&dream_dir)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("HEX_OFFLINE", "1")
        .env("MIX_ENV", "dev")
        .env("RUST_LOG", "off");
    let dream = run_bounded(dream_cmd, dream_timeout);
    assert!(
        !dream.timed_out,
        "dreamvm mix run timed out after {:?}; stderr:\n{}\nstdout:\n{}",
        dream.elapsed, dream.stderr, dream.stdout
    );
    assert_eq!(
        dream.code, 0,
        "dreamvm mix run failed (code {}):\nstdout:\n{}\nstderr:\n{}",
        dream.code, dream.stdout, dream.stderr
    );
    let dream_probes = probe_lines(&dream.stdout);

    // The HTTP request/response cycle is the contract -- it must match OTP
    // byte-for-byte across every probe.
    assert_eq!(
        dream_probes, oracle_probes,
        "DREAM Plug+Bandit HTTP cycle diverged from the pinned OTP+Elixir oracle\n\
         DREAM stdout:\n{}\nOracle stdout:\n{}",
        dream.stdout, oracle.stdout
    );

    // Sanity: the battery actually exercised the stack (catches a driver that
    // silently produced no requests).
    assert!(
        oracle_probes.iter().any(|l| l.starts_with("chunked.body="))
            && oracle_probes.contains(&"keepalive.both_ok=true"),
        "oracle battery missing chunked/keepalive probes:\n{}",
        oracle.stdout
    );
}
