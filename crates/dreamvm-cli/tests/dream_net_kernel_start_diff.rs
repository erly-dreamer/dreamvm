//! Differential tests for on-demand `net_kernel:start/1,2`.
//!
//! A non-distributed node (started with NO `-sname`/`-name`) that calls
//! `net_kernel:start([Name, shortnames])` must bring DREAM's own distribution
//! listener up on-demand and return `{ok, Pid}`, with `node()` becoming
//! `Name@<host>`, `is_alive()` becoming `true`, and `nodes()` staying `[]`
//! (no second node), matching OTP 29. The loaded OTP supervisors admit the
//! original native child, whose readiness joins the transport drive loop.
//!
//! ## Call sites covered
//!
//! The suite covers calls from an ordinary spawned process and calls made
//! directly by the synchronous boot expression. The latter exercises the boot
//! executor's idle hook and the handoff of live distribution state to the
//! long-running drive loop.
//!
//! ## EPMD isolation
//!
//! Each case runs against a private `epmd` on an ephemeral port (via the
//! OTP-standard `ERL_EPMD_PORT`, honoured by real `epmd`/`erl` and by DREAM's
//! on-demand bring-up). The private epmd is a reaped child (killed on drop), so
//! the test never touches the well-known 4369 and leaks no daemon.
//!
//! Skips when the mise-pinned OTP 29.0.5 is not installed.

use dreamvm_test_toolchain::{SpawnedEpmd, free_port};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

mod support;

/// A real OTP peer node (`erl -sname <node>`) on the private epmd, kept alive
/// for the test and reaped on drop. Used to exercise the on-demand bring-up's
/// cross-node serving (connect + handshake + registered echo).
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        Self::start_with_visibility(otp_root, epmd_port, node, cookie, false)
    }

    fn start_with_visibility(
        otp_root: &Path,
        epmd_port: u16,
        node: &str,
        cookie: &str,
        hidden: bool,
    ) -> std::io::Result<Self> {
        let mut command = Command::new(otp_root.join("bin/erl"));
        if hidden {
            command.arg("-hidden");
        }
        let peer = command
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                // A tiny registered echo keeps the cross-node assertion
                // independent of net_adm/global's wider synchronization
                // protocol. Stay alive well past the test, then halt so a
                // missed kill does not leak a daemon.
                "-eval",
                "Echo = fun Loop() -> \
                     receive {From,Msg} -> \
                         From ! {dream_dynamic_echo,Msg}, Loop() \
                     end \
                 end, \
                 register(dream_dynamic_echo, spawn(Echo)), \
                 timer:sleep(60000), halt().",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // Give the peer time to register with epmd before the pinger dials it.
        std::thread::sleep(Duration::from_millis(1500));
        Ok(Self { peer })
    }
}

impl Drop for PeerGuard {
    fn drop(&mut self) {
        let _ = self.peer.kill();
        let _ = self.peer.wait();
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
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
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
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "2:2",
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
        "on-demand net_kernel:start must bring up the listener + identity \
         matching OTP.\n  OTP host: {otp_host}\n  expected: {expected}\n  DREAM:    {dream}"
    );
}

// ---------------------------------------------------------------------------
// Case 2: a second start returns {error, {already_started, Pid}} (OTP shape).
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_second_start_reports_already_started() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "2:2",
                "-eval",
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 spawn(fun() -> \
                   {ok,P1}=net_kernel:start([n2,shortnames]), \
                   R2=net_kernel:start([n2,shortnames]), \
                   {error,{already_started,P1}}=R2, \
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
        "a second net_kernel:start must report {{error,{{already_started,Pid}}}}; \
         got {dream:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 3: pre-start local pids retag to the started node name.
//
// A pid minted BEFORE net_kernel:start carries the non-distributed identity;
// after the node comes up, OTP's `node/1` of that pre-start pid reports the
// started name (OTP tags local pids with a node *index* and updates index 0's
// name on start, so the retag is observable without rewriting the pid). DREAM's
// Internal pid retains its VM domain, and `node/1` projects that domain's
// complete current wire snapshot. This case captures a pre-start pid (`P0`)
// and the worker's own pre-start `self()`, then asserts both report the started
// name after the start, byte-matching OTP.
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_start_retags_pre_start_local_pids() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    // --- OTP reference: capture a pre-start pid, start, then node/1 of it ---
    // Prints `OTP={NodeOfP0, NodeOfSelf}` -- both = otpref3@<host> after start.
    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "P0 = spawn(fun() -> receive _ -> ok end end), \
                 {ok,_}=net_kernel:start([otpref3,shortnames]), \
                 io:format(\"OTP=~p~n\",[{node(P0),node(self())}]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let otp = tagged_line(&otp_out, "OTP=")
        .unwrap_or_else(|| panic!("OTP reference produced no OTP= line; got {otp_out:?}"));
    assert!(
        otp.starts_with("{otpref3@") && otp.ends_with("}"),
        "OTP reference must be {{otpref3@host,otpref3@host}}; got {otp:?}"
    );
    let otp_host = otp
        .strip_prefix("{otpref3@")
        .and_then(|s| s.split(',').next())
        .expect("otp host part")
        .to_string();

    // --- DREAM under test: same pre-start-pid capture from a spawned worker ---
    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "2:2",
                "-eval",
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 spawn(fun() -> \
                   P0 = spawn(fun() -> receive _ -> ok end end), \
                   {ok,_}=net_kernel:start([n3,shortnames]), \
                   io:format(\"RESULT=~p~n\",[{node(P0),node(self())}]), \
                   halt(0) end), ok.",
            ])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "RESULT=")
        .unwrap_or_else(|| panic!("DREAM produced no RESULT= line; got {dream_out:?}"));

    // Both the captured pre-start pid and the worker's own pre-start self()
    // must report the started name n3@<same host as OTP>, matching OTP's retag.
    let expected = format!("{{n3@{otp_host},n3@{otp_host}}}");
    assert_eq!(
        dream, expected,
        "node/1 of a pre-start local pid must retag to the started \
         name after net_kernel:start.\n  expected: {expected}\n  DREAM:    {dream}"
    );
}

