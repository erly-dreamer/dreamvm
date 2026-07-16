//! Exact `erl -man` launcher differential against pinned OTP 29.
//!
//! `-man` is an erlexec mode, not a BEAM operation. A controlled replacement
//! for the host `man` program makes its argv, environment, streams, and exit
//! status observable without depending on this test host's manual viewer or
//! installed manual-page set.

#![cfg(unix)]

mod support;

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dream_bin() -> PathBuf {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(
        binary.is_file(),
        "missing DREAM binary: {}",
        binary.display()
    );
    binary
}

fn pinned_erl() -> Option<PathBuf> {
    let root = support::otp_root()?;
    Some(support::tool_bin(&root, "erl"))
}

fn write_program(path: &Path, body: &str, mode: u32) {
    std::fs::write(path, body).expect("write controlled launcher program");
    let mut permissions = std::fs::metadata(path)
        .expect("stat controlled launcher program")
        .permissions();
    permissions.set_mode(mode);
    std::fs::set_permissions(path, permissions).expect("set controlled launcher permissions");
}

fn dream_erl(directory: &Path) -> PathBuf {
    let erl = directory.join("erl");
    symlink(dream_bin(), &erl).expect("create DREAM erl compatibility link");
    erl
}

fn run_man_probe(launcher: &Path, path: &std::ffi::OsStr) -> Output {
    Command::new(launcher)
        .args([
            "-noshell",
            "+A",
            "1",
            "-env",
            "ERL_MAN_PROBE",
            "set-before-exec",
            "-env",
            "MANPATH",
            "/must/still/be/replaced",
            "-man",
            "alpha",
            "-x",
            "beta",
            "--ignored",
            "tail",
        ])
        .env("PATH", path)
        .env("MANPATH", "/must/be/replaced")
        .env_remove("ERL_MAN_PROBE")
        .output()
        .expect("run erl -man probe")
}

fn run_namespaced_man_probe(path: &std::ffi::OsStr) -> Output {
    Command::new(dream_bin())
        .arg("erl")
        .args([
            "-noshell",
            "+A",
            "1",
            "-env",
            "ERL_MAN_PROBE",
            "set-before-exec",
            "-env",
            "MANPATH",
            "/must/still/be/replaced",
            "-man",
            "alpha",
            "-x",
            "beta",
            "--ignored",
            "tail",
        ])
        .env("PATH", path)
        .env("MANPATH", "/must/be/replaced")
        .env_remove("ERL_MAN_PROBE")
        .output()
        .expect("run dreamvm erl -man probe")
}

#[test]
fn erl_man_exec_contract_matches_pinned_otp() {
    let Some(otp) = pinned_erl() else {
        return;
    };
    let directory = support::tempdir("erl-man-diff");
    let bin = directory.join("bin");
    std::fs::create_dir_all(&bin).expect("create controlled PATH");
    write_program(
        &bin.join("man"),
        r#"#!/bin/sh
printf 'man-stdout argv='
for arg do printf '<%s>' "$arg"; done
case "$MANPATH" in
  */man) printf ' manpath=ok\n' ;;
  *) printf ' manpath=bad:<%s>\n' "$MANPATH" ;;
esac
printf 'launcher-env=<%s>\n' "$ERL_MAN_PROBE"
printf 'man-stderr\n' >&2
exit 23
"#,
        0o755,
    );
    let path = std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
        .expect("construct controlled PATH");

    let expected = run_man_probe(&otp, &path);
    let actual = run_man_probe(&dream_erl(&directory), &path);
    let namespaced = run_namespaced_man_probe(&path);

    assert_eq!(actual.status.code(), expected.status.code(), "exit status");
    assert_eq!(actual.stdout, expected.stdout, "stdout");
    assert_eq!(actual.stderr, expected.stderr, "stderr");
    assert_eq!(
        namespaced.status.code(),
        expected.status.code(),
        "namespaced exit status"
    );
    assert_eq!(namespaced.stdout, expected.stdout, "namespaced stdout");
    assert_eq!(namespaced.stderr, expected.stderr, "namespaced stderr");
    assert_eq!(actual.status.code(), Some(23));
    assert_eq!(
        String::from_utf8_lossy(&actual.stdout),
        "man-stdout argv=<alpha><-x><beta> manpath=ok\nlauncher-env=<set-before-exec>\n",
        "erlexec must stop forwarding at any separator token beginning with `--`"
    );
    assert_eq!(actual.stderr, b"man-stderr\n");
}

#[test]
fn erl_man_missing_program_failure_matches_pinned_otp() {
    let Some(otp) = pinned_erl() else {
        return;
    };
    let directory = support::tempdir("erl-man-missing");
    let bin = directory.join("bin");
    std::fs::create_dir_all(&bin).expect("create controlled PATH");
    write_program(&bin.join("man"), "not executable\n", 0o644);
    symlink("/usr/bin/dirname", bin.join("dirname")).expect("provide erl wrapper dirname");

    let run = |launcher: &Path| {
        Command::new(launcher)
            .args(["-man", "lists"])
            .env("PATH", &bin)
            .output()
            .expect("run missing-man case")
    };
    let expected = run(&otp);
    let actual = run(&dream_erl(&directory));

    assert_eq!(actual.status.code(), expected.status.code(), "exit status");
    assert_eq!(actual.stdout, expected.stdout, "stdout");
    assert_eq!(actual.stderr, expected.stderr, "stderr");
    assert_eq!(actual.status.code(), Some(1));
    assert!(actual.stdout.is_empty());
    assert_eq!(
        actual.stderr,
        b"erlexec: Could not execute the 'man' command.\n"
    );
}

#[test]
fn erl_man_fallback_uses_the_executable_install_root() {
    let directory = support::tempdir("erl-man-root");
    let bin = directory.join("bin");
    std::fs::create_dir_all(&bin).expect("create controlled PATH");
    write_program(
        &bin.join("man"),
        "#!/bin/sh\nprintf '%s\\n' \"$MANPATH\"\n",
        0o755,
    );
    let path = std::env::join_paths([bin.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
        .expect("construct controlled PATH");
    let output = Command::new(dream_erl(&directory))
        .args(["-man", "lists"])
        .env("PATH", path)
        .env_remove("ERL_ROOTDIR")
        .env_remove("ROOTDIR")
        .env_remove("DREAM_RELEASE_ROOT")
        .output()
        .expect("run fallback-root probe");

    assert!(output.status.success(), "{:?}", output.status);
    let expected = dream_bin()
        .parent()
        .expect("DREAM binary directory")
        .join("man");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        expected.to_string_lossy(),
        "a compatibility symlink must not redirect manual lookup into its temporary directory"
    );
    assert!(output.stderr.is_empty());
}
