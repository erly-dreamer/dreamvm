//! Toolchain discovery and the pinned reference programs.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::{ElixirInstallation, OtpInstallation};

/// The pinned C BEAM installation for an optional differential, or `None`
/// (after one SKIP line) when no OTP is installed.
///
/// A selected-but-wrong installation panics rather than skips: a wrong
/// release, DREAM answering as the oracle, or a bad `DREAMVM_OTP_ROOT`. A test
/// that must run (rather than skip) calls `.expect(..)` on the result; there
/// is one policy and "required" is the caller's.
pub fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match std::env::var_os("DREAMVM_OTP_ROOT") {
        Some(root) => OtpInstallation::from_root(root)
            .unwrap_or_else(|error| panic!("invalid DREAMVM_OTP_ROOT: {error}")),
        None => match OtpInstallation::discover() {
            Ok(otp) => otp,
            Err(error) if error.is_absent() => {
                eprintln!("SKIP: {error}");
                return None;
            }
            Err(error) => panic!("OTP discovery failed: {error}"),
        },
    };
    otp.require_pinned_version()
        .unwrap_or_else(|error| panic!("oracle must be the workspace OTP pin: {error}"));
    otp.require_canonical_beam()
        .unwrap_or_else(|error| panic!("oracle must be C BEAM: {error}"));
    for tool in ["erl", "escript"] {
        otp.executable(tool)
            .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));
    }
    otp.ebin_dirs()
        .unwrap_or_else(|error| panic!("invalid selected OTP installation: {error}"));
    Some(otp)
}

/// The root of [`canonical_otp`].
pub fn otp_root() -> Option<PathBuf> {
    canonical_otp().map(|otp| otp.root().to_path_buf())
}

