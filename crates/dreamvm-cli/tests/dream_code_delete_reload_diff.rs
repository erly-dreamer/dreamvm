//! Differential coverage for `code:delete/1` followed by code-path reload.
//!
//! The test places two committed generations of `delete_reload_target` in
//! separate code-path directories. It loads generation 1, prepends generation
//! 2, deletes the current code, and verifies that the next call loads generation
//! 2. This is the same underlying flow used when Mix replaces consolidated
//! protocol bytecode. The pinned OTP and Elixir releases run the same probe as
//! the reference.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

mod support;

use support::{dream_bin, elixir_root, otp_root, tool_bin};

/// PATH pinned to the explicit OTP + Elixir install bins (see the sibling
/// `dream_code_reload_diff.rs` for why the explicit pin matters).
fn oracle_path(otp_root: &Path, elixir_root: &Path) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![otp_root.join("bin"), elixir_root.join("bin")];
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join pinned PATH")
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

fn stage_generation(dir: &Path, fixture: &str) {
    std::fs::create_dir_all(dir).expect("create reload directory");
    std::fs::write(
        dir.join("delete_reload_target.beam"),
        dreamvm_test_fixtures::fixture_bytes(fixture),
    )
    .expect("stage reload fixture");
}

#[test]
fn code_delete_reload_dispatches_new_version_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    // Both runs use the same directories, so the reported load path is directly
    // comparable as well as the return value.
    let scratch = tempfile::tempdir().expect("create reload scratch directory");
    let dir_a = scratch.path().join("a");
    let dir_b = scratch.path().join("b");
    stage_generation(&dir_a, "delete_reload_target");
    stage_generation(&dir_b, "delete_reload_target_v2");

    // Load generation 1, prepend generation 2, delete the loaded module, and
    // call it again. The second call must load from the newly prepended path.
    let script = format!(
        r#"
defmodule B do
  def p(label, val), do: IO.puts(label <> " => " <> inspect(val))
end

true = :code.add_patha(~c"{a}")
{{:module, :delete_reload_target}} = :code.ensure_loaded(:delete_reload_target)
B.p("v.before", :delete_reload_target.version())
loaded_a =
  case :code.is_loaded(:delete_reload_target) do
    {{:file, f}} -> String.contains?(List.to_string(f), "/a/")
    other -> other
  end
B.p("loaded.from_a", loaded_a)

# Prepend the v2 dir, then delete the current code. The next call must miss
# and auto-load v2 from the now-front dir_b.
true = :code.add_patha(~c"{b}")
B.p("delete", :code.delete(:delete_reload_target))
B.p("v.after", :delete_reload_target.version())
loaded_b =
  case :code.is_loaded(:delete_reload_target) do
    {{:file, f}} -> String.contains?(List.to_string(f), "/b/")
    other -> other
  end
B.p("loaded.from_b", loaded_b)
"#,
        a = dir_a.to_string_lossy(),
        b = dir_b.to_string_lossy(),
    );
    let script_path = scratch.path().join("probe.exs");
    std::fs::write(&script_path, &script).expect("write probe.exs");

    // Reference: pinned OTP + Elixir.
    let mut sys = Command::new(tool_bin(&elixir_root, "elixir"));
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

    // DREAM consumes the same pinned runtime modules and staged generations.
    let mut dream = Command::new(dream_bin());
    dream
        .arg("elixir")
        .arg(&script_path)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("DREAM_ELIXIR_ROOT", &elixir_root)
        .env("ELIXIR_ERL_OPTIONS", "+fnu")
        .env("RUST_LOG", "off");
    // This bounds compiler startup and the complete reload sequence, not
    // query latency. The exact OTP differential completes in about 67 seconds
    // on the debug interpreter; leave headroom below nextest's 180-second cap.
    let actual = run_bounded(dream, Duration::from_secs(90));

    assert!(
        !actual.timed_out,
        "dreamvm elixir timed out; stderr:\n{}",
        actual.stderr
    );
    assert_eq!(actual.code, 0, "dreamvm elixir stderr:\n{}", actual.stderr);

    // Check the reference contract directly before comparing implementations.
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
}
