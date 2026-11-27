//! Launcher dispatch by `argv[0]` symlink and `PATH`-based launcher discovery.

#[allow(unused_imports)]
use crate::support;

#[cfg(unix)]
use support::cli::{
    collect_ebins_from_root, command_output_with_timeout, compat_path_symlink_dir,
    dream_path_command, path_with_prepended, symlink_dispatch_then_sigterm,
};

#[cfg(unix)]
#[test]
fn erl_symlink_otp_compat_dispatch_accepts_plus_b_noshell() {
    // Invoke as `erl +B -noshell` -- Gleam's compile-phase prefix flags. No node
    // name -> non-distributed; no EPMD dependency; hermetic.
    let (status, stdout, _stderr) = symlink_dispatch_then_sigterm("erl", &["+B", "-noshell"]);
    assert!(
        status.success(),
        "erl +B -noshell must exit 0 on SIGTERM, got {status:?}.\nstdout: {stdout}"
    );
    // OTP-faithful contract: a compat-tool launcher (`erl`/`escript`/...) is a
    // QUIET_LAUNCHER -- its stdout belongs to the program, so the daemon's
    // `dreamvm daemon: ...` progress/shutdown notes must NOT leak there (OTP's
    // own `erl` emits none of them). The clean exit-0 above already proves the
    // orderly shutdown; this asserts the boot did not pollute stdout. (The
    // notes remain recoverable on the operator's terms via `DREAMVM_LOG=info`.)
    assert!(
        !stdout.contains("dreamvm daemon"),
        "erl +B -noshell stdout must carry no daemon chatter (OTP-faithful \
         quiet launcher).\nstdout: {stdout}"
    );
}

