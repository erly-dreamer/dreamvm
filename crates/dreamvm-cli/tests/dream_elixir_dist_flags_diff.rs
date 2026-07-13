//! Differential test (CB-3): the `elixir`/`iex` launchers must translate the
//! `bin/elixir` distribution switches (`--name`/`--sname`/`--cookie`) into erl
//! flags BEFORE `-extra`, so `dreamvm elixir --name X` starts a *distributed*
//! node -- the Phoenix/Elixir clustering contract.
//!
//! The bug: DREAM's `elixir_erl_flags` put ALL user args after `-extra`, so
//! `--name`/`--sname`/`--cookie` reached the `:elixir` CLI as plain args (which
//! Elixir ignores) instead of `bin/elixir`'s erl translation. Symptom:
//! `elixir --name X --cookie C -e '...Node.alive?()...'` printed
//! `alive=false node=nonode@nohost` instead of OTP's `alive=true node=X`.
//!
//! Parity contract (verified against the real `bin/elixir`, whose
//! `ELIXIR_CLI_DRY_RUN=1` output emits `-name X -setcookie C` before `-extra`):
//!   - `elixir --name X@host --cookie C` -> `Node.alive?() == true`, `node() == X@host`
//!   - `elixir --sname S --cookie C`     -> alive, `node()` starts with `S@`
//!   - `elixir --cookie C` (no name)     -> NOT distributed (control: `nonode@nohost`)
//!   - `iex --sname S --cookie C -e ...`  -> the dist flags translate through iex too
//!
//! The DREAM observable (`alive` + `node()`) IS the OTP-parity contract, so the
//! test asserts it directly rather than diffing stdout against an OTP-28-paired
//! oracle Elixir. DREAM runs its own embedded Elixir on the mise OTP 29.0.1, so
//! no external Elixir install is required; the test self-skips (green) when the
//! mise-pinned OTP 29.0.1 is absent.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The `mise`-pinned OTP install root DREAM boots against. `None` when absent.
fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

/// The DREAM binary under test (built with the default embedded-Elixir feature).
fn dream_bin() -> PathBuf {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"));
    assert!(bin.exists(), "CARGO_BIN_EXE_dreamvm missing: {bin:?}");
    bin
}

struct Run {
    stdout: String,
    stderr: String,
    timed_out: bool,
}

/// Run `cmd` with a wall-clock bound; distribution startup can be slow, so the
/// caller picks a generous budget.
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
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }

    let out = child.wait_with_output().expect("collect bounded command");
    Run {
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        timed_out,
    }
}

/// An Elixir `-e` payload that prints a single parseable line with the two
/// distribution observables.
const DIST_EVAL: &str = "IO.puts(\"DIST alive=#{Node.alive?()} node=#{node()}\")";

/// Pull the `DIST alive=.. node=..` line out of stdout.
fn dist_line(stdout: &str) -> Option<&str> {
    stdout.lines().find(|l| l.starts_with("DIST "))
}

fn dream_elixir(otp_root: &Path, args: &[&str]) -> Run {
    let mut cmd = Command::new(dream_bin());
    cmd.arg("elixir")
        .args(args)
        .env("DREAM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off");
    run_bounded(cmd, Duration::from_secs(40))
}

// ---------------------------------------------------------------------------
// Case 1: `--name X@host --cookie C` starts a distributed node named X@host
// ---------------------------------------------------------------------------

#[test]
fn elixir_name_flag_starts_distributed_node() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    let node = "dreamelxname@127.0.0.1";
    let run = dream_elixir(
        &otp_root,
        &["--name", node, "--cookie", "dreamck", "-e", DIST_EVAL],
    );
    assert!(
        !run.timed_out,
        "dreamvm elixir --name timed out; stderr:\n{}",
        run.stderr
    );
    let line = dist_line(&run.stdout).unwrap_or_else(|| {
        panic!(
            "no DIST line in stdout.\nstdout:\n{}\nstderr:\n{}",
            run.stdout, run.stderr
        )
    });
    assert_eq!(
        line,
        format!("DIST alive=true node={node}"),
        "`--name` must translate to `-name` before `-extra` so the node is \
         distributed (this was the nonode@nohost bug).\nstderr:\n{}",
        run.stderr
    );
}

// ---------------------------------------------------------------------------
// Case 2: `--sname S --cookie C` -- short name distributes, node() is S@<host>
// ---------------------------------------------------------------------------

