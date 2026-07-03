//! End-to-end differential for the `$HOME/.erlang` user startup file vs OTP 29.0.1.
//!
//! OTP's default `erl` boot evaluates `$HOME/.erlang` (via `c:erlangrc/0`, dispatched
//! as the boot script's trailing `{apply, {c, erlangrc, []}}`) BEFORE it runs the
//! `-s`/`-eval`/`-run` command-line MFAs (`init:start_em/1` runs after `do_boot`
//! completes). `erl -boot no_dot_erlang` (the boot the Elixir family / erlc / escript
//! use) omits the erlangrc apply, so `.erlang` is NOT evaluated there.
//!
//! DREAM's bare `daemon`/`erl` lazy-load path (no `--boot`) is the OTP-default-`erl`
//! equivalent, so it must evaluate `.erlang` at the same point in boot. This test
//! pins both facts against the real OTP `erl`:
//!
//!   * default boot: `.erlang` runs, and its side effect is visible to `-eval`
//!     (proving `.erlang` is evaluated BEFORE the `-eval` MFA, matching OTP order);
//!   * `-boot no_dot_erlang`: `.erlang` is NOT evaluated.
//!
//! The observable is a `persistent_term` key set by `.erlang` and read back by the
//! `-eval` expression: global, survives across the erlangrc-eval process and the
//! shim process, and identical on OTP and DREAM.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn otp_erl(otp_root: &Path) -> PathBuf {
    otp_root.join("bin").join("erl")
}

fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

/// Create an isolated `$HOME` containing a `.erlang` that records, in a
/// `persistent_term` key, that it ran.
fn make_home(tag: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let home = std::env::temp_dir().join(format!(
        "dream-dot-erlang-{tag}-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&home).expect("mkdir isolated HOME");
    std::fs::write(
        home.join(".erlang"),
        "persistent_term:put({dream_dot_erlang, ran}, true).\n",
    )
    .expect("write .erlang");
    home
}

/// The `-eval` expression reads the key `.erlang` would have set. On a boot that
/// evaluated `.erlang` first, it prints `true`; otherwise the default `false`.
const EVAL: &str =
    "io:format(\"dot_erlang_ran=~p~n\", [persistent_term:get({dream_dot_erlang, ran}, false)])";

/// Run a node with `prefix` args (the DREAM `erl` subcommand, or none for OTP `erl`),
/// under an isolated `$HOME`, and return the `tag=value` stdout lines.
fn run_node(bin: &Path, prefix: &[&str], extra: &[&str], home: &Path, otp_root: &Path) -> String {
    let mut cmd = Command::new(bin);
    cmd.args(prefix)
        .arg("-noshell")
        .args(extra)
        .args(["-eval", EVAL, "-s", "init", "stop"])
        .env("HOME", home)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = cmd.output().expect("spawn node");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains('='))
        .map(|l| format!("{l}\n"))
        .collect()
}

/// DREAM's default (lazy-load) `erl` boot must evaluate `$HOME/.erlang` before the
/// `-eval` MFA, exactly like OTP's default `erl`.
#[test]
fn dot_erlang_default_boot_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let home = make_home("default");

    let otp_out = run_node(&otp_erl(&otp_root), &[], &[], &home, &otp_root);
    let dream_out = run_node(&dream_bin(), &["erl"], &[], &home, &otp_root);
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        otp_out.trim(),
        "dot_erlang_ran=true",
        "OTP baseline unexpected; check erl/.erlang"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM default boot did not evaluate $HOME/.erlang like OTP 29.0.1\n\
         --- OTP ---\n{otp_out}\n--- DREAM ---\n{dream_out}"
    );
}

/// `-boot no_dot_erlang` must NOT evaluate `$HOME/.erlang`, on both runtimes.
#[test]
fn no_dot_erlang_boot_skips_startup_file_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let home = make_home("nodot");

    let extra = ["-boot", "no_dot_erlang"];
    let otp_out = run_node(&otp_erl(&otp_root), &[], &extra, &home, &otp_root);
    let dream_out = run_node(&dream_bin(), &["erl"], &extra, &home, &otp_root);
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        otp_out.trim(),
        "dot_erlang_ran=false",
        "OTP baseline unexpected; -boot no_dot_erlang should skip .erlang"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM -boot no_dot_erlang diverged from OTP 29.0.1 on .erlang skip\n\
         --- OTP ---\n{otp_out}\n--- DREAM ---\n{dream_out}"
    );
}