// ---------------------------------------------------------------------------
// Case 4: net_kernel:start called DIRECTLY in the synchronous boot-eval path
// (NOT from a spawned worker) must terminate and bring distribution up,
// matching OTP -- it must not hang.
//
// This is the regression guard for the boot-`-eval`-direct hang: pre-fix, a
// `net_kernel:start` issued inline in a `-eval` traps the boot driver, the run
// queue drains, and the synchronous boot pump wedges (no RESULT, the watchdog
// halts at its budget). Post-fix, the boot pump's on-demand-dist drain hook
// brings distribution up and resolves the trap, so the eval observes
// `{ok, Pid}` and prints RESULT before halting. The OTP reference calls it
// inline in the `init` eval (which can block on the start directly).
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_start_from_boot_eval_directly_matches_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    // --- OTP reference: net_kernel:start inline in the init eval ---
    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,P}=net_kernel:start([otpref4,shortnames]), \
                 io:format(\"OTP=~p~n\",[{is_pid(P),node(),is_alive(),nodes()}]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let otp = tagged_line(&otp_out, "OTP=")
        .unwrap_or_else(|| panic!("OTP reference produced no OTP= line; got {otp_out:?}"));
    assert!(
        otp.starts_with("{true,otpref4@") && otp.ends_with(",true,[]}"),
        "OTP reference must be {{true,otpref4@host,true,[]}}; got {otp:?}"
    );
    let otp_host = otp
        .strip_prefix("{true,otpref4@")
        .and_then(|s| s.split(',').next())
        .expect("otp host part")
        .to_string();

    // --- DREAM under test: net_kernel:start DIRECTLY in the boot-eval ---
    // A spawned watchdog guarantees the node exits within a bound even if a
    // regression makes the inline start hang, so the test fails fast on a
    // missing RESULT rather than blocking forever.
    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "2:2",
                "-eval",
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 {ok,P}=net_kernel:start([d1,shortnames]), \
                 io:format(\"RESULT=~p~n\",[{is_pid(P),node(),is_alive(),nodes()}]), \
                 halt(0).",
            ])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "RESULT=").unwrap_or_else(|| {
        panic!("DREAM produced no RESULT= line (boot-eval-direct hang?); got {dream_out:?}")
    });

    let expected = format!("{{true,d1@{otp_host},true,[]}}");
    assert_eq!(
        dream, expected,
        "a direct boot-eval net_kernel:start must bring up the listener + \
         identity matching OTP, not hang.\n  expected: {expected}\n  DREAM:    {dream}"
    );
}

// ---------------------------------------------------------------------------
// Case 5: a DIRECT boot-eval net_kernel:start, then a cross-node net_adm:ping
// to a real OTP peer over the same private epmd, must return `pong` and fold
// the peer into nodes/0 -- the full on-demand bring-up serving inbound/outbound
// dist while the boot driver is parked on the ping reply, with the configured
// `-setcookie` honoured by the on-demand bring-up. The OTP reference does the
// same ping from a real `erl`.
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_start_from_boot_eval_pings_otp_peer() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    // Resolve the local short host the same way both runtimes will, via an OTP
    // reference start (so the peer node name we register matches the host DREAM
    // qualifies its own name with).
    let host_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,_}=net_kernel:start([hostref,shortnames]), \
                 io:format(\"HOST=~s~n\",[lists:nth(2, string:split(atom_to_list(node()),\"@\"))]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let host = tagged_line(&host_out, "HOST=")
        .unwrap_or_else(|| panic!("OTP reference produced no HOST= line; got {host_out:?}"))
        .to_string();

    let cookie = "ondemandcookie";
    let peer_node = format!("ondemandpeer@{host}");

    // Start a real OTP peer that stays alive for the test, registered on the
    // private epmd with the shared cookie. Reaped on drop.
    let _peer = match PeerGuard::start(&otp_root, epmd_port, &peer_node, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start an OTP peer node ({e})");
            return;
        }
    };

    // --- OTP reference: inline net_kernel:start then ping the peer ---
    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &format!(
                    "{{ok,_}}=net_kernel:start([otpref5,shortnames]), \
                     R=net_adm:ping('{peer_node}'), \
                     io:format(\"OTP=~p~n\",[{{R,nodes()}}]), halt()."
                ),
            ])
            .stderr(Stdio::null()),
    );
    // The OTP reference IS the oracle: capture its exact `~p` rendering of
    // `{ping_result, nodes()}` and require DREAM to match it byte-for-byte.
    let otp = tagged_line(&otp_out, "OTP=")
        .unwrap_or_else(|| panic!("OTP reference produced no OTP= line; got {otp_out:?}"))
        .to_string();
    assert!(
        otp.starts_with("{pong,") && otp.contains("ondemandpeer@"),
        "OTP reference must ping the peer ({{pong, [peer]}}); got {otp:?}"
    );

    // --- DREAM under test: DIRECT boot-eval start then ping the same peer ---
    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "2:2",
                "-setcookie",
                cookie,
                "-eval",
                &format!(
                    "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                     {{ok,_}}=net_kernel:start([d2,shortnames]), \
                     R=net_adm:ping('{peer_node}'), \
                     io:format(\"RESULT=~p~n\",[{{R,nodes()}}]), halt(0)."
                ),
            ])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "RESULT=").unwrap_or_else(|| {
        panic!("DREAM produced no RESULT= line (boot-eval-direct hang?); got {dream_out:?}")
    });
    assert_eq!(
        dream, otp,
        "a direct boot-eval net_kernel:start + net_adm:ping must reach the OTP \
         peer matching OTP.\n  OTP:   {otp}\n  DREAM: {dream}"
    );
}