/// `-env NAME VALUE` is consumed by erlexec before boot. DREAM applies it to
/// the VM-owned environment without leaking it into the host process.
#[cfg(unix)]
#[test]
fn erl_symlink_env_flag_is_visible_to_beam() {
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("create tempdir");
    let erl_path = tmp.path().join("erl");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    symlink(&bin, &erl_path).expect("create erl symlink");

    let out = Command::new(&erl_path)
        .args([
            "-env",
            "DREAMVM_ENV_PROBE",
            "from-erl-flag",
            "-noshell",
            "-eval",
            "io:format(\"~s~n\", [os:getenv(\"DREAMVM_ENV_PROBE\")]), halt(0).",
        ])
        .env_remove("DREAMVM_ENV_PROBE")
        .env("HOME", tmp.path())
        .output()
        .expect("spawn erl");

    assert!(
        out.status.success(),
        "erl -env failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "from-erl-flag\n");
}

/// An accepted Elixir CLI flag set reaches the boot path rather than a usage error:
/// `-S mix` ends the Elixir-level scan, so a flag-looking token in the task tail is
/// Mix's to judge. Pinned Elixir's Mix rejects `--pipe-to` and exits 1, and the
/// `elixir` symlink must answer exactly as it does.
#[cfg(unix)]
#[test]
fn elixir_symlink_accepted_cli_flags_do_not_raise() {
    let Some((dream, elixir)) = symlink_and_pinned_elixir("elixir", &["-S", "mix", "--pipe-to"])
    else {
        return;
    };
    assert!(
        !dream.stderr.contains("not yet supported"),
        "the -S task tail must not raise the compat gap, got:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.status.code(),
        elixir.status.code(),
        "{}",
        dream.stderr
    );
    assert_eq!(dream.stderr, elixir.stderr);
}

/// Runs the `name` symlink of `dreamvm` and pinned Elixir's own `name` with `args`.
#[cfg(unix)]
fn symlink_and_pinned_elixir(
    name: &str,
    args: &[&str],
) -> Option<(support::cli::CapturedOutput, support::cli::CapturedOutput)> {
    use std::time::Duration;
    let (Some(otp), Some(elixir)) = (support::otp_root(), support::elixir_root()) else {
        eprintln!("skip: requires the mise-pinned Erlang and Elixir");
        return None;
    };
    let tmp = tempfile::TempDir::new().expect("create tempdir");
    let link = tmp.path().join(name);
    std::os::unix::fs::symlink(assert_cmd::cargo::cargo_bin("dreamvm"), &link)
        .expect("create symlink");
    let path = std::env::join_paths([otp.join("bin"), elixir.join("bin")].into_iter().chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .expect("join PATH");
    let mut dream = std::process::Command::new(&link);
    dream
        .args(args)
        .current_dir(tmp.path())
        .env("DREAMVM_OTP_ROOT", &otp)
        .env("RUST_LOG", "off")
        .env("DREAMVM_LOG", "off");
    let mut pinned = std::process::Command::new(elixir.join("bin").join(name));
    pinned.args(args).current_dir(tmp.path()).env("PATH", path);
    Some((
        command_output_with_timeout(dream, Duration::from_secs(60), name),
        command_output_with_timeout(pinned, Duration::from_secs(60), name),
    ))
}

/// `iex` symlink routes through the same OTP-compat path as `erl`.
///
/// Elixir's `iex` invokes `erl -noshell -s elixir start_iex -extra ...`, so
/// `iex -noshell` hands `-noshell` to IEx as a script name. Pinned Elixir
/// reports `No file named -noshell` and exits 1, and the symlink must answer the same.
#[cfg(unix)]
#[test]
fn iex_symlink_otp_compat_dispatch_accepts_noshell() {
    let Some((dream, elixir)) = symlink_and_pinned_elixir("iex", &["-noshell"]) else {
        return;
    };
    assert_eq!(
        dream.status.code(),
        elixir.status.code(),
        "{}",
        dream.stderr
    );
    assert_eq!(dream.stderr, elixir.stderr);
}

/// The `mix` symlink dispatches through `mix_erl_flags`, not clap, which would
/// reject `-noshell` as an unrecognised argument and exit 2. Pinned Elixir's Mix takes
/// `-noshell` as a task argument and exits 1, and the symlink must answer the same.
#[cfg(unix)]
#[test]
fn mix_symlink_otp_compat_dispatch_accepts_noshell() {
    let Some((dream, elixir)) = symlink_and_pinned_elixir("mix", &["-noshell"]) else {
        return;
    };
    assert_eq!(
        dream.status.code(),
        elixir.status.code(),
        "{}",
        dream.stderr
    );
    assert_eq!(dream.stderr, elixir.stderr);
}

/// CB-4c: a user's shell must resolve `erl` to DREAM's compat symlink when the
/// DREAM bin dir is first on PATH.
#[cfg(unix)]
#[test]
fn compat_path_resolves_erl_to_temp_dream_symlink() {
    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());

    let mut command = std::process::Command::new("sh");
    command.args(["-c", "command -v erl"]).env("PATH", &path);
    let out = command_output_with_timeout(
        command,
        std::time::Duration::from_secs(5),
        "command -v erl with compat PATH",
    );

    assert!(
        out.status.success(),
        "command -v erl failed: {}",
        out.stderr
    );
    assert_eq!(
        out.stdout.trim(),
        symlinks.path().join("erl").to_str().unwrap(),
        "PATH lookup must choose DREAM's erl symlink first"
    );
}

/// CB-4c: the Erlang-family basenames must run through PATH symlinks, while
/// OTP root discovery skips those symlinks and finds the real pinned OTP.
#[cfg(unix)]
#[test]
fn compat_path_erlang_frontends_match_pinned_otp_smokes() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skipping CB-4c PATH smoke: mise OTP 29.0.5 not installed");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    let real_erlc = otp_root.join("bin/erlc");
    let real_escript = otp_root.join("bin/escript");
    if !(real_erl.is_file() && real_erlc.is_file() && real_escript.is_file()) {
        eprintln!("skipping CB-4c PATH smoke: pinned OTP frontends are incomplete");
        return;
    }

    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());
    // Deadline ordering. This test runs by default, so nextest's whole-test cap
    // applies, and the cap must never fire before one of the deadlines below:
    // the cap SIGKILLs and prints "test timed out", where these panic with the
    // child's stdout and stderr. Eight legs run sequentially -- four frontends on
    // each engine -- so what has to fit under the 180s cap is their SUM.
    //
    // Measured in a debug build -- the profile every ordinary sweep runs -- on a
    // host under parallel load: 6.0s for the whole test, so under a second a leg.
    // These are smoke calls: `erl -eval halt()`, `erlc --version`, `escript -h`,
    // and one small compile. One shared 30s constant across all eight summed to
    // 240s against the 180s cap, so no leg's diagnostic could fire.
    //
    // The C BEAM legs shell out to the pinned OTP frontends, which DREAM's build
    // profile does not touch, so a flat constant is the honest description. The
    // DREAM legs run the same four frontends on DREAM's own launcher and do pay
    // the debug penalty, so they take `scaled`. That lands at 80s in a debug
    // build and 44s in a release one.
    let c_beam_smoke_timeout = std::time::Duration::from_secs(10);
    let dream_smoke_timeout = support::scaled(std::time::Duration::from_secs(1));
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), "halt().".into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(c_erl, c_beam_smoke_timeout, "C BEAM erl -eval halt");

    let mut dream_erl = dream_path_command("erl", &path);
    dream_erl.args(&eval_args);
    let dream_erl =
        command_output_with_timeout(dream_erl, dream_smoke_timeout, "DREAM erl -eval halt");
    assert_eq!(dream_erl.status.code(), c_erl.status.code());
    assert_eq!(dream_erl.stdout, c_erl.stdout);
    assert_eq!(dream_erl.stderr, c_erl.stderr);

    let mut c_erlc_version = std::process::Command::new(&real_erlc);
    c_erlc_version.arg("--version");
    let c_erlc_version = command_output_with_timeout(
        c_erlc_version,
        c_beam_smoke_timeout,
        "C BEAM erlc --version",
    );

    let mut dream_erlc_version = dream_path_command("erlc", &path);
    dream_erlc_version.arg("--version");
    let dream_erlc_version = command_output_with_timeout(
        dream_erlc_version,
        dream_smoke_timeout,
        "DREAM erlc --version",
    );
    assert_eq!(
        dream_erlc_version.status.code(),
        c_erlc_version.status.code()
    );
    assert_eq!(dream_erlc_version.stdout, c_erlc_version.stdout);
    assert_eq!(dream_erlc_version.stderr, c_erlc_version.stderr);

    let mut c_escript_help = std::process::Command::new(&real_escript);
    c_escript_help.arg("-h");
    let c_escript_help =
        command_output_with_timeout(c_escript_help, c_beam_smoke_timeout, "C BEAM escript -h");

    let mut dream_escript_help = dream_path_command("escript", &path);
    dream_escript_help.arg("-h");
    let dream_escript_help =
        command_output_with_timeout(dream_escript_help, dream_smoke_timeout, "DREAM escript -h");
    assert_eq!(
        dream_escript_help.status.code(),
        c_escript_help.status.code()
    );
    assert_eq!(dream_escript_help.stdout, c_escript_help.stdout);
    assert_eq!(dream_escript_help.stderr, c_escript_help.stderr);

    let compile_dir = tempfile::TempDir::new().expect("create erlc compile tempdir");
    let source = compile_dir.path().join("cb4c_path_probe.erl");
    std::fs::write(
        &source,
        "-module(cb4c_path_probe).\n-export([main/0]).\nmain() -> ok.\n",
    )
    .expect("write erlc source");
    let c_out = compile_dir.path().join("c_beam");
    let dream_out = compile_dir.path().join("dream");
    std::fs::create_dir_all(&c_out).expect("create C BEAM output dir");
    std::fs::create_dir_all(&dream_out).expect("create DREAM output dir");

    let mut c_compile = std::process::Command::new(&real_erlc);
    c_compile.arg("-o").arg(&c_out).arg(&source);
    let c_compile =
        command_output_with_timeout(c_compile, c_beam_smoke_timeout, "C BEAM erlc compile");

    let mut dream_compile = dream_path_command("erlc", &path);
    dream_compile.arg("-o").arg(&dream_out).arg(&source);
    let dream_compile =
        command_output_with_timeout(dream_compile, dream_smoke_timeout, "DREAM erlc compile");
    assert_eq!(dream_compile.status.code(), c_compile.status.code());
    assert_eq!(dream_compile.stdout, c_compile.stdout);
    assert_eq!(dream_compile.stderr, c_compile.stderr);
    assert!(
        dream_out.join("cb4c_path_probe.beam").is_file(),
        "DREAM erlc through PATH must write the compiled beam"
    );
}

