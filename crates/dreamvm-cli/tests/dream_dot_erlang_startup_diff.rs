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

use std::io::Write;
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

// ---------------------------------------------------------------------------
// Interactive REPL path (#191/#120)
// ---------------------------------------------------------------------------
//
// The `-noshell` tests above pin the SCRIPTED path: erlangrc runs to completion
// before the `-eval` MFA. The interactive REPL is the harder case -- OTP's
// `user_drv` starts consuming stdin concurrently with boot, so without a gate a
// piped first line could evaluate BEFORE erlangrc's in-VM effects land. OTP
// avoids this because `shell:server/1` blocks on
// `init:notify_when_started/1`/`init:wait_until_started/0` until `init` reports
// `started`, which it does only after the boot script's trailing
// `{apply,{c,erlangrc,[]}}`. DREAM mirrors that ordering; this test pins it
// differentially against the real OTP `erl` over a piped interactive session.

/// The interactive first line reads the key `.erlang` set and prints it wrapped
/// in a distinctive marker (so it is greppable regardless of prompt/banner
/// formatting differences between the two runtimes), then halts.
const INTERACTIVE_PROBE: &str = "io:format(\"@@dot_erlang_ran=~p@@~n\", \
     [persistent_term:get({dream_dot_erlang, ran}, false)]), init:stop().\n";

/// Extract the `@@dot_erlang_ran=<VALUE>@@` marker value from interactive stdout.
fn marker_value(stdout: &str) -> Option<String> {
    stdout
        .split_once("@@dot_erlang_ran=")
        .and_then(|(_, rest)| {
            rest.split_once("@@")
                .map(|(value, _)| value.trim().to_string())
        })
}

/// Drive `bin` (with `prefix`, e.g. the DREAM `erl` subcommand, or none for OTP
/// `erl`) as an INTERACTIVE piped REPL under an isolated `$HOME`: feed
/// [`INTERACTIVE_PROBE`] on stdin and return the marker value the first
/// evaluated line printed.
fn run_interactive(bin: &Path, prefix: &[&str], home: &Path, otp_root: &Path) -> Option<String> {
    let mut child = Command::new(bin)
        .args(prefix)
        // No `-noshell`: this is the interactive shell path under test.
        .env("HOME", home)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn interactive node");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(INTERACTIVE_PROBE.as_bytes())
        .expect("write probe to stdin");
    // stdin dropped here -> EOF, so the REPL terminates even if `init:stop()`
    // somehow did not fire.
    let out = child.wait_with_output().expect("await interactive node");
    marker_value(&String::from_utf8_lossy(&out.stdout))
}

/// The INTERACTIVE `dreamvm erl` REPL must evaluate `$HOME/.erlang` before its
/// first prompt is served, so the first piped input line observes the effect --
/// exactly like OTP's `erl`. This is the interactive analogue of
/// [`dot_erlang_default_boot_matches_otp`]; it is what closes #191/#120.
#[test]
fn dot_erlang_interactive_repl_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let home = make_home("interactive");

    let otp_out = run_interactive(&otp_erl(&otp_root), &[], &home, &otp_root);
    let dream_out = run_interactive(&dream_bin(), &["erl"], &home, &otp_root);
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        otp_out.as_deref(),
        Some("true"),
        "OTP baseline unexpected: an interactive `erl` must evaluate $HOME/.erlang \
         before the first prompt (got {otp_out:?})"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM interactive REPL did not evaluate $HOME/.erlang before the first \
         input line like OTP 29.0.1 (the #191/#120 boot-vs-shell-input race)\n\
         --- OTP ---\n{otp_out:?}\n--- DREAM ---\n{dream_out:?}"
    );
}

/// A no-`.erlang` interactive REPL must NOT hang: the ordering gate has to be
/// released even when erlangrc finds no startup file. Guards against a wedge
/// where the shell parks in `init:wait_until_started/0` forever.
#[test]
fn interactive_repl_without_dot_erlang_does_not_hang() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    // An isolated HOME with NO `.erlang`.
    let home = std::env::temp_dir().join(format!(
        "dream-dot-erlang-nofile-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&home).expect("mkdir isolated HOME");

    // The probe reads the (never-set) key, so the marker must be `false` -- and
    // crucially, the REPL must reach the first eval at all (no hang).
    let dream_out = run_interactive(&dream_bin(), &["erl"], &home, &otp_root);
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        dream_out.as_deref(),
        Some("false"),
        "no-.erlang interactive REPL must still serve its first prompt (gate \
         released with no subscribers); got {dream_out:?}"
    );
}