#[test]
fn net_kernel_stop_resets_and_restarts_the_on_demand_owner() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-stop-restart-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private epmd");

    let script = "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 {ok,P1}=net_kernel:start([restartable,shortnames]), \
                 C1=erlang:system_info(creation), \
                 Nk=whereis(net_kernel), \
                 ConnectRef=make_ref(), ProbeRef=make_ref(), \
                 Nk ! {'$gen_call',{self(),ConnectRef}, \
                       {connect,normal,'never@127.0.0.1'}}, \
                 Nk ! {'$gen_call',{self(),ProbeRef},nodename}, \
                 receive {ProbeRef,_} -> ok after 1000 -> exit(probe_timeout) end, \
                 ok=net_kernel:stop(), \
                 OldControl=receive {ConnectRef,false} -> settled \
                            after 0 -> late end, \
                 Stopped={node(),is_alive(),nodes(), \
                          erlang:system_info(creation),whereis(net_kernel)}, \
                 {ok,P2}=net_kernel:start([restartable,shortnames]), \
                 C2=erlang:system_info(creation), \
                 K2=whereis(net_kernel), \
                 Running={node(),is_alive(),nodes(), \
                          whereis(net_sup)=:=P2 andalso is_pid(K2) \
                          andalso K2=/=P2}, \
                 StaleControl=receive {ConnectRef,_} -> true \
                              after 100 -> false end, \
                 ok=net_kernel:stop(), \
                 io:format(\"RESTART=~w~n\", \
                           [{P1=/=P2,C1=/=C2,StaleControl,Stopped,Running, \
                             node(),is_alive(),whereis(net_kernel)}]), \
                 halt(0).";
    let otp_output = Command::new(otp_root.join("bin/erl"))
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("ERL_CRASH_DUMP", &crash_dump)
        .args(["-noshell", "-eval", script])
        .output()
        .expect("spawn restartable OTP node");
    let output = Command::new(support::dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("ERL_CRASH_DUMP", &crash_dump)
        .env("RUST_LOG", "off")
        .args(["erl", "-noshell", "+S", "2:2", "-eval", script])
        .output()
        .expect("spawn restartable DREAM node");
    let otp_out = String::from_utf8_lossy(&otp_output.stdout);
    let dream_out = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "restartable DREAM node failed; status={:?}, stdout={}, stderr={}",
        output.status,
        dream_out,
        String::from_utf8_lossy(&output.stderr)
    );
    let otp = tagged_line(&otp_out, "RESTART=")
        .unwrap_or_else(|| panic!("OTP produced no RESTART= line; got {otp_out:?}"));
    let dream = tagged_line(&dream_out, "RESTART=")
        .unwrap_or_else(|| panic!("DREAM produced no RESTART= line; got {dream_out:?}"));
    // net_kernel:terminate/2 never answers a connect request still in flight,
    // but whether the connect settles before stop/0 returns is a race against
    // the epmd round trip: OTP's stop takes about a millisecond, a debug DREAM
    // build ten or more. The script consumes that reply without reporting it, so
    // it can neither decide the comparison nor leak into the stale-control check.
    assert_eq!(
        dream, otp,
        "stop must reset every visible identity surface and permit a fresh \
         multi-scheduler activation exactly as OTP does"
    );
    assert!(
        dream.starts_with("{true,true,false,{nonode@nohost,false,[],0,undefined},")
            && dream.ends_with(",true,[],true},nonode@nohost,false,undefined}"),
        "restart shape lost; got {dream:?}"
    );
}

#[test]
fn net_kernel_stop_reports_otp_owner_errors() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-stop-errors-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private epmd");

    let dormant = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("ERL_CRASH_DUMP", &crash_dump)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-eval",
                "io:format(\"STOP=~p~n\",[net_kernel:stop()]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    assert_eq!(tagged_line(&dormant, "STOP="), Some("{error,not_found}"));

    let static_node = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("ERL_CRASH_DUMP", &crash_dump)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-sname",
                "staticstop",
                "-eval",
                "io:format(\"STOP=~p~n\",[net_kernel:stop()]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    assert_eq!(
        tagged_line(&static_node, "STOP="),
        Some("{error,not_allowed}")
    );
}