/// Write each `(module, source)` as `<module>.erl` in `out_dir` and compile
/// them with one pinned `erlc` run.
pub fn erlc(erlc: &Path, out_dir: &Path, sources: &[(&str, &str)]) {
    let paths: Vec<PathBuf> = sources
        .iter()
        .map(|(module, source)| {
            let path = out_dir.join(format!("{module}.erl"));
            std::fs::write(&path, source)
                .unwrap_or_else(|error| panic!("write {module} source: {error}"));
            path
        })
        .collect();
    let output = Command::new(erlc)
        .arg("-o")
        .arg(out_dir)
        .args(&paths)
        .output()
        .expect("run pinned erlc");
    assert!(
        output.status.success(),
        "pinned erlc failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The wall for one `erl -eval` probe on the pinned OTP. A flat constant: that
/// leg does not run on DREAM's interpreter, so DREAM's build profile does not
/// slow it. The probes boot and halt in about a second.
const OTP_ERL_EVAL_WALL: Duration = Duration::from_secs(20);

/// The release-build base for one `erl -eval` probe on DREAM, scaled by
/// [`super::scaled`]. The slowest test that runs its probes through these
/// helpers took 5.4 s for both legs together in a debug build on a loaded host,
/// so one DREAM leg gets 60 s in debug, and a test running one probe pair
/// budgets 80 s of the 180 s nextest cap.
const DREAM_ERL_EVAL_BASE: Duration = Duration::from_secs(6);

/// Run `erl <vm_args> -noshell -pa <code_dir> -eval <eval>` on the pinned OTP
/// and return the bounded run. `eval` must end the node itself (`halt(0)`).
pub fn otp_erl_eval(
    otp_root: &Path,
    code_dir: &Path,
    vm_args: &[&str],
    eval: &str,
    env: &[(&str, &Path)],
) -> super::Run {
    let command = erl_eval_command(
        Command::new(otp_root.join("bin").join("erl")),
        otp_root,
        code_dir,
        vm_args,
        eval,
        env,
    );
    super::run_bounded(command, OTP_ERL_EVAL_WALL)
}

/// Run the same probe as [`otp_erl_eval`] on `dreamvm erl`.
pub fn dream_erl_eval(
    otp_root: &Path,
    code_dir: &Path,
    vm_args: &[&str],
    eval: &str,
    env: &[(&str, &Path)],
) -> super::Run {
    let mut dreamvm = Command::new(dream_bin());
    dreamvm.arg("erl");
    let command = erl_eval_command(dreamvm, otp_root, code_dir, vm_args, eval, env);
    super::run_bounded(command, super::scaled(DREAM_ERL_EVAL_BASE))
}

/// [`dream_erl_eval`] when `dream`, otherwise [`otp_erl_eval`].
pub fn run_erl_eval(
    dream: bool,
    otp_root: &Path,
    code_dir: &Path,
    vm_args: &[&str],
    eval: &str,
    env: &[(&str, &Path)],
) -> super::Run {
    if dream {
        dream_erl_eval(otp_root, code_dir, vm_args, eval, env)
    } else {
        otp_erl_eval(otp_root, code_dir, vm_args, eval, env)
    }
}

fn erl_eval_command(
    mut command: Command,
    otp_root: &Path,
    code_dir: &Path,
    vm_args: &[&str],
    eval: &str,
    env: &[(&str, &Path)],
) -> Command {
    command
        .args(vm_args)
        .args(["-noshell", "-pa"])
        .arg(code_dir)
        .args(["-eval", eval])
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    for (key, value) in env {
        command.env(key, value);
    }
    command
}

/// Run `eval` on pinned OTP and on DREAM and require identical verdict lines
/// (lines containing `" -> "`). The OTP run must succeed and produce at least
/// `min_lines` verdicts, so a probe that dies early cannot pass vacuously.
pub fn assert_erl_eval_matches_otp(
    label: &str,
    otp_root: &Path,
    code_dir: &Path,
    vm_args: &[&str],
    eval: &str,
    env: &[(&str, &Path)],
    min_lines: usize,
) {
    let oracle = otp_erl_eval(otp_root, code_dir, vm_args, eval, env);
    assert!(
        !oracle.timed_out && oracle.code() == 0,
        "{label}: pinned OTP probe failed: {}",
        oracle.combined()
    );
    let oracle_verdicts = super::verdicts(&oracle.combined(), " -> ");
    assert!(
        oracle_verdicts.lines().count() >= min_lines,
        "{label}: pinned OTP produced too few verdicts:\n{}",
        oracle.combined()
    );
    let dream = dream_erl_eval(otp_root, code_dir, vm_args, eval, env);
    assert_eq!(
        dream.code(),
        oracle.code(),
        "{label}: DREAM exit status differs from pinned OTP\n{}",
        dream.combined()
    );
    assert_eq!(
        super::verdicts(&dream.combined(), " -> "),
        oracle_verdicts,
        "{label}: DREAM must match pinned OTP\n=== DREAM (exit {}) ===\n{}\n=== OTP ===\n{}",
        dream.code(),
        dream.combined(),
        oracle.combined(),
    );
}

/// Discover the Elixir installation used by an optional differential test.
pub fn elixir_root() -> Option<PathBuf> {
    let installation = if let Some(root) = std::env::var_os("DREAMVM_ELIXIR_ROOT") {
        ElixirInstallation::from_root(root)
            .unwrap_or_else(|error| panic!("invalid DREAMVM_ELIXIR_ROOT: {error}"))
    } else {
        match ElixirInstallation::discover() {
            Ok(installation) => installation,
            Err(error) => {
                eprintln!("SKIP: {error}");
                return None;
            }
        }
    };
    installation
        .ebin_dirs()
        .unwrap_or_else(|error| panic!("invalid selected Elixir installation: {error}"));
    for executable in ["elixir", "mix"] {
        tool_bin(installation.root(), executable);
    }
    Some(installation.root().to_path_buf())
}

/// Resolve a required executable inside a selected toolchain root.
pub fn tool_bin(root: &Path, name: &str) -> PathBuf {
    let path = root.join("bin").join(name);
    assert!(
        path.is_file(),
        "selected toolchain root {} has no bin/{name}",
        root.display()
    );
    path
}

/// Put a selected toolchain's `bin` directory first on `PATH`.
///
/// Some OTP launchers find sibling programs such as `erlexec` through
/// `PATH`. Keeping the selected installation first prevents an ambient OTP
/// installation from being mixed into a differential run.
pub fn toolchain_path(root: &Path) -> std::ffi::OsString {
    toolchains_path(&[root])
}

/// Put several selected toolchains' `bin` directories first on `PATH`.
///
/// Roots retain their input order. This matters for Elixir launchers, which
/// find `erl` through `PATH`: callers can select the OTP installation first,
/// then the matching Elixir installation, without relying on an ambient mise
/// activation.
pub fn toolchains_path(roots: &[&Path]) -> std::ffi::OsString {
    let existing = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = roots
        .iter()
        .map(|root| root.join("bin"))
        .collect::<Vec<_>>();
    parts.extend(std::env::split_paths(&existing));
    std::env::join_paths(parts).expect("join toolchain PATH")
}

/// Discover the Python 3 interpreter used by optional PTY tests.
///
/// An explicit `PYTHON3` path is a selection, not a hint, so a bad override
/// fails loudly. Without an override, an unavailable interpreter produces one
/// actionable skip reason.
pub fn python3() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PYTHON3") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "PYTHON3 selects a missing executable: {}",
            path.display()
        );
        return Some(path);
    }

    let path = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|directory| directory.join("python3"))
            .find(|candidate| candidate.is_file())
    });
    if path.is_none() {
        eprintln!("SKIP: python3 is unavailable; install Python 3 or set PYTHON3");
    }
    path
}