// ---------------------------------------------------------------------------
// `erl` SYMLINK launcher path (#139)
// ---------------------------------------------------------------------------
//
// The tests above drive the `dreamvm erl` SUBcommand. This section drives the
// `erl` SYMLINK launcher (`argv[0]` basename == `erl` -> `run_as_erl_tool`),
// which OTP's compat install and Gleam/rebar tooling use. Before #139 the
// symlink path set `eval_erlangrc: false` unconditionally, so a bare `erl`
// interactive session never ran `$HOME/.erlang` -- diverging from OTP, whose
// `erl` runs erlangrc on any default-system boot. These pin parity for BOTH the
// interactive REPL (with the boot-vs-input ordering gate) and `-noshell`, using
// a `.erlang` that exercises `code:add_pathz/1` AND `persistent_term:put/2` so
// the observable spans both the code path and the global term store.

/// Symlink the DREAM binary as `erl` in a fresh dir so the basename launcher
/// (`is_otp_shim_invocation` -> `run_as_erl`) fires, and return the symlink path.
fn make_erl_symlink() -> (tempfile::TempDir, PathBuf) {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().expect("tempdir for erl symlink");
    let link = dir.path().join("erl");
    symlink(dream_bin(), &link).expect("symlink erl -> dreamvm");
    (dir, link)
}

/// Isolated `$HOME` whose `.erlang` adds an `ebin` dir to the code path and
/// records a `persistent_term` flag. Returns `(home, ebin_abs_path_string)`.
fn make_home_with_pathz(tag: &str) -> (PathBuf, String) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let home = std::env::temp_dir().join(format!(
        "dream-erlrc-symlink-{tag}-{}-{stamp}",
        std::process::id()
    ));
    let ebin = home.join("erlrc_ebin");
    std::fs::create_dir_all(&ebin).expect("mkdir isolated HOME + ebin");
    let ebin_str = ebin.to_str().expect("utf8 ebin path").to_string();
    // Two forms: add the ebin to the code path, and record that erlangrc ran.
    std::fs::write(
        home.join(".erlang"),
        format!(
            "code:add_pathz(\"{ebin_str}\").\n\
             persistent_term:put({{dream_erlrc_pathz, ran}}, true).\n"
        ),
    )
    .expect("write .erlang");
    (home, ebin_str)
}

/// The observable: `{erlangrc_flag, ebin_on_path}` -- both `true` only when
/// `.erlang` ran before this expression was evaluated.
fn pathz_expr(ebin: &str) -> String {
    format!(
        "io:format(\"@@erlrc={{~p,~p}}@@~n\", \
         [persistent_term:get({{dream_erlrc_pathz, ran}}, false), \
          lists:member(\"{ebin}\", code:get_path())])"
    )
}

/// Extract the `@@erlrc=<VALUE>@@` marker (`{true,true}` / `{false,false}`).
fn erlrc_marker(stdout: &str) -> Option<String> {
    stdout.split_once("@@erlrc=").and_then(|(_, rest)| {
        rest.split_once("@@")
            .map(|(value, _)| value.trim().to_string())
    })
}

/// The INTERACTIVE `erl`-SYMLINK REPL must evaluate `$HOME/.erlang` before its
/// first prompt, so the first piped line observes both erlangrc effects --
/// exactly like OTP's `erl`. Symlink analogue of
/// [`dot_erlang_interactive_repl_matches_otp`]; closes #139.
#[test]
fn erl_symlink_interactive_repl_runs_dot_erlang_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let (home, ebin) = make_home_with_pathz("interactive");
    let probe = format!("{}, init:stop().\n", pathz_expr(&ebin));

    let drive = |bin: &Path| -> Option<String> {
        let mut child = Command::new(bin)
            .env("HOME", &home)
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn interactive erl");
        child
            .stdin
            .take()
            .expect("child stdin")
            .write_all(probe.as_bytes())
            .expect("write probe");
        let out = child.wait_with_output().expect("await interactive erl");
        erlrc_marker(&String::from_utf8_lossy(&out.stdout))
    };

    let otp_out = drive(&otp_erl(&otp_root));
    let (_symdir, erl_link) = make_erl_symlink();
    let dream_out = drive(&erl_link);
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        otp_out.as_deref(),
        Some("{true,true}"),
        "OTP baseline: interactive `erl` must run $HOME/.erlang (code:add_pathz + \
         persistent_term) before the first prompt (got {otp_out:?})"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM erl-symlink interactive REPL did not run $HOME/.erlang before the \
         first input line like OTP 29.0.1 (#139)\n--- OTP ---\n{otp_out:?}\n\
         --- DREAM ---\n{dream_out:?}"
    );
}