#[test]
fn net_kernel_start_then_halt_finishes_cleanly() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-halt-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private epmd");

    let output = Command::new(support::dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("ERL_CRASH_DUMP", &crash_dump)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "-eval",
            "{ok,_}=net_kernel:start([haltowner,shortnames]), halt().",
        ])
        .output()
        .expect("spawn DREAM");
    assert!(
        output.status.success(),
        "on-demand distribution must finish during an ordinary halt; status={:?}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn net_kernel_stop_fanouts_peer_down_before_restart() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-stop-peer-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("start private epmd");
    let host_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,_}=net_kernel:start([stoppeerhost,shortnames]), \
                 io:format(\"HOST=~s~n\",[lists:nth(2, string:split(atom_to_list(node()),\"@\"))]), \
                 halt().",
            ])
            .stderr(Stdio::null()),
    );
    let host = tagged_line(&host_out, "HOST=")
        .unwrap_or_else(|| panic!("OTP reference produced no HOST= line; got {host_out:?}"));
    let cookie = "stoppeer";
    let peer_node = format!("stoppeerremote@{host}");
    let _peer = PeerGuard::start(&otp_root, epmd_port, &peer_node, cookie).expect("start OTP peer");

    let eval = format!(
        "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                     {{ok,_}}=net_kernel:start([stoppeerlocal,shortnames]), \
                     pong=net_adm:ping('{peer_node}'), \
                     true=erlang:monitor_node('{peer_node}',true), \
                     ok=net_kernel:stop(), \
                     NodeDown=receive {{nodedown,'{peer_node}'}} -> true \
                          after 1000 -> false end, \
                     {{ok,_}}=net_kernel:start([stoppeerlocal,shortnames]), \
                     Again=net_adm:ping('{peer_node}'), \
                     Stale=receive \
                               {{nodedown,'{peer_node}'}} -> duplicate_nodedown \
                           after 100 -> none end, \
                     io:format(\"PEERSTOP=~w~n\", \
                               [{{NodeDown,nodes(),Again,Stale}}]), \
                     halt()."
    );
    let dream = Command::new(support::dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("ERL_CRASH_DUMP", &crash_dump)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "+S",
            "2:2",
            "-setcookie",
            cookie,
            "-eval",
            &eval,
        ])
        .output()
        .expect("spawn DREAM");
    let dream_out = String::from_utf8_lossy(&dream.stdout);
    let expected = format!("{{true,[{peer_node}],pong,none}}");
    assert_eq!(
        tagged_line(&dream_out, "PEERSTOP="),
        Some(expected.as_str()),
        "peer teardown must deliver nodedown and a fresh incarnation must dial again; \
         status={:?}, stdout={}, stderr={}",
        dream.status,
        dream_out,
        String::from_utf8_lossy(&dream.stderr)
    );
}

// ---------------------------------------------------------------------------
// Case 6: a direct boot start which does not halt is handed to the serving
// loop; the delayed process observes the same live node after boot returns.
// ---------------------------------------------------------------------------

#[test]
fn direct_boot_start_hands_live_distribution_to_serving_loop() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "2:2",
                "-eval",
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 {ok,_}=net_kernel:start([handoff,shortnames]), \
                 spawn(fun() -> timer:sleep(250), \
                                io:format(\"HANDOFF=~p~n\", \
                                          [{is_alive(),node(),erlang:system_info(schedulers)}]), \
                                halt(0) \
                       end), ok.",
            ])
            .stderr(Stdio::null()),
    );
    let handoff = tagged_line(&dream_out, "HANDOFF=").unwrap_or_else(|| {
        panic!("boot-to-serving distribution handoff did not complete; got {dream_out:?}")
    });
    assert!(
        handoff.starts_with("{true,handoff@") && handoff.ends_with(",2}"),
        "the serving loop must retain the boot-started +S 2:2 node; got {handoff:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 7: the bridge remains dormant when BEAM never requests distribution.
// While the two-scheduler VM is live, its configured EPMD port remains free.
// ---------------------------------------------------------------------------

#[test]
fn two_scheduler_vm_without_start_acquires_no_distribution_resource() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let child = Command::new(support::dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "+S",
            "2:2",
            "-eval",
            "io:format(\"DORMANT=~p~n\", \
                       [{is_alive(),node(),nodes(),erlang:system_info(schedulers)}]), \
             timer:sleep(1500), halt(0).",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn dormant DREAM VM");

    std::thread::sleep(Duration::from_millis(500));
    let port_probe = TcpListener::bind(("127.0.0.1", epmd_port));
    let output = child.wait_with_output().expect("wait for dormant DREAM VM");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        tagged_line(&stdout, "DORMANT="),
        Some("{false,nonode@nohost,[],2}"),
        "the dormant scheduler set must retain non-distributed BEAM state"
    );
    assert!(
        port_probe.is_ok(),
        "a VM which never calls net_kernel:start must not acquire or start EPMD"
    );
}