/// CB-4c: with DREAM's `elixir`, `iex`, and `mix` symlinks first on PATH, the
/// launchers still find the real Elixir install behind those compat entries.
#[cfg(unix)]
#[test]
fn compat_path_elixir_basenames_skip_self_symlinks_for_root_discovery() {
    let Some(_elixir_root) = support::elixir_root() else {
        eprintln!("skipping CB-4c Elixir PATH smoke: mise Elixir not installed");
        return;
    };

    let symlinks = compat_path_symlink_dir();
    let path = path_with_prepended(symlinks.path());

    let mut elixir = dream_path_command("elixir", &path);
    elixir.args(["-e", ":erlang.halt(0)"]);
    let elixir = command_output_with_timeout(
        elixir,
        std::time::Duration::from_secs(45),
        "DREAM elixir -e through compat PATH",
    );
    assert!(
        elixir.status.success(),
        "elixir through compat PATH must halt cleanly\nstdout:\n{}\nstderr:\n{}",
        elixir.stdout,
        elixir.stderr
    );
    assert!(
        !elixir.stderr.contains("no Elixir installation found"),
        "Elixir discovery must skip DREAM's PATH symlink and find the real install"
    );

    // `iex`/`mix -noshell` take `-noshell` as a script or task name, so pinned
    // Elixir exits 1 with its own message; through the compat PATH DREAM must
    // find the real install and answer the same.
    for name in ["iex", "mix"] {
        let mut dream = dream_path_command(name, &path);
        dream.arg("-noshell");
        let dream = command_output_with_timeout(
            dream,
            std::time::Duration::from_secs(60),
            &format!("DREAM {name} -noshell through compat PATH"),
        );
        let Some((_, elixir)) = symlink_and_pinned_elixir(name, &["-noshell"]) else {
            return;
        };
        assert_eq!(
            dream.status.code(),
            elixir.status.code(),
            "{name} -noshell through compat PATH\nstderr:\n{}",
            dream.stderr
        );
        assert_eq!(
            dream.stderr, elixir.stderr,
            "{name} -noshell through compat PATH"
        );
    }
}
