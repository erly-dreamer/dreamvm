//! Differential pin for `code:delete/1` + auto-reload-on-next-call on DREAM vs
//! the pinned OTP 29.0.1 + Elixir 1.20.0-rc.6.
//!
//! ## The bug this guards (general mechanism, no protocol involved)
//!
//! `code:delete/1` makes a module's *current* code old: the next external call
//! to it finds no current code, raises `undef`, and the auto-load hook reloads
//! the module from the code path. If a NEWER `.beam` is now ahead on the path
//! (the exact shape Elixir's `Mix.Compilers.Protocol` uses: write the
//! consolidated beam, prepend its dir, `:code.purge` + `:code.delete`, let the
//! next call reload it), the new version takes over.
//!
//! DREAM broke this because `code:delete`/`code:purge` mutated only the
//! code-server registry and NEVER removed the module from the interpreter
//! dispatch table. After a delete the stale copy stayed dispatch-resident, so
//! the next call resolved it directly (no miss, no auto-load) and the new
//! version never loaded. The protocol-consolidation symptom
//! (`Protocol.consolidated?/1` reading the stale `false` on a cold `mix run`)
//! is one consumer; this pins the underlying mechanism directly, without a
//! protocol: two behaviourally-different versions of a plain Erlang module on
//! two code-path dirs, delete the loaded one with the newer dir prepended, and
//! assert the next call dispatches the NEW behaviour.
//!
//! Failing-first (pre-fix) DREAM output, for the record: `v.after => 1` (the
//! stale pre-delete version kept dispatching) where OTP prints `v.after => 2`.
//!
//! ## Why `#[ignore]`
//!
//! Boots the full Elixir runtime on DREAM (~1.5s cold) plus the OTP reference
//! and shells out to `erlc` twice. Run with
//! `cargo test -p dreamvm-cli --test dream_code_delete_reload_diff -- --ignored`.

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

/// PATH pinned to the explicit OTP + Elixir install bins (see the sibling
/// `dream_code_reload_diff.rs` for why the explicit pin matters).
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

/// Compile `-module(swapmod). v() -> Ret.` into `dir/swapmod.beam` with the
/// pinned `erlc`.
fn compile_swapmod(erlc: &Path, dir: &Path, ret: &str) {
    std::fs::create_dir_all(dir).expect("create swapmod dir");
    let src = dir.join("swapmod.erl");
    std::fs::write(
        &src,
        format!("-module(swapmod).\n-export([v/0]).\nv() -> {ret}.\n"),
    )
    .expect("write swapmod.erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&src)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {src:?}");
    assert!(
        dir.join("swapmod.beam").exists(),
        "no swapmod.beam in {dir:?}"
    );
}

#[test]
#[ignore = "boots the full Elixir runtime on DREAM (~1.5s) + erlc; run with --ignored"]
fn code_delete_reload_dispatches_new_version_like_otp() {
    let (Some(otp_root), Some(elixir_root)) = (mise_otp_root(), mise_elixir_root()) else {
        eprintln!(
            "skip: code_delete_reload_dispatches_new_version_like_otp requires mise OTP 29.0.1 + \
             Elixir 1.20.0-rc.6-otp-29"
        );
        return;
    };

    // Two code-path dirs, each with a behaviourally-different swapmod:v/0.
    // The SAME absolute dirs feed BOTH the OTP and DREAM runs, so the recorded
    // is_loaded path is directly comparable (no per-VM scratch divergence).
    let scratch = std::env::temp_dir().join(format!("dream_delete_reload_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let dir_a = scratch.join("a");
    let dir_b = scratch.join("b");
    let erlc = otp_root.join("bin").join("erlc");
    compile_swapmod(&erlc, &dir_a, "1");
    compile_swapmod(&erlc, &dir_b, "2");

    // The probe: load v1 from dir_a, prepend dir_b (v2), delete the loaded
    // module, then call it again. OTP reloads v2 off the prepended dir on the
    // post-delete call; the stale-dispatch bug returned v1.
    let script = format!(
        r#"
defmodule B do
  def p(label, val), do: IO.puts(label <> " => " <> inspect(val))
end

true = :code.add_patha(~c"{a}")
{{:module, :swapmod}} = :code.ensure_loaded(:swapmod)
B.p("v.before", :swapmod.v())
loaded_a =
  case :code.is_loaded(:swapmod) do
    {{:file, f}} -> String.contains?(List.to_string(f), "/a/")
    other -> other
  end
B.p("loaded.from_a", loaded_a)

# Prepend the v2 dir, then delete the current code. The next call must miss
# and auto-load v2 from the now-front dir_b.
true = :code.add_patha(~c"{b}")
B.p("delete", :code.delete(:swapmod))
B.p("v.after", :swapmod.v())
loaded_b =
  case :code.is_loaded(:swapmod) do
    {{:file, f}} -> String.contains?(List.to_string(f), "/b/")
    other -> other
  end
B.p("loaded.from_b", loaded_b)
"#,
        a = dir_a.to_string_lossy(),
        b = dir_b.to_string_lossy(),
    );
    let script_path = scratch.join("probe.exs");
    std::fs::write(&script_path, &script).expect("write probe.exs");

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(elixir_root.join("bin").join("elixir"));
    sys.arg(&script_path)
        .env("PATH", oracle_path(&otp_root, &elixir_root))
        .env("ELIXIR_ERL_OPTIONS", "+fnu");
    let reference = run_bounded(sys, Duration::from_secs(20));
    assert!(
        !reference.timed_out,
        "system elixir timed out; stderr:\n{}",
        reference.stderr
    );
    assert_eq!(
        reference.code, 0,
        "system elixir stderr:\n{}",
        reference.stderr
    );

    // DREAM consuming the same pinned Elixir ebins + the same swapmod dirs.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    let actual = run_bounded(dream, Duration::from_secs(40));

    assert!(
        !actual.timed_out,
        "dream elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dream elixir stderr:\n{}", actual.stderr);

    // Pin the OTP contract directly so a reference drift is caught too: the
    // post-delete call dispatches the NEW (v2) version off the prepended dir.
    assert!(
        reference.stdout.contains("v.before => 1")
            && reference.stdout.contains("v.after => 2")
            && reference.stdout.contains("loaded.from_b => true"),
        "unexpected OTP delete+reload sequence:\n{}",
        reference.stdout
    );

    assert_eq!(
        actual.stdout, reference.stdout,
        "DREAM code:delete + auto-reload diverged from OTP.\n\
         --- OTP ---\n{}\n--- DREAM ---\n{}",
        reference.stdout, actual.stdout
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