// ---------------------------------------------------------------------------
// The public start return is the readiness boundary. OTP gen:init_it registers
// the child before its init callback, so observers may see that name earlier.
// Node/creation publication remains one canonical identity snapshot.
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_start_completes_with_supervisor_child_and_live_identity_matching_otp() {
    let otp_root = support::otp_root().expect("pinned OTP startup oracle");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private EPMD");
    let expression = concat!(
        "Parent=self(), ",
        "spawn(fun() -> {ok,S}=net_kernel:start([readystart,shortnames]), ",
        "Parent!{started,S,whereis(net_kernel),node(),erlang:system_info(creation),is_alive()} end), ",
        "receive {started,S,K,Name,Creation,true} -> ",
        "S=whereis(net_sup),K=whereis(net_kernel),true=is_pid(K),true=(S=/=K), ",
        "Name=node(),Name=node(S),Name=node(K),Creation=erlang:system_info(creation), ",
        "ok end, ",
        "ok=net_kernel:stop(),false=is_alive(), ",
        "io:format(\"START_READY~n\"),halt()."
    );
    for (binary, prefix) in [
        (otp_root.join("bin/erl"), &[][..]),
        (support::dream_bin(), &["erl"][..]),
    ] {
        let output = Command::new("timeout")
            .args(["--signal=KILL", "20s"])
            .arg(&binary)
            .args(prefix)
            .args(["+S", "2:2", "-noshell", "-eval", expression])
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("RUST_LOG", "off")
            .env("DREAM_LOG", "off")
            .output()
            .expect("run actual start readiness");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success(),
            "{} failed: {:?}\n{text}",
            binary.display(),
            output.status
        );
        assert!(text.contains("START_READY"), "{text}");
    }
}

// ---------------------------------------------------------------------------
// Case 9: the same start, boot handoff, serving, and halt lifecycle remains
// valid at +S 1:1, where there is no worker bridge to activate or quiesce.
// ---------------------------------------------------------------------------

#[test]
fn single_scheduler_start_serves_and_shuts_down_without_worker_bridge() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "1:1",
                "-eval",
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 {ok,_}=net_kernel:start([singleowner,shortnames]), \
                 spawn(fun() -> timer:sleep(100), \
                                io:format(\"SINGLE=~p~n\", \
                                          [{is_alive(),node(), \
                                            erlang:system_info(schedulers)}]), \
                                halt(0) \
                       end), ok.",
            ])
            .stderr(Stdio::null()),
    );
    let single = tagged_line(&dream_out, "SINGLE=").unwrap_or_else(|| {
        panic!("single-scheduler dynamic lifecycle did not complete; got {dream_out:?}")
    });
    assert!(
        single.starts_with("{true,singleowner@") && single.ends_with(",1}"),
        "+S 1:1 must start, hand off, serve, and halt without a worker bridge; got {single:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 6: every invalid option is REJECTED, with OTP's exact error.
// ---------------------------------------------------------------------------

/// One program, run unchanged on both engines, that asks `net_kernel:start/2`
/// to accept a series of option maps OTP refuses.
///
/// Each line prints the outcome of one call. None of these calls may start
/// distribution on either engine, so they can share a single VM: if an option
/// is wrongly accepted, that call starts a node and every LATER line in the
/// same VM degrades to `{error,{already_started,...}}`. The batch is therefore
/// more sensitive than one-VM-per-case would be, not less -- a single silently
/// accepted option corrupts the whole tail of the output.
const INVALID_OPTION_PROGRAM: &str = concat!(
    "spawn(fun() -> timer:sleep(20000), halt(2) end), ",
    "spawn(fun() -> ",
    "  F = fun(L, N, O) -> ",
    "        R = try net_kernel:start(N, O) of V -> {value,V} ",
    "            catch C:E -> {C,E} end, ",
    "        io:format(\"~s=~p~n\", [L, R]) ",
    "      end, ",
    "  G = fun(L, A) -> ",
    "        R = try net_kernel:start(A) of V -> {value,V} ",
    "            catch C:E -> {C,E} end, ",
    "        io:format(\"~s=~p~n\", [L, R]) ",
    "      end, ",
    "  F(\"UNKNOWN_KEY\",      foo, #{bogus_key => 1}), ",
    "  F(\"BAD_NAME_DOMAIN\",  foo, #{name_domain => middlenames}), ",
    "  F(\"TICKTIME_ZERO\",    foo, #{net_ticktime => 0}), ",
    "  F(\"TICKTIME_NOTINT\",  foo, #{net_ticktime => <<\"x\">>}), ",
    "  F(\"INTENSITY_LOW\",    foo, #{net_tickintensity => 3}), ",
    "  F(\"INTENSITY_HIGH\",   foo, #{net_tickintensity => 1001}), ",
    "  F(\"DIST_LISTEN_ATOM\", foo, #{dist_listen => maybe_so}), ",
    "  F(\"HIDDEN_INT\",       foo, #{hidden => 1}), ",
    "  F(\"NONATOM_NAME\",     \"foo\", #{}), ",
    "  F(\"NONMAP_OPTS\",      foo, [longnames]), ",
    "  G(\"LIST_EMPTY\",        []), ",
    "  G(\"LIST_IMPROPER\",     [foo|bar]), ",
    "  G(\"LIST_ZERO_TICK\",    [foo,shortnames,0]), ",
    "  G(\"LIST_BAD_DOMAIN\",   [foo,middlenames]), ",
    "  halt(0) ",
    "end), ok."
);

/// The labels [`INVALID_OPTION_PROGRAM`] prints, in order.
const INVALID_OPTION_LABELS: &[&str] = &[
    "UNKNOWN_KEY",
    "BAD_NAME_DOMAIN",
    "TICKTIME_ZERO",
    "TICKTIME_NOTINT",
    "INTENSITY_LOW",
    "INTENSITY_HIGH",
    "DIST_LISTEN_ATOM",
    "HIDDEN_INT",
    "NONATOM_NAME",
    "NONMAP_OPTS",
    "LIST_EMPTY",
    "LIST_IMPROPER",
    "LIST_ZERO_TICK",
    "LIST_BAD_DOMAIN",
];

/// Collect the `LABEL=...` lines a run printed, in the order the labels expect.
fn labelled_results(out: &str, labels: &[&str]) -> Vec<String> {
    labels
        .iter()
        .map(|label| {
            tagged_line(out, &format!("{label}="))
                .unwrap_or_else(|| panic!("no {label}= line in output; got {out:?}"))
                .to_string()
        })
        .collect()
}

#[test]
fn net_kernel_start_rejects_every_invalid_option_matching_otp() {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-eval", INVALID_OPTION_PROGRAM])
            .stderr(Stdio::null()),
    );
    let otp = labelled_results(&otp_out, INVALID_OPTION_LABELS);

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "+S",
                "2:2",
                "-eval",
                INVALID_OPTION_PROGRAM,
            ])
            .stderr(Stdio::null()),
    );
    let dream = labelled_results(&dream_out, INVALID_OPTION_LABELS);

    // Pin the OTP side too. Without this the test would still pass if BOTH
    // engines started accepting `bogus_key`, which is the regression that
    // motivated the case.
    assert_eq!(
        otp[0], "{error,{invalid_option,bogus_key,1}}",
        "OTP 29 must reject an unknown net_kernel:start/2 option; got {:?}",
        otp[0]
    );
    assert_eq!(otp[10], "{error,function_clause}");
    assert_eq!(otp[11], "{error,function_clause}");
    assert_eq!(otp[12], "{error,function_clause}");
    assert_eq!(otp[13], "{error,{invalid_option,name_domain,middlenames}}");

    for ((label, otp_result), dream_result) in INVALID_OPTION_LABELS.iter().zip(&otp).zip(&dream) {
        assert_eq!(
            dream_result, otp_result,
            "net_kernel:start/2 must reject {label} exactly as OTP does.\n  \
             OTP:   {otp_result}\n  DREAM: {dream_result}"
        );
    }
}

