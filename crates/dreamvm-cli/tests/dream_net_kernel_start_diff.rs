//! Differential tests for on-demand `net_kernel:start/1,2`.
//!
//! A non-distributed node (started with NO `-sname`/`-name`) that calls
//! `net_kernel:start([Name, shortnames])` must bring DREAM's own distribution
//! listener up on-demand and return `{ok, Pid}`, with `node()` becoming
//! `Name@<host>`, `is_alive()` becoming `true`, and `nodes()` staying `[]`
//! (no second node), matching OTP 29. The interpreter traps the caller while
//! the scheduler's drive loop brings up and serves distribution.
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

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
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

/// A real OTP peer node (`erl -sname <node>`) on the private epmd, kept alive
/// for the test and reaped on drop. Used to exercise the on-demand bring-up's
/// cross-node serving (connect + handshake + registered echo).
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        let peer = Command::new(otp_root.join("bin/erl"))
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
                "+S",
                "2:2",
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
        Command::new(dream_bin())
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
        Command::new(dream_bin())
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
        Command::new(dream_bin())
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-stop-restart-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = EpmdGuard::start(&otp_root, epmd_port).expect("start private epmd");

    let output = Command::new(dream_bin())
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("DREAM_OTP_ROOT", &otp_root)
        .env("ERL_CRASH_DUMP", &crash_dump)
        .env("RUST_LOG", "off")
        .args([
            "erl",
            "-noshell",
            "+S",
            "2:2",
            "-eval",
            "spawn(fun() -> timer:sleep(20000), halt(2) end), \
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
                 Running={node(),is_alive(),nodes(),whereis(net_kernel)=:=P2}, \
                 StaleControl=receive {ConnectRef,_} -> true \
                              after 100 -> false end, \
                 ok=net_kernel:stop(), \
                 io:format(\"RESTART=~w~n\", \
                           [{P1=/=P2,C1=/=C2,OldControl,StaleControl,Stopped,Running, \
                             node(),is_alive(),whereis(net_kernel)}]), \
                 halt(0).",
        ])
        .output()
        .expect("spawn restartable DREAM node");
    let dream_out = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "restartable DREAM node failed; status={:?}, stdout={}, stderr={}",
        output.status,
        dream_out,
        String::from_utf8_lossy(&output.stderr)
    );
    let result = tagged_line(&dream_out, "RESTART=")
        .unwrap_or_else(|| panic!("DREAM produced no RESTART= line; got {dream_out:?}"));
    assert!(
        result.starts_with(
            "{true,true,settled,false,{nonode@nohost,false,[],0,undefined},\
             {restartable@"
        ) && result.ends_with(",true,[],true},nonode@nohost,false,undefined}"),
        "stop must reset every visible identity surface and permit a fresh \
         multi-scheduler activation; got {result:?}; stdout={dream_out}"
    );
}

#[test]
fn net_kernel_stop_reports_otp_owner_errors() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-stop-errors-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = EpmdGuard::start(&otp_root, epmd_port).expect("start private epmd");

    let dormant = stdout_of(
        Command::new(dream_bin())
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
        Command::new(dream_bin())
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-halt-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = EpmdGuard::start(&otp_root, epmd_port).expect("start private epmd");

    let output = Command::new(dream_bin())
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
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };
    let epmd_port = free_port();
    let crash_dump = std::env::temp_dir().join(format!(
        "dreamvm-net-kernel-stop-peer-{}-{epmd_port}.dump",
        std::process::id()
    ));
    let _epmd = EpmdGuard::start(&otp_root, epmd_port).expect("start private epmd");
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
    let dream = Command::new(dream_bin())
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
// Case 6: a scheduler-2 caller fills and crosses the bounded worker FIFO while
// preserving exact peer-reply order.
// ---------------------------------------------------------------------------

