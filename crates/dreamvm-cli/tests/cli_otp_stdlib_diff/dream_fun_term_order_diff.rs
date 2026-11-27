//! Pinned-OTP differential for local-fun term order and fun entry identity.
//!
//! ERTS orders local funs by their fun entries' module name, index and
//! `old_uniq`, then by free variables, and two loads of the same code share one
//! entry, so their funs are `=:=`, hash alike and find each other as ETS and
//! map keys. A fun whose code was purged keeps its entry: decoded from its
//! external form, it is the same fun and orders the same way.
//!
//! It runs through the CLI because the probe needs OTP's `code` server for
//! `code:load_binary/3`, `soft_purge/1`, `purge/1` and `delete/1`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[allow(unused_imports)]
use crate::support;

use support::{assert_result_lines_match, dream_bin, otp_root, result_lines, tool_bin};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures")
}

fn probe_eval() -> String {
    format!(
        "fun_order_probe:run(\"{dir}/convergence_fun_gen_v1.beam\", \
         \"{dir}/convergence_fun_gen_v2.beam\"), halt().",
        dir = fixtures_dir().display()
    )
}

fn run(mut command: Command) -> Output {
    let scratch = tempfile::tempdir().expect("create probe scratch directory");
    command
        .current_dir(scratch.path())
        .arg("-noshell")
        .arg("-pz")
        .arg(fixtures_dir())
        .arg("-eval")
        .arg(probe_eval())
        .output()
        .expect("run fun term-order probe")
}

#[test]
fn local_fun_order_and_entry_identity_match_pinned_otp() {
    let Some(otp_root) = otp_root() else {
        panic!("the pinned OTP is required: run `mise install`");
    };
    let mut otp = Command::new(tool_bin(&otp_root, "erl"));
    otp.arg("-boot").arg("no_dot_erlang");
    let otp = run(otp);
    let mut dream = Command::new(dream_bin());
    dream
        .arg("erl")
        .env("DREAMVM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off");
    let dream = run(dream);

    let otp_rows = result_lines(&String::from_utf8_lossy(&otp.stdout));
    let dream_rows = result_lines(&String::from_utf8_lossy(&dream.stdout));
    assert_eq!(
        otp_rows.len(),
        19,
        "pinned OTP ran the whole probe: {otp_rows:#?}\nstderr: {}",
        String::from_utf8_lossy(&otp.stderr)
    );
    assert_result_lines_match(
        &dream_rows,
        &otp_rows,
        &String::from_utf8_lossy(&dream.stderr),
        "local fun term order",
    );
    assert_eq!(dream.status.code(), Some(0), "DREAM halted normally");
}
