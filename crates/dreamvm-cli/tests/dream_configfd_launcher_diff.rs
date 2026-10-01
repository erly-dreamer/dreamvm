//! End-to-end `erl -configfd` launcher differential.
//!
//! The descriptors are real inherited files, not paths rewritten as `-config`.
//! This pins the observable environment merge and the grouped
//! `init:get_argument(configfd)` value against the mise-pinned OTP runtime.
//! The same run checks arbitrary cache keys and a retained PID/reference graph.

#![cfg(unix)]

mod support;

use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dream_bin() -> PathBuf {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(
        binary.is_file(),
        "DREAM binary missing: {}",
        binary.display()
    );
    binary
}

fn mise_otp_erl() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let binary = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5/bin/erl");
    binary.is_file().then_some(binary)
}

fn run_with_config_descriptors(binary: &Path, prefix: &[&str]) -> (Output, String) {
    let directory = support::tempdir("configfd-launcher");
    let first_path = directory.join("first.config");
    let second_path = directory.join("second.config");
    std::fs::write(&first_path, "[{kernel, [{logger_level, warning}]}].\n")
        .expect("write first configuration");
    std::fs::write(&second_path, "[{kernel, [{logger_level, error}]}].\n")
        .expect("write second configuration");

    let first = std::fs::File::open(first_path).expect("open first configuration");
    let second = std::fs::File::open(second_path).expect("open second configuration");
    rustix::io::fcntl_setfd(&first, rustix::io::FdFlags::empty())
        .expect("make first descriptor inheritable");
    rustix::io::fcntl_setfd(&second, rustix::io::FdFlags::empty())
        .expect("make second descriptor inheritable");
    let first_fd = first.as_raw_fd();
    let second_fd = second.as_raw_fd();
    assert!(first_fd >= 3 && second_fd >= 3);

    let expression = concat!(
        "Key={configfd,make_ref()}, ",
        "Value={self(),make_ref(),#{nested=>[{shared,<<\"config\">>}],key=>Key}}, ",
        "ok=init:set_configfd(Key,Value), ",
        "Roundtrip=(init:get_configfd(Key)=:=Value), ",
        "Missing=(init:get_configfd({missing,make_ref()})=:=none), ",
        "io:format(\"arg=~p env=~p cache=~p missing=~p~n\",",
        "[init:get_argument(configfd),application:get_env(kernel, logger_level),Roundtrip,Missing]), ",
        "erlang:halt()."
    );
    let output = Command::new(binary)
        .args(prefix)
        .arg("-noshell")
        .arg("-configfd")
        .arg(first_fd.to_string())
        .arg(format!("{second_fd}.config"))
        .arg("-eval")
        .arg(expression)
        .env("RUST_LOG", "off")
        .output()
        .expect("run erl-compatible launcher");
    let expected = format!(
        "arg={{ok,[[\"{first_fd}\",\"{second_fd}.config\"]]}} env={{ok,error}} cache=true missing=true"
    );
    (output, expected)
}

#[test]
fn configfd_launcher_matches_otp_order_and_init_argument() {
    let (dream, dream_expected) = run_with_config_descriptors(&dream_bin(), &["erl"]);
    assert!(
        dream.status.success(),
        "DREAM failed: {:?}\n{}",
        dream.status,
        String::from_utf8_lossy(&dream.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&dream.stdout).trim(),
        dream_expected
    );

    let Some(otp) = mise_otp_erl() else {
        eprintln!("skip OTP comparison: requires mise-pinned Erlang 29.0.5");
        return;
    };
    let (reference, reference_expected) = run_with_config_descriptors(&otp, &[]);
    assert!(
        reference.status.success(),
        "OTP failed: {:?}\n{}",
        reference.status,
        String::from_utf8_lossy(&reference.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&reference.stdout).trim(),
        reference_expected
    );
}