// ---------------------------------------------------------------------------
// Case 7: net_ticktime is HONOURED, not silently dropped.
// ---------------------------------------------------------------------------

/// `net_kernel:get_net_ticktime/0` reports the tick time the start options
/// asked for, on both the map form and the deprecated list form.
///
/// This is the one option whose effect the return value carries directly, which
/// makes it the cleanest possible check that the option was applied rather than
/// accepted and dropped: DREAM used to answer 60 for every input here because
/// the bring-up passed a hardcoded default.
///
/// The list form is not a second spelling of the same number. OTP's
/// `net_kernel:start([Name, ND, TickTime])` treats `TickTime` as the interval
/// between ticks at intensity 4 and converts it upwards into whole seconds of
/// net tick time (`((TickTime*4-1) div 1000)+1`), so 3000 ms means 12 seconds,
/// not 3.
const TICKTIME_PROGRAM: &str = concat!(
    "spawn(fun() -> timer:sleep(20000), halt(2) end), ",
    "spawn(fun() -> ",
    "  {ok,_} = CALL_PLACEHOLDER, ",
    "  io:format(\"TICKTIME=~p~n\", [net_kernel:get_net_ticktime()]), ",
    "  halt(0) ",
    "end), ok."
);

/// Run one start-and-read-ticktime program on both engines and compare.
///
/// `call` is the literal `net_kernel:start(...)` expression under test, so the
/// map form and the list form differ only in that one substitution.
fn assert_ticktime_matches_otp(case: &str, call: &str, expected: &str) {
    let Some(otp_root) = support::otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let _epmd = match SpawnedEpmd::start(&otp_root, epmd_port) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start a private epmd ({e})");
            return;
        }
    };

    let program = TICKTIME_PROGRAM.replace("CALL_PLACEHOLDER", call);

    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args(["-noshell", "-eval", &program])
            .stderr(Stdio::null()),
    );
    let otp = tagged_line(&otp_out, "TICKTIME=")
        .unwrap_or_else(|| panic!("{case}: OTP produced no TICKTIME= line; got {otp_out:?}"));
    assert_eq!(
        otp, expected,
        "{case}: OTP 29 must report {expected} seconds of net tick time; got {otp:?}"
    );

    let dream_out = stdout_of(
        Command::new(support::dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args(["erl", "-noshell", "+S", "2:2", "-eval", &program])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "TICKTIME=")
        .unwrap_or_else(|| panic!("{case}: DREAM produced no TICKTIME= line; got {dream_out:?}"));

    assert_eq!(
        dream, otp,
        "{case}: net_kernel:start must APPLY the requested net tick time, \
         not accept it and keep the default.\n  OTP:   {otp}\n  DREAM: {dream}"
    );
}

#[test]
fn net_kernel_start_map_honours_net_ticktime() {
    assert_ticktime_matches_otp(
        "map form",
        "net_kernel:start(tickmap, #{name_domain => shortnames, net_ticktime => 11})",
        "11",
    );
}

#[test]
fn net_kernel_start_list_honours_tick_time() {
    // 3000 ms between ticks at intensity 4 == 12 seconds of net tick time.
    assert_ticktime_matches_otp(
        "list form",
        "net_kernel:start([ticklist, shortnames, 3000])",
        "12",
    );
}