/// The `dreamvm` CLI binary under test. Only resolvable from a
/// `dreamvm-cli` integration test (Cargo sets `CARGO_BIN_EXE_dreamvm` for
/// the package that builds that binary target).
pub fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Run `escript <script> <args...>` under the given OTP root, returning
/// combined stdout+stderr (escript's warnings and a script's own output both
/// matter to a differential assertion, so callers get both streams joined).
pub fn run_otp_escript(otp_root: &Path, script: &Path, args: &[&str]) -> String {
    let out = Command::new(tool_bin(otp_root, "escript"))
        .arg(script)
        .args(args)
        .output()
        .expect("spawn OTP escript");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Run `dreamvm escript <script> <args...>` against the given OTP root
/// (DREAM consumes the OTP stdlib `.beam`s from `DREAMVM_OTP_ROOT`), returning
/// combined stdout+stderr.
pub fn run_dream_escript(otp_root: &Path, script: &Path, args: &[&str]) -> String {
    let out = Command::new(dream_bin())
        .arg("escript")
        .arg(script)
        .args(args)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn dreamvm escript");
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The SCTP entry point a differential needs from the pinned oracle.
pub enum SctpOracleApi {
    Classic,
    Modern,
    /// Only the compiled SCTP helper bodies, without opening an SCTP socket.
    ModernProvider,
}

/// Skip only an explicitly unavailable SCTP provider, never a failed probe.
/// The exact differential name keeps the exclusion visible in nextest output.
pub fn sctp_host_supported(root: &Path, api: SctpOracleApi, test: &str) -> bool {
    let expression = match api {
        SctpOracleApi::Classic => {
            "case gen_sctp:open() of {ok,S} -> ok=gen_sctp:close(S), io:format(\"supported\"); {error,R} -> io:format(\"~p\", [{error,R}]) end, halt()."
        }
        SctpOracleApi::ModernProvider => {
            "case socket:is_supported(sctp) of false -> io:format(\"otp_build_disabled\"); true -> io:format(\"supported\") end, halt()."
        }
        SctpOracleApi::Modern => {
            "case socket:is_supported(sctp) of false -> io:format(\"otp_build_disabled\"); true -> case socket:open(inet,seqpacket,sctp) of {ok,S} -> ok=socket:close(S), io:format(\"supported\"); {error,R} -> io:format(\"~p\", [{error,R}]) end end, halt()."
        }
    };
    let mut command = Command::new(tool_bin(root, "erl"));
    command
        .args(["-noshell", "-eval", expression])
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_ZFLAGS")
        .env("PATH", toolchain_path(root));
    // The pinned OTP answers this, so its wall is flat rather than scaled.
    let output = super::run_bounded(command, Duration::from_secs(30));
    assert!(
        !output.timed_out && output.status.success(),
        "{test}: SCTP host probe failed (exit {}): {}",
        output.code(),
        output.combined()
    );
    match output.stdout.trim() {
        "supported" => true,
        reason @ ("otp_build_disabled"
        | "{error,eprotonosupport}"
        | "{error,esocktnosupport}"
        | "{error,enotsup}") => {
            eprintln!(
                "SKIP: {test}: pinned OTP SCTP is unavailable on this host ({reason}); SCTP behavior is unvalidated"
            );
            false
        }
        result => panic!(
            "{test}: SCTP host probe returned unexpected failure {result:?}: {}",
            output.stderr
        ),
    }
}