#[test]
fn scheduler_two_caller_starts_and_uses_distribution() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
    let host_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,_}=net_kernel:start([workerhostref,shortnames]), \
                 io:format(\"HOST=~s~n\",[lists:nth(2, string:split(atom_to_list(node()),\"@\"))]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let host = tagged_line(&host_out, "HOST=")
        .unwrap_or_else(|| panic!("OTP reference produced no HOST= line; got {host_out:?}"))
        .to_string();

    let cookie = "workerondemandcookie";
    let peer_node = format!("workerondemandpeer@{host}");
    let _peer = match PeerGuard::start(&otp_root, epmd_port, &peer_node, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start an OTP peer node ({e})");
            return;
        }
    };

    let dream_output = Command::new(dream_bin())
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
                 Worker = fun W(0) -> receive after 60000 -> ok end; \
                              W(N) -> \
                                case erlang:system_info(scheduler_id) of \
                                  2 -> \
                                    case catch register(dynamic_dist_starter,self()) of \
                                      true -> \
                                        io:format(\"ON2=true~n\",[]), \
                                        {{ok,_}}=net_kernel:start([workerstart,shortnames]), \
                                        true=net_kernel:connect_node('{peer_node}'), \
                                        Send = fun S(129) -> ok; \
                                                   S(I) -> \
                                                     case erlang:system_info(scheduler_id) of \
                                                       2 -> \
                                                         {{dream_dynamic_echo,'{peer_node}'}} ! \
                                                           {{self(),{{seq,I}}}}, \
                                                         erlang:yield(), S(I+1); \
                                                       _ -> erlang:yield(), S(I) \
                                                     end \
                                               end, \
                                        ok=Send(0), \
                                        Collect = fun C(129) -> fifo_ok; \
                                                      C(I) -> \
                                                        receive \
                                                          {{dream_dynamic_echo,{{seq,I}}}} -> C(I+1); \
                                                          Other -> {{bad,I,Other}} \
                                                        after 10000 -> {{timeout,I}} \
                                                        end \
                                                  end, \
                                        R=Collect(0), \
                                        io:format(\"WORKER=~p~n\", \
                                                  [{{R,nodes()}}]), \
                                        halt(0); \
                                      _ -> receive after 60000 -> ok end \
                                    end; \
                                  _ -> receive after 1 -> W(N-1) end \
                                end \
                          end, \
                 lists:foreach(fun(_) -> spawn(fun() -> Worker(1000000) end) end, \
                               lists:seq(1,8)), ok."
            ),
        ])
        .output()
        .expect("spawn scheduler-2 DREAM node");
    let dream_out = String::from_utf8_lossy(&dream_output.stdout);
    let dream_err = String::from_utf8_lossy(&dream_output.stderr);
    assert_eq!(
        tagged_line(&dream_out, "ON2="),
        Some("true"),
        "the chosen caller must reach scheduler 2 before net_kernel:start"
    );
    let worker = tagged_line(&dream_out, "WORKER=").unwrap_or_else(|| {
        panic!(
            "scheduler-2 caller did not complete dynamic distribution; \
             status={:?}, stdout={dream_out:?}, stderr={dream_err:?}",
            dream_output.status.code()
        )
    });
    assert!(
        worker.starts_with("{fifo_ok,[") && worker.contains(&peer_node) && worker.ends_with("]}"),
        "the worker FIFO must preserve 129 ordered replies without loss or duplication; \
         got {worker:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 7: net_adm's process-alias reply routes back to a scheduler-2 caller.
// ---------------------------------------------------------------------------

#[test]
fn scheduler_two_net_adm_ping_routes_alias_reply() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
    let host_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "{ok,_}=net_kernel:start([workerpinghostref,shortnames]), \
                 io:format(\"HOST=~s~n\",[lists:nth(2, string:split(atom_to_list(node()),\"@\"))]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let host = tagged_line(&host_out, "HOST=")
        .unwrap_or_else(|| panic!("OTP reference produced no HOST= line; got {host_out:?}"))
        .to_string();

    let cookie = "workerondemandpingcookie";
    let peer_node = format!("workerondemandpingpeer@{host}");
    let _peer = match PeerGuard::start(&otp_root, epmd_port, &peer_node, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start an OTP peer node ({e})");
            return;
        }
    };

    let ping_output = Command::new(dream_bin())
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
                 Worker = fun W(0) -> receive after 60000 -> ok end; \
                              W(N) -> \
                                case erlang:system_info(scheduler_id) of \
                                  2 -> \
                                    case catch register(dynamic_dist_starter,self()) of \
                                      true -> \
                                        io:format(\"ON2PING=true~n\",[]), \
                                        {{ok,_}}=net_kernel:start([workerping,shortnames]), \
                                        R=net_adm:ping('{peer_node}'), \
                                        io:format(\"PINGWORKER=~p~n\", \
                                                  [{{erlang:system_info(scheduler_id),R,nodes()}}]), \
                                        halt(0); \
                                      _ -> receive after 60000 -> ok end \
                                    end; \
                                  _ -> receive after 1 -> W(N-1) end \
                                end \
                          end, \
                 lists:foreach(fun(_) -> spawn(fun() -> Worker(1000000) end) end, \
                               lists:seq(1,8)), ok."
            ),
        ])
        .output()
        .expect("spawn scheduler-2 net_adm DREAM node");
    let ping_out = String::from_utf8_lossy(&ping_output.stdout);
    let ping_err = String::from_utf8_lossy(&ping_output.stderr);
    assert_eq!(
        tagged_line(&ping_out, "ON2PING="),
        Some("true"),
        "the net_adm caller must reach scheduler 2 before net_kernel:start"
    );
    let ping = tagged_line(&ping_out, "PINGWORKER=").unwrap_or_else(|| {
        panic!(
            "scheduler-2 net_adm caller did not complete; status={:?}, \
             stdout={ping_out:?}, stderr={ping_err:?}",
            ping_output.status.code()
        )
    });
    assert!(
        ping.starts_with("{2,pong,[") && ping.contains(&peer_node) && ping.ends_with("]}"),
        "the scheduler-2 net_adm caller must receive its remote process-alias reply; got {ping:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 8: a direct boot start which does not halt is handed to the serving
// loop; the delayed process observes the same live node after boot returns.
// ---------------------------------------------------------------------------

#[test]
fn direct_boot_start_hands_live_distribution_to_serving_loop() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
// Case 9: the bridge remains dormant when BEAM never requests distribution.
// While the two-scheduler VM is live, its configured EPMD port remains free.
// ---------------------------------------------------------------------------

#[test]
fn two_scheduler_vm_without_start_acquires_no_distribution_resource() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
        return;
    };

    let epmd_port = free_port();
    let child = Command::new(dream_bin())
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
// Case 10: net_kernel registration and the distributed identity become
// observable together. Runnable observers must never see a registered host
// while is_alive() still reports the dormant incarnation.
// ---------------------------------------------------------------------------

