//! End-to-end differential test for `dream erlc`: compile a real `.erl` to
//! `.beam` and prove behavioural equality with OTP-29's own `erlc`.
//!
//! This is the CB-1 DoD (`docs/design/compat-binary-tree.md`): `dream erlc
//! <file.erl>` compiles a real source to bytecode without a system OTP
//! emulator -- consuming OTP's own `erl_compile.beam`/`compile.beam` on
//! DREAM's VM (ADR 0012). The launcher (`main.rs::erlc_erl_flags`) assembles
//! `-noinput -mode minimal -boot no_dot_erlang -s erl_compile compile_cmdline
//! -extra <args>` (mirroring `erts/etc/common/erlc.c:307-311`) and runs it
//! through `run_as_erl`.
//!
//! ## The kernel-IO unblock under test
//!
//! `erl_compile:compile_cmdline1/1` (the compile worker) does
//! `group_leader(whereis(standard_error), self())` before writing any output
//! (`lib/stdlib/src/erl_compile.erl:71-72`). OTP's real `standard_error`
//! kernel_sup child drives the `prim_tty` NIF stack, which DREAM does not
//! load, so that child dies and `whereis(standard_error)` was `undefined` --
//! `group_leader(undefined, _)` raised `badarg` and the compile failed before
//! a `.beam` was written. The daemon now brings up a faithful headless
//! `standard_error` (and `user`) io_server during boot
//! (`daemon_cmd.rs::register_kernel_io_processes` ->
//! `dreamvm_user_io:ensure_kernel_io/0`), closing that gap.
//!
//! ## Why behavioural, not byte, equality
//!
//! The compile-info (`CInf`) chunk embeds the source path + a build timestamp,
//! so two compiles of the same source are not byte-identical even between two
//! OTP runs. The functional chunks (`Code`/`AtU8`/`ExpT`/`ImpT`/`LitT`) match;
//! the contract this test asserts is "the DREAM-compiled `.beam` loads and its
//! functions return the same results as the OTP-compiled `.beam`."

use std::path::PathBuf;
use std::process::Command;

/// The `mise`-pinned OTP install root. `None` when not installed (CI without
/// `mise install` skips rather than fails).
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = std::path::Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// Path to the OTP `erl` / `erlc` binaries in the pinned install.
fn otp_bin(otp_root: &std::path::Path, name: &str) -> PathBuf {
    otp_root.join("bin").join(name)
}

const PROBE_SRC: &str = r#"-module(cb_erlc_probe).
-export([add/2, greet/0, roundtrip/1]).

add(A, B) -> A + B.

greet() -> "compiled by dream erlc".

roundtrip(X) -> binary_to_term(term_to_binary(X)).
"#;

/// `dream erlc cb_erlc_probe.erl` produces a `.beam` that loads under OTP and
/// returns results identical to OTP-erlc's own output for the same source.
#[test]
fn dream_erlc_compiles_real_source_with_otp_equivalent_behaviour() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skip: dream_erlc_compiles_real_source_with_otp_equivalent_behaviour requires \
             mise-pinned OTP 29.0.1 (run `mise install` to provision it)"
        );
        return;
    };

    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm-cli"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm-cli missing: {bin:?}");

    let tmp = tempdir();
    let src = tmp.join("cb_erlc_probe.erl");
    std::fs::write(&src, PROBE_SRC).expect("write probe source");

    // --- compile with `dream erlc` into the dream/ subdir ------------------
    let dream_out = tmp.join("dream");
    std::fs::create_dir_all(&dream_out).expect("mkdir dream_out");
    let status = Command::new(&bin)
        .arg("erlc")
        .arg("-o")
        .arg(&dream_out)
        .arg(&src)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .status()
        .expect("spawn dream erlc");
    assert!(status.success(), "dream erlc exited non-zero: {status:?}");

    let dream_beam = dream_out.join("cb_erlc_probe.beam");
    assert!(
        dream_beam.is_file(),
        "dream erlc did not write {}; the kernel IO tree (standard_error) \
         must be registered so erl_compile's group_leader(whereis(standard_error)) \
         does not badarg",
        dream_beam.display()
    );

    // --- compile the same source with OTP erlc into otp/ -------------------
    let otp_out = tmp.join("otp");
    std::fs::create_dir_all(&otp_out).expect("mkdir otp_out");
    let status = Command::new(otp_bin(&otp_root, "erlc"))
        .arg("-o")
        .arg(&otp_out)
        .arg(&src)
        .status()
        .expect("spawn OTP erlc");
    assert!(status.success(), "OTP erlc exited non-zero: {status:?}");
    let otp_beam = otp_out.join("cb_erlc_probe.beam");
    assert!(otp_beam.is_file(), "OTP erlc did not write {otp_beam:?}");

    // --- differential: load each beam under OTP `erl` and compare results --
    let probe_expr = "io:format(\"~p|~ts|~p~n\", \
        [cb_erlc_probe:add(40, 2), cb_erlc_probe:greet(), \
         cb_erlc_probe:roundtrip({ok, [1, 2, 3]})]), halt().";

    let dream_result = run_under_otp_erl(&otp_root, &dream_out, probe_expr);
    let otp_result = run_under_otp_erl(&otp_root, &otp_out, probe_expr);

    assert_eq!(
        dream_result.trim(),
        "42|compiled by dream erlc|{ok,[1,2,3]}",
        "DREAM-compiled beam produced unexpected results: {dream_result:?}"
    );
    assert_eq!(
        dream_result.trim(),
        otp_result.trim(),
        "DREAM-erlc and OTP-erlc compiled beams must behave identically; \
         dream={dream_result:?} otp={otp_result:?}"
    );
}

/// Run an expression under OTP `erl` with `Dir` on the code path, returning
/// trimmed stdout.
fn run_under_otp_erl(otp_root: &std::path::Path, code_dir: &std::path::Path, expr: &str) -> String {
    let out = Command::new(otp_bin(otp_root, "erl"))
        .arg("-noshell")
        .arg("-pa")
        .arg(code_dir)
        .arg("-eval")
        .arg(expr)
        .output()
        .expect("spawn OTP erl");
    assert!(
        out.status.success(),
        "OTP erl failed loading {}: stderr={}",
        code_dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A unique temp dir under the system tempdir; cleaned up best-effort on drop
/// is unnecessary for a one-shot test, so we leak it (the OS reaps /tmp).
fn tempdir() -> PathBuf {
    let mut p = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    p.push(format!("dream-erlc-test-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&p).expect("create tempdir");
    p
}