/// The `-noshell` `erl`-SYMLINK path must also run `$HOME/.erlang` before the
/// `-eval` MFA -- `-noshell` only suppresses the shell, not the default-system
/// boot's erlangrc. No ordering gate is needed (no interactive input).
#[test]
fn erl_symlink_noshell_runs_dot_erlang_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let (home, ebin) = make_home_with_pathz("noshell");
    let expr = pathz_expr(&ebin);

    let run = |bin: &Path| -> String {
        let out = Command::new(bin)
            .args(["-noshell", "-eval", &expr, "-s", "init", "stop"])
            .env("HOME", &home)
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .expect("spawn -noshell erl");
        erlrc_marker(&String::from_utf8_lossy(&out.stdout)).unwrap_or_default()
    };

    let otp_out = run(&otp_erl(&otp_root));
    let (_symdir, erl_link) = make_erl_symlink();
    let dream_out = run(&erl_link);
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        otp_out, "{true,true}",
        "OTP baseline: `erl -noshell -eval` must still run $HOME/.erlang \
         (got {otp_out:?})"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM erl-symlink -noshell diverged from OTP 29.0.1 on .erlang (#139)\n\
         --- OTP ---\n{otp_out}\n--- DREAM ---\n{dream_out}"
    );
}

/// An `erl`-SYMLINK with an explicit user `-boot no_dot_erlang` must NOT run
/// `$HOME/.erlang` -- the user boot owns its own erlangrc decision, matching OTP.
/// Guards the `!user_supplied_boot` half of the #139 gate.
#[test]
fn erl_symlink_explicit_no_dot_erlang_skips_startup_file_matches_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    let (home, ebin) = make_home_with_pathz("explicitboot");
    let expr = pathz_expr(&ebin);

    let run = |bin: &Path| -> String {
        let out = Command::new(bin)
            .args([
                "-boot",
                "no_dot_erlang",
                "-noshell",
                "-eval",
                &expr,
                "-s",
                "init",
                "stop",
            ])
            .env("HOME", &home)
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .expect("spawn -boot no_dot_erlang erl");
        erlrc_marker(&String::from_utf8_lossy(&out.stdout)).unwrap_or_default()
    };

    let otp_out = run(&otp_erl(&otp_root));
    let (_symdir, erl_link) = make_erl_symlink();
    let dream_out = run(&erl_link);
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        otp_out, "{false,false}",
        "OTP baseline: explicit `-boot no_dot_erlang` must skip $HOME/.erlang \
         (got {otp_out:?})"
    );
    assert_eq!(
        dream_out, otp_out,
        "DREAM erl-symlink -boot no_dot_erlang diverged from OTP 29.0.1 (#139)\n\
         --- OTP ---\n{otp_out}\n--- DREAM ---\n{dream_out}"
    );
}

/// A no-`.erlang` `erl`-SYMLINK interactive REPL must NOT hang: the ordering gate
/// is armed for the symlink path too and must release with no subscribers.
#[test]
fn erl_symlink_interactive_without_dot_erlang_does_not_hang() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise OTP 29.0.1");
        return;
    };
    // Isolated HOME with NO `.erlang`, but a real ebin dir for the probe string.
    let home = std::env::temp_dir().join(format!(
        "dream-erlrc-symlink-nofile-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let ebin = home.join("erlrc_ebin");
    std::fs::create_dir_all(&ebin).expect("mkdir isolated HOME + ebin");
    let ebin_str = ebin.to_str().expect("utf8 ebin path").to_string();
    let probe = format!("{}, init:stop().\n", pathz_expr(&ebin_str));

    let (_symdir, erl_link) = make_erl_symlink();
    let mut child = Command::new(&erl_link)
        .env("HOME", &home)
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn interactive erl symlink");
    child
        .stdin
        .take()
        .expect("child stdin")
        .write_all(probe.as_bytes())
        .expect("write probe");
    let out = child.wait_with_output().expect("await interactive erl");
    let dream_out = erlrc_marker(&String::from_utf8_lossy(&out.stdout));
    let _ = std::fs::remove_dir_all(&home);

    assert_eq!(
        dream_out.as_deref(),
        Some("{false,false}"),
        "no-.erlang erl-symlink REPL must still serve its first prompt (gate \
         released with no subscribers); got {dream_out:?}"
    );
}
