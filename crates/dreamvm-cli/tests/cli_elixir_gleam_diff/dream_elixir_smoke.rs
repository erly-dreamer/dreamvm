//! End-to-end smoke test for `dreamvm elixir` (CB-3).
//!
//! DREAM consumes Elixir's own `elixir.beam` and app ebins on DREAM's VM
//! (ADR 0012). The launcher assembles the same shape as the pinned
//! `bin/elixir` wrapper, then routes through `run_as_erl`.
//!
//! The old bounded cliff probe is retired: current debug and release
//! launchers complete a trivial `-e` evaluation. This test pins that user
//! visible contract by comparing stdout with the system Elixir on the same
//! pinned install.

#[allow(unused_imports)]
use crate::support;

use support::{elixir_root, otp_root};

use std::process::{Command, Stdio};
use std::time::Duration;

/// `command` run to completion within `wall`, fed `input` and then end of input.
fn run_with_input(mut command: Command, input: &[u8], wall: Duration) -> support::Run {
    let mut child = support::spawn_bounded_with_input(&mut command, input);
    child.close_stdin();
    child.wait(wall)
}

#[test]
fn dream_elixir_eval_matches_system() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let mut sys_cmd = Command::new(elixir_root.join("bin").join("elixir"));
    sys_cmd
        .args(["-e", "IO.puts(:ok)"])
        .env("PATH", support::toolchains_path(&[&otp_root, &elixir_root]));
    let sys = support::run_bounded(sys_cmd, Duration::from_secs(10));
    assert!(
        !sys.timed_out,
        "system elixir timed out after {:?}",
        sys.elapsed
    );
    assert_eq!(sys.code(), 0, "system elixir stderr:\n{}", sys.stderr);
    assert_eq!(sys.stdout, "ok\n", "the reference must print the marker");

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("elixir")
        .args(["-e", "IO.puts(:ok)"])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(dream_cmd, Duration::from_secs(20));

    assert!(
        !dream.timed_out,
        "dreamvm elixir timed out after {:?}; stderr:\n{}",
        dream.elapsed, dream.stderr
    );
    assert_eq!(dream.code(), 0, "dreamvm elixir stderr:\n{}", dream.stderr);
    assert_eq!(
        dream.stdout, sys.stdout,
        "dreamvm elixir stdout must match system elixir on the same pinned install"
    );
}

#[test]
fn dream_elixir_reads_piped_standard_input_like_system() {
    let Some(otp_root) = otp_root() else {
        return;
    };
    let Some(elixir_root) = elixir_root() else {
        return;
    };

    let expression = r#"IO.write(inspect({IO.read(:stdio, 5), IO.gets(""), IO.gets("")}))"#;
    let input = b"hello from a pipe\n";

    let mut sys_cmd = Command::new(elixir_root.join("bin").join("elixir"));
    sys_cmd
        .args(["-e", expression])
        .env("PATH", support::toolchains_path(&[&otp_root, &elixir_root]));
    let sys = run_with_input(sys_cmd, input, Duration::from_secs(10));
    assert!(!sys.timed_out, "system elixir timed out");
    assert_eq!(sys.code(), 0, "system elixir stderr:\n{}", sys.stderr);
    assert_eq!(
        sys.stdout, "{\"hello\", \" from a pipe\\n\", :eof}",
        "the reference must read the piped line"
    );

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("elixir")
        .args(["-e", expression])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off");
    let dream = run_with_input(dream_cmd, input, Duration::from_secs(20));

    assert!(
        !dream.timed_out,
        "dreamvm elixir timed out after {:?}; stderr:\n{}",
        dream.elapsed, dream.stderr
    );
    assert_eq!(dream.code(), 0, "dreamvm elixir stderr:\n{}", dream.stderr);
    assert_eq!(
        dream.stdout, sys.stdout,
        "piped standard input must match the pinned Elixir runtime"
    );
}

#[test]
fn dream_erl_reads_a_piped_term_like_otp() {
    let Some(otp_root) = otp_root() else {
        return;
    };

    let expression = r#"io:format("~tp", [io:read("")]), halt()."#;
    let input = b"{answer, 42}.\n";

    let mut otp_cmd = Command::new(otp_root.join("bin").join("erl"));
    otp_cmd.args(["-noshell", "-eval", expression]);
    let otp = run_with_input(otp_cmd, input, Duration::from_secs(10));
    assert!(!otp.timed_out, "OTP erl timed out");
    assert_eq!(otp.code(), 0, "OTP erl stderr:\n{}", otp.stderr);
    assert_eq!(
        otp.stdout, "{ok,{answer,42}}",
        "the reference must read the term"
    );

    let mut dream_cmd = Command::new(support::dream_bin());
    dream_cmd
        .arg("erl")
        .args(["-noshell", "-eval", expression])
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run_with_input(dream_cmd, input, Duration::from_secs(20));

    assert!(
        !dream.timed_out,
        "dreamvm erl timed out after {:?}; stderr:\n{}",
        dream.elapsed, dream.stderr
    );
    assert_eq!(dream.code(), 0, "dreamvm erl stderr:\n{}", dream.stderr);
    assert_eq!(
        dream.stdout, otp.stdout,
        "piped io:read/1 must match the pinned OTP runtime"
    );
}

#[test]
fn an_on_disk_elixir_root_still_has_the_dreamvm_elixir_modules() {
    let (Some(otp_root), Some(elixir_root)) = (otp_root(), elixir_root()) else {
        return;
    };
    let mut dream = Command::new(support::dream_bin());
    dream
        .args(["elixir", "-e"])
        .arg(
            "mods = [DreamVM, DreamVM.Native, DreamVM.Sim, DreamVM.Debug, DreamVM.Grain]; \
             all_mods = mods ++ [:dreamvm_grain]; \
             IO.inspect({Enum.map(mods, &:code.is_loaded/1), \
             Enum.map(all_mods, &Code.ensure_loaded?/1), \
             Enum.all?(all_mods, fn mod -> \
               path = :code.where_is_file(Atom.to_charlist(mod) ++ ~c\".beam\"); \
               is_list(path) and :filename.dirname(path) in :code.get_path() and \
                 match?({:ok, <<\"FOR1\", _::binary>>, _}, :erl_prim_loader.get_file(path)) \
             end)}, width: :infinity)",
        )
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("DREAMVM_ELIXIR_ROOT", &elixir_root)
        .env("RUST_LOG", "off")
        .stdin(Stdio::null());
    let out = support::output_bounded(&mut dream, Duration::from_secs(40));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "{[false, false, false, false, false], [true, true, true, true, true, true], true}\n",
        "stderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