#[test]
fn elixir_sname_flag_starts_distributed_node() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    let run = dream_elixir(
        &otp_root,
        &[
            "--sname",
            "dreamelxsname",
            "--cookie",
            "dreamck",
            "-e",
            DIST_EVAL,
        ],
    );
    assert!(
        !run.timed_out,
        "dreamvm elixir --sname timed out; stderr:\n{}",
        run.stderr
    );
    let line = dist_line(&run.stdout).unwrap_or_else(|| {
        panic!(
            "no DIST line in stdout.\nstdout:\n{}\nstderr:\n{}",
            run.stdout, run.stderr
        )
    });
    assert!(
        line.starts_with("DIST alive=true node=dreamelxsname@"),
        "`--sname` must distribute with a `<name>@<host>` node; got {line:?}\n\
         stderr:\n{}",
        run.stderr
    );
}

// ---------------------------------------------------------------------------
// Case 3 (control): `--cookie` alone does NOT distribute -- nonode@nohost
// ---------------------------------------------------------------------------

#[test]
fn elixir_cookie_only_stays_nonode_nohost() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    let run = dream_elixir(&otp_root, &["--cookie", "dreamck", "-e", DIST_EVAL]);
    assert!(
        !run.timed_out,
        "dreamvm elixir timed out; stderr:\n{}",
        run.stderr
    );
    let line = dist_line(&run.stdout).unwrap_or_else(|| {
        panic!(
            "no DIST line in stdout.\nstdout:\n{}\nstderr:\n{}",
            run.stdout, run.stderr
        )
    });
    assert_eq!(
        line, "DIST alive=false node=nonode@nohost",
        "`--cookie` without a name must NOT start distribution (matches OTP)."
    );
}

// ---------------------------------------------------------------------------
// Case 4: the `iex` launcher honours `--sname` too (dist flags translate
// through the `iex` -> `elixir --no-halt --erl "-user elixir" +iex` expansion).
// ---------------------------------------------------------------------------

#[test]
fn iex_sname_flag_starts_distributed_node() {
    use std::io::Write;

    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    // `iex` is genuinely interactive (`--no-halt` keeps the VM up), so feed a
    // `System.halt(0)` line on stdin: IEx runs the `-e` eval first (printing the
    // DIST line) and then evaluates the halt and exits. This exercises the full
    // `iex` -> `elixir --no-halt --erl "-user elixir" +iex` expansion live.
    let mut child = Command::new(dream_bin())
        .arg("iex")
        .args([
            "--sname",
            "dreamiexsname",
            "--cookie",
            "dreamck",
            "-e",
            DIST_EVAL,
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm iex");
    child
        .stdin
        .take()
        .expect("iex stdin")
        .write_all(b"System.halt(0)\n")
        .expect("write halt to iex stdin");

    let start = Instant::now();
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll iex") {
            Some(_) => break,
            None if start.elapsed() >= Duration::from_secs(40) => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    let out = child.wait_with_output().expect("collect iex");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();

    assert!(
        !timed_out,
        "dreamvm iex --sname timed out; stderr:\n{stderr}"
    );
    let line = dist_line(&stdout)
        .unwrap_or_else(|| panic!("no DIST line in stdout.\nstdout:\n{stdout}\nstderr:\n{stderr}"));
    assert!(
        line.starts_with("DIST alive=true node=dreamiexsname@"),
        "`iex --sname` must distribute too; got {line:?}\nstderr:\n{stderr}"
    );
}

// ---------------------------------------------------------------------------
// Case 5: `$ELIXIR_ERL_OPTIONS` is spliced into the erl args (before
// `-s elixir start_cli`), so an env-supplied `-name` distributes the node --
// the `bin/elixir` env-splice contract.
// ---------------------------------------------------------------------------

#[test]
fn elixir_erl_options_env_is_spliced_into_erl_flags() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    // No `--name` on the CLI; the node name comes ONLY from $ELIXIR_ERL_OPTIONS.
    let node = "dreamelxenv@127.0.0.1";
    let mut cmd = Command::new(dream_bin());
    cmd.arg("elixir")
        .args(["--cookie", "dreamck", "-e", DIST_EVAL])
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .env("ELIXIR_ERL_OPTIONS", format!("-name {node}"));
    let run = run_bounded(cmd, Duration::from_secs(40));
    assert!(
        !run.timed_out,
        "dreamvm elixir with $ELIXIR_ERL_OPTIONS timed out; stderr:\n{}",
        run.stderr
    );
    let line = dist_line(&run.stdout).unwrap_or_else(|| {
        panic!(
            "no DIST line in stdout.\nstdout:\n{}\nstderr:\n{}",
            run.stdout, run.stderr
        )
    });
    assert_eq!(
        line,
        format!("DIST alive=true node={node}"),
        "$ELIXIR_ERL_OPTIONS=`-name ..` must be spliced into the erl args so the \
         node distributes (bin/elixir env-splice contract).\nstderr:\n{}",
        run.stderr
    );
}