/// Local naming participates in the same known-node directory as peers.
/// In particular, naming must not erase the bootstrap node entry.
#[test]
fn nodes_known_retains_local_lifecycle_entries_matching_otp() {
    let otp_root = support::otp_root().expect("requires pinned OTP 29.0.5");
    let epmd_port = free_port();
    let _epmd = SpawnedEpmd::start(&otp_root, epmd_port).expect("private epmd");
    let suffix = std::process::id();
    let visible = format!("known_visible_{suffix}");
    let hidden = format!("known_hidden_{suffix}");
    let local = format!("known_local_{suffix}");
    let cookie = "known_node_cookie";
    let _visible = PeerGuard::start(&otp_root, epmd_port, &visible, cookie).unwrap();
    let _hidden =
        PeerGuard::start_with_visibility(&otp_root, epmd_port, &hidden, cookie, true).unwrap();
    let expression = format!(
        r#"
        Original = self(),
        Ref = make_ref(),
        put(known_lifecycle_ref, Ref),
        Snapshot = fun(Phase) ->
            Original = self(),
            Ref = get(known_lifecycle_ref),
            true = node(Ref) =:= node(),
            Types = [visible, hidden, connected, known, this],
            Sets = [{{T, lists:sort(nodes(T))}} || T <- Types],
            Info = [{{N, maps:get(node_type, I),
                      case maps:get(connection_id, I) of
                          undefined -> undefined;
                          C when is_integer(C), C >= 0, C =< 16#ffffff -> connected
                      end}} || {{N, I}} <- nodes(known, #{{node_type => true, connection_id => true}})],
            io:format("NODES=~w~n", [{{Phase, Sets, lists:sort(Info)}}])
        end,
        Snapshot(fresh),
        {{ok, _}} = net_kernel:start([{local}, shortnames]),
        true = erlang:set_cookie({cookie}),
        Snapshot(named),
        [_Name, Host] = string:split(atom_to_list(node()), "@"),
        Visible = list_to_atom("{visible}@" ++ Host),
        Hidden = list_to_atom("{hidden}@" ++ Host),
        pong = net_adm:ping(Visible),
        pong = net_adm:ping(Hidden),
        [Visible] = nodes(visible),
        [Hidden] = nodes(hidden),
        Connected = lists:sort([Visible, Hidden]),
        Connected = lists:sort(nodes(connected)),
        Known = lists:sort(['nonode@nohost', node(), Visible, Hidden]),
        %% Print before the independent expected-set assertion so a failure
        %% still identifies the actual registry projection.
        Snapshot(connected),
        KnownBefore = lists:sort(nodes(known)),
        io:format("NODES=~w~n", [{{expected_known, Known =:= KnownBefore}}]),
        KnownBefore = lists:sort(nodes([this, known, visible, hidden, connected])),
        Badarg = fun(F) -> try F(), unexpected catch error:badarg -> badarg end end,
        badarg = Badarg(fun() -> nodes([known | invalid]) end),
        badarg = Badarg(fun() -> nodes(unknown) end),
        badarg = Badarg(fun() -> nodes(known, #{{node_type => invalid}}) end),
        badarg = Badarg(fun() -> nodes(known, []) end),
        KnownBefore = lists:sort(nodes(known)),
        ok = net_kernel:stop(),
        %% Stop may acknowledge before the old distribution incarnation has
        %% physically retired. Observe the dormant state, not a time delay.
        AwaitStopped = fun Await() ->
            case {{node(), is_alive(), nodes(connected)}} of
                {{'nonode@nohost', false, []}} -> ok;
                _ -> erlang:yield(), Await()
            end
        end,
        AwaitStopped(),
        Snapshot(stopped),
        halt().
        "#
    );
    let run = |program: PathBuf| {
        let output = assert_cmd::Command::new(program)
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("ERL_FLAGS", "+S 2:2")
            .args(["-noshell", "-eval", &expression])
            .timeout(Duration::from_secs(25))
            .output()
            .expect("bounded node lifecycle command");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "node lifecycle failed: {}\nstdout: {stdout}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
        stdout
            .lines()
            .filter(|line| line.starts_with("NODES="))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let expected = run(otp_root.join("bin/erl"));
    assert!(expected.contains("{expected_known,true}"), "{expected}");
    let actual = run(support::dream_bin());
    assert_eq!(actual, expected);
}

#[test]
fn failed_registration_rolls_back_the_original_supervisor_and_can_restart() {
    let otp = support::otp_root().expect("pinned OTP distribution oracle");
    let port = free_port();
    let _epmd = SpawnedEpmd::start(&otp, port).expect("private EPMD");
    let _peer = PeerGuard::start(&otp, port, "occupied_registrar", "rollback_cookie")
        .expect("start the original registered peer");
    let expression = concat!(
        "Me=self(),put(registration_original,Me),self()!registration_unread, ",
        "{error,{{shutdown,{failed_to_start_child,net_kernel,{'EXIT',nodistribution}}},_}}",
        "=net_kernel:start([occupied_registrar,shortnames]), ",
        "false=is_alive(),nonode@nohost=node(), ",
        "undefined=whereis(net_sup),undefined=whereis(net_kernel), ",
        "false=lists:keymember(net_sup_dynamic,1,supervisor:which_children(kernel_sup)), ",
        "Me=self(),Me=get(registration_original),receive registration_unread -> ok end, ",
        "{ok,S}=net_kernel:start([registrar_after_refusal,shortnames]), ",
        "S=whereis(net_sup),K=whereis(net_kernel),true=is_pid(K),true=(S=/=K), ",
        "ok=net_kernel:stop(),false=is_alive(), ",
        "io:format(\"REGISTRATION_ROLLBACK~n\"),halt()."
    );
    for (binary, prefix) in [
        (otp.join("bin/erl"), &[][..]),
        (support::dream_bin(), &["erl"][..]),
    ] {
        let output = Command::new("timeout")
            .args(["--signal=KILL", "20s"])
            .arg(&binary)
            .args(prefix)
            .args(["+S", "2:2", "-noshell", "-setcookie", "rollback_cookie"])
            .args(["-eval", expression])
            .env("ERL_EPMD_PORT", port.to_string())
            .env("RUST_LOG", "off")
            .env("DREAM_LOG", "off")
            .output()
            .expect("run original registration refusal");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            output.status.success(),
            "{} failed: {:?}\n{text}",
            binary.display(),
            output.status
        );
        assert!(text.contains("REGISTRATION_ROLLBACK"), "{text}");
    }
}

/// Observe actual inbound frames with a wide separation from the default
/// divisor, without requiring exact clock-phase or tick-count equality.
fn assert_tick_intensity_reaches_wire(launch_args: &[&str], program: &str) {
    use erly_erldist_tokio::{ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
    use erly_symbols::NodeName;
    use std::io::{BufRead, BufReader};
    use std::sync::mpsc;

    let Some(otp) = support::otp_root() else {
        return;
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for dream in [false, true] {
        let epmd_port = free_port();
        let _epmd = SpawnedEpmd::start(&otp, epmd_port).expect("private EPMD");
        let mut command = if dream {
            let mut command = Command::new(support::dream_bin());
            command.arg("erl");
            command
        } else {
            Command::new(otp.join("bin/erl"))
        };
        let mut child = command
            .args(launch_args)
            .args([
                "+S",
                "2:2",
                "-noshell",
                "-setcookie",
                "tick_cookie",
                "-eval",
                program,
            ])
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp)
            .env_remove("ERL_FLAGS")
            .env_remove("ERL_AFLAGS")
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("start tick subject");
        let stdout = child.stdout.take().unwrap();
        let subject = PeerGuard { peer: child };
        let (sender, lines) = mpsc::channel();
        let output = std::thread::spawn(move || {
            let mut transcript = String::new();
            for line in BufReader::new(stdout).lines() {
                let line = line.expect("read tick subject output");
                transcript.push_str(&line);
                transcript.push('\n');
                let _ = sender.send(line);
            }
            transcript
        });
        let ready_by = Instant::now() + Duration::from_secs(20);
        let ready = loop {
            let line = lines
                .recv_timeout(ready_by.saturating_duration_since(Instant::now()))
                .expect("tick subject must finish original startup");
            if line.starts_with("TICK_READY=") {
                break line;
            }
        };
        assert_eq!(ready, "TICK_READY={'tick_subject@127.0.0.1',1}");
        let count = runtime.block_on(async {
            let local = HandshakeIdentity::new(
                NodeName::parse("tick_observer@127.0.0.1").unwrap(),
                1,
                HandshakeRole::Initiator,
                DFlags::default(),
            );
            let options = ConnectOptions {
                epmd_address: ([127, 0, 0, 1], epmd_port).into(),
                connect_timeout: Duration::from_secs(5),
                handshake_timeout: Duration::from_secs(5),
                ..ConnectOptions::default()
            };
            let mut connection = erly_erldist_tokio::connect(
                &local,
                &NodeName::parse("tick_subject@127.0.0.1").unwrap(),
                "tick_cookie",
                &options,
            )
            .await
            .expect("connect actual quiet wire observer");
            let until = Instant::now() + Duration::from_secs(2);
            let initial = connection.stats().ticks_received;
            let mut observed = initial;
            while Instant::now() < until {
                let window = until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(20));
                connection.poll_with_timeout(window).await.unwrap();
                let current = connection.stats().ticks_received;
                if current != observed {
                    // Echo actual inbound ticks so the subject's original
                    // silence deadline cannot terminate this quiet observer.
                    connection.enqueue_aux_tick().unwrap();
                    connection.try_flush().unwrap();
                    observed = current;
                }
            }
            connection.close().await.unwrap();
            observed - initial
        });
        drop(subject);
        let transcript = output.join().expect("tick output reader");
        let engine = if dream { "DREAM" } else { "OTP" };
        eprintln!("{engine}: ticks_received={count}, readback={ready}\n{transcript}");
        assert!(
            count >= 32,
            "{engine} must use the requested intensity on its actual wire; \
             ticks_received={count} in the two-second window\n{transcript}"
        );
    }
}

#[test]
fn net_kernel_start_intensity_reaches_inbound_wire_ticks() {
    assert_tick_intensity_reaches_wire(
        &[],
        "{ok,_}=net_kernel:start('tick_subject@127.0.0.1', \
         #{name_domain=>longnames,net_ticktime=>1,net_tickintensity=>100}), \
         io:format(\"TICK_READY=~w~n\",[{node(),net_kernel:get_net_ticktime()}]), \
         timer:sleep(20000),halt().",
    );
}

#[test]
fn configured_kernel_intensity_reaches_inbound_wire_ticks() {
    assert_tick_intensity_reaches_wire(
        &[
            "-name",
            "tick_subject@127.0.0.1",
            "-kernel",
            "net_ticktime",
            "1",
            "net_tickintensity",
            "100",
        ],
        "io:format(\"TICK_READY=~w~n\",[{node(),net_kernel:get_net_ticktime()}]), \
         timer:sleep(20000),halt().",
    );
}
