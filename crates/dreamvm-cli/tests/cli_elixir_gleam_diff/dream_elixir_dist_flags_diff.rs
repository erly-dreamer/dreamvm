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
//! oracle Elixir. DREAM runs its own embedded Elixir on the mise-pinned OTP, so
//! no external Elixir install is required; the test self-skips (green) when the
//! mise-pinned OTP is absent.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[allow(unused_imports)]
use crate::support;

/// An Elixir `-e` payload that prints a single parseable line with the two
/// distribution observables.
const DIST_EVAL: &str = "IO.puts(\"DIST alive=#{Node.alive?()} node=#{node()}\")";

const WALL: Duration = Duration::from_secs(40);

/// A node name no other invocation in this process or any concurrent test
/// process shares.
fn unique_name(tag: &str) -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "{tag}{}x{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// `dreamvm <launcher> <args>` with the erl argument sources the cases do not
/// name cleared, so only the flags under test can distribute the node.
fn launcher(otp_root: &Path, launcher: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(support::dream_bin());
    cmd.arg(launcher)
        .args(args)
        .env("DREAMVM_OTP_ROOT", otp_root)
        .env("RUST_LOG", "off")
        .env_remove("ELIXIR_ERL_OPTIONS")
        .env_remove("ERL_AFLAGS")
        .env_remove("ERL_FLAGS")
        .env_remove("ERL_ZFLAGS");
    cmd
}

/// Require a clean exit and exactly one `DIST alive=.. node=..` row, and
/// return the row.
fn dist_row(run: &support::Run, what: &str) -> String {
    assert!(!run.timed_out, "{what} timed out; stderr:\n{}", run.stderr);
    assert!(
        run.status.success(),
        "{what} must exit successfully, got {:?}\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    let rows: Vec<&str> = run
        .stdout
        .lines()
        .filter(|l| l.starts_with("DIST "))
        .collect();
    assert_eq!(
        rows.len(),
        1,
        "{what} must print exactly one DIST row.\nstdout:\n{}\nstderr:\n{}",
        run.stdout,
        run.stderr
    );
    rows[0].to_owned()
}

/// The host part of a `DIST alive=true node=<name>@<host>` row; it must be
/// nonempty.
fn distributed_host<'a>(row: &'a str, name: &str) -> &'a str {
    let host = row
        .strip_prefix(&format!("DIST alive=true node={name}@"))
        .unwrap_or_else(|| panic!("expected a distributed `{name}@<host>` node; got {row:?}"));
    assert!(
        !host.is_empty() && !host.contains(char::is_whitespace),
        "node host must be nonempty; got {row:?}"
    );
    host
}

// ---------------------------------------------------------------------------
// Case 1: `--name X@host --cookie C` starts a distributed node named X@host
// ---------------------------------------------------------------------------

#[test]
fn elixir_name_flag_starts_distributed_node() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    let node = format!("{}@127.0.0.1", unique_name("dreamelxname"));
    let cmd = launcher(
        &otp_root,
        "elixir",
        &["--name", &node, "--cookie", "dreamck", "-e", DIST_EVAL],
    );
    let run = support::run_bounded(cmd, WALL);
    let row = dist_row(&run, "dreamvm elixir --name");
    assert_eq!(
        row,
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
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    let name = unique_name("dreamelxsname");
    let cmd = launcher(
        &otp_root,
        "elixir",
        &["--sname", &name, "--cookie", "dreamck", "-e", DIST_EVAL],
    );
    let run = support::run_bounded(cmd, WALL);
    let row = dist_row(&run, "dreamvm elixir --sname");
    distributed_host(&row, &name);
}

// ---------------------------------------------------------------------------
// Case 3 (control): `--cookie` alone does NOT distribute -- nonode@nohost
// ---------------------------------------------------------------------------

#[test]
fn elixir_cookie_only_stays_nonode_nohost() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    let cmd = launcher(
        &otp_root,
        "elixir",
        &["--cookie", "dreamck", "-e", DIST_EVAL],
    );
    let run = support::run_bounded(cmd, WALL);
    let row = dist_row(&run, "dreamvm elixir --cookie");
    assert_eq!(
        row, "DIST alive=false node=nonode@nohost",
        "`--cookie` without a name must NOT start distribution (matches OTP)."
    );
}

// ---------------------------------------------------------------------------
// Case 4: the `iex` launcher honours `--sname` too (dist flags translate
// through the `iex` -> `elixir --no-halt --erl "-user elixir" +iex` expansion).
// ---------------------------------------------------------------------------

#[test]
fn iex_sname_flag_starts_distributed_node() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    // `iex` is genuinely interactive (`--no-halt` keeps the VM up), so feed a
    // `System.halt(0)` line on stdin: IEx runs the `-e` eval first (printing the
    // DIST line) and then evaluates the halt and exits. This exercises the full
    // `iex` -> `elixir --no-halt --erl "-user elixir" +iex` expansion live.
    let name = unique_name("dreamiexsname");
    let mut cmd = launcher(
        &otp_root,
        "iex",
        &["--sname", &name, "--cookie", "dreamck", "-e", DIST_EVAL],
    );
    let run = support::spawn_bounded_with_input(&mut cmd, b"System.halt(0)\n").wait(WALL);
    let row = dist_row(&run, "dreamvm iex --sname");
    distributed_host(&row, &name);
}

// ---------------------------------------------------------------------------
// Case 5: `$ELIXIR_ERL_OPTIONS` is spliced into the erl args (before
// `-s elixir start_cli`), so an env-supplied `-name` distributes the node --
// the `bin/elixir` env-splice contract.
// ---------------------------------------------------------------------------

#[test]
fn elixir_erl_options_env_is_spliced_into_erl_flags() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP (run `mise install`)");
        return;
    };

    // No `--name` on the CLI; the node name comes ONLY from $ELIXIR_ERL_OPTIONS.
    let node = format!("{}@127.0.0.1", unique_name("dreamelxenv"));
    let mut cmd = launcher(
        &otp_root,
        "elixir",
        &["--cookie", "dreamck", "-e", DIST_EVAL],
    );
    cmd.env("ELIXIR_ERL_OPTIONS", format!("-name {node}"));
    let run = support::run_bounded(cmd, WALL);
    let row = dist_row(&run, "dreamvm elixir with $ELIXIR_ERL_OPTIONS");
    assert_eq!(
        row,
        format!("DIST alive=true node={node}"),
        "$ELIXIR_ERL_OPTIONS=`-name ..` must be spliced into the erl args so the \
         node distributes (bin/elixir env-splice contract).\nstderr:\n{}",
        run.stderr
    );
}
