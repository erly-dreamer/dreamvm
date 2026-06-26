//! Differential test (B1): on-demand `net_kernel:start/1,2`.
//!
//! A non-distributed node (started with NO `-sname`/`-name`) that calls
//! `net_kernel:start([Name, shortnames])` must bring DREAM's own distribution
//! listener up on-demand and return `{ok, Pid}`, with `node()` becoming
//! `Name@<host>`, `is_alive()` becoming `true`, and `nodes()` staying `[]`
//! (no second node) -- matching OTP 29 exactly. Today's deliberate
//! `prim_inet:open` stub makes the BEAM-native programmatic dist-start path
//! crash `{error, eafnosupport}` / `nodistribution`; B1 intercepts
//! `net_kernel:start/1,2` and drives the bring-up from the scheduler drive loop.
//!
//! ## Why the DREAM eval spawns a process
//!
//! DREAM runs a `-eval` boot expression inside the boot executor
//! (`BootExecutor::drive_until_exit`), which itself runs inside
//! `runtime.block_on(run_node(..))`. The on-demand bring-up is async (binds a
//! listener, registers with EPMD) and is driven by `drive_scheduler_until_signal`
//! -- the scheduler drive loop that runs AFTER the boot eval returns. A
//! `net_kernel:start` called from the boot-eval expression *itself* would trap
//! before that loop exists. So the test triggers it from a spawned process
//! (the common real shape: application code / a worker / the shell), which the
//! drive loop runs and whose trap the drive loop resolves. The OBSERVABLE
//! result is identical to OTP; only the trigger site differs, due to DREAM's
//! boot-eval architecture. OTP's `-eval` runs in the `init` process, which can
//! block on the start directly, so the OTP reference calls it inline.
//!
//! ## EPMD isolation
//!
//! Each case runs against a private `epmd` on an ephemeral port (via the
//! OTP-standard `ERL_EPMD_PORT`, honoured by real `epmd`/`erl` and by DREAM's
//! on-demand bring-up). The private epmd is a reaped child (killed on drop), so
//! the test never touches the well-known 4369 and leaks no daemon.
//!
//! Skips when the mise-pinned OTP 29.0.1 is not installed.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.join("bin/erl").exists().then_some(root)
}

fn dream_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_dreamvm"))
}

/// A likely-free TCP port (bind-and-drop probe), used for the private epmd.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral")
        .local_addr()
        .expect("local_addr")
        .port()
}

/// A private `epmd` from the pinned mise OTP, killed on drop so no daemon leaks.
struct EpmdGuard {
    epmd: Child,
}

impl EpmdGuard {
    fn start(otp_root: &Path, port: u16) -> std::io::Result<Self> {
        // Foreground child (NOT `-daemon`) so the `Child` handle is the real
        // process and `kill()` actually reaps it.
        let epmd = Command::new(otp_root.join("bin/epmd"))
            .env("ERL_EPMD_PORT", port.to_string())
            .args(["-port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::sleep(Duration::from_millis(300));
        Ok(Self { epmd })
    }
}

impl Drop for EpmdGuard {
    fn drop(&mut self) {
        let _ = self.epmd.kill();
        let _ = self.epmd.wait();
    }
}

/// Run a command to completion and return trimmed stdout (ignores exit code).
fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Extract the `RESULT={...}` / `OTP={...}` payload line emitted by the eval.
fn tagged_line<'a>(out: &'a str, tag: &str) -> Option<&'a str> {
    out.lines().find_map(|l| l.trim().strip_prefix(tag))
}

// ---------------------------------------------------------------------------
// Case 1: on-demand start brings up the listener + identity, matching OTP.
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_start_brings_up_distribution_matching_otp() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match EpmdGuard::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    // --- OTP reference: net_kernel:start inline in the init eval ---
    // OTP prints `OTP={Node, IsAlive, Nodes}` where Node = otpref@<host>.
    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,_}=net_kernel:start([otpref,shortnames]), \
                 io:format(\"OTP=~p~n\",[{node(),is_alive(),nodes()}]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let otp = tagged_line(&otp_out, "OTP=")
        .unwrap_or_else(|| panic!("OTP reference produced no OTP= line; got {otp_out:?}"));
    // Sanity-check the OTP reference shape: {otpref@host, true, []}.
    assert!(
        otp.starts_with("{otpref@") && otp.ends_with(",true,[]}"),
        "OTP reference must be {{otpref@host,true,[]}}; got {otp:?}"
    );
    let otp_host = otp
        .strip_prefix("{otpref@")
        .and_then(|s| s.split(',').next())
        .expect("otp host part")
        .to_string();
    assert!(
        !otp_host.is_empty(),
        "OTP host part must be non-empty: {otp:?}"
    );

    // --- DREAM under test: spawn-then-drive-loop (see module docs) ---
    // Prints `RESULT={Start, Node, IsAlive, Nodes}`.
    let dream_out = stdout_of(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-eval",
                // Watchdog: guarantee the node exits within the budget even if a
                // regression makes the start hang, so the test fails fast on a
                // missing RESULT rather than blocking forever.
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 spawn(fun() -> \
                   {ok,P}=net_kernel:start([n1,shortnames]), \
                   io:format(\"RESULT=~p~n\",[{is_pid(P),node(),is_alive(),nodes()}]), \
                   halt(0) end), ok.",
            ])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "RESULT=")
        .unwrap_or_else(|| panic!("DREAM produced no RESULT= line; got {dream_out:?}"));

    // {ok, Pid} -> is_pid(P) == true; node() == n1@<same host as OTP>;
    // is_alive() == true; nodes() == [].
    let expected = format!("{{true,n1@{otp_host},true,[]}}");
    assert_eq!(
        dream, expected,
        "B1: on-demand net_kernel:start must bring up the listener + identity \
         matching OTP.\n  OTP host: {otp_host}\n  expected: {expected}\n  DREAM:    {dream}"
    );
}

// ---------------------------------------------------------------------------
// Case 2: a second start returns {error, {already_started, Pid}} (OTP shape).
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_second_start_reports_already_started() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.1 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match EpmdGuard::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let dream_out = stdout_of(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-eval",
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 spawn(fun() -> \
                   {ok,P1}=net_kernel:start([n2,shortnames]), \
                   R2=net_kernel:start([n2,shortnames]), \
                   io:format(\"DOUBLE=~p~n\",[{is_pid(P1),R2}]), \
                   halt(0) end), ok.",
            ])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "DOUBLE=")
        .unwrap_or_else(|| panic!("DREAM produced no DOUBLE= line; got {dream_out:?}"));

    // OTP: a second start on an already-distributed node returns
    // {error, {already_started, Pid}} where Pid is the live net_kernel.
    assert!(
        dream.starts_with("{true,{error,{already_started,<") && dream.ends_with(">}}}"),
        "B1: a second net_kernel:start must report {{error,{{already_started,Pid}}}}; \
         got {dream:?}"
    );
}