#[test]
fn net_kernel_registration_never_precedes_identity_publication() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
                "+S",
                "2:2",
                "-eval",
                "spawn(fun() -> timer:sleep(20000), halt(2) end), \
                 Parent=self(), \
                 Observer=fun O() -> \
                   case {whereis(net_kernel),is_alive()} of \
                     {Pid,false} when is_pid(Pid) -> Parent ! registration_before_identity; \
                     _ -> erlang:yield(), O() \
                   end \
                 end, \
                 lists:foreach(fun(_) -> spawn(Observer) end, lists:seq(1,8)), \
                 {ok,_}=net_kernel:start([atomicstart,shortnames]), \
                 Result=receive registration_before_identity -> bad after 100 -> ok end, \
                 io:format(\"ATOMIC=~p~n\",[{Result,is_alive(),node(),is_pid(whereis(net_kernel))}]), \
                 halt(0).",
            ])
            .stderr(Stdio::null()),
    );
    let atomic = tagged_line(&dream_out, "ATOMIC=").unwrap_or_else(|| {
        panic!("dynamic-start atomic-publication probe did not complete; got {dream_out:?}")
    });
    assert!(
        atomic.starts_with("{ok,true,atomicstart@") && atomic.ends_with(",true}"),
        "net_kernel registration must never be observable with the dormant identity; got {atomic:?}"
    );
}

// ---------------------------------------------------------------------------
// Case 11: the same start, boot handoff, serving, and halt lifecycle remains
// valid at +S 1:1, where there is no worker bridge to activate or quiesce.
// ---------------------------------------------------------------------------

#[test]
fn single_scheduler_start_serves_and_shuts_down_without_worker_bridge() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("skip: requires mise-pinned OTP 29.0.5 (run `mise install`)");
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
