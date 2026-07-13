//! Two-node differential: a TOKENLESS inbound distribution send RESETS the
//! receiver's seq_trace token, byte-for-byte vs OTP-29 (#96a).
//!
//! # What it proves
//!
//! OTP queues a plain inbound `DOP_SEND` / `DOP_REG_SEND` (no `_TT`) with a `NIL`
//! message token (`dist.c:2493`), so a token-holding receiver RESETS its active
//! token to `[]` on receive. DREAM previously delivered such an inbound user
//! message through the PRESERVE door, keeping the stale token -- the inbound-dist
//! half of the send-reset residual.
//!
//! # Topology
//!
//! A single OTP peer node `P` (a plain `erl` sleeper on a private epmd) is the
//! constant SENDER in both runs. The node UNDER TEST -- OTP `erl` for the
//! reference, `dreamvm erl` for DREAM -- brings up distribution, connects to `P`,
//! spawns a receiver `R` that holds `label=55`, then asks `P` (via `erpc`) to send
//! `R` a TOKENLESS message. That send crosses the wire into the node under test as
//! a genuine inbound `DOP_REG_SEND`; `R` reports its token afterwards. OTP resets
//! to `none`; DREAM must match. The receiver-side reset is scheduler- and
//! sender-implementation-independent, so a constant OTP sender keeps the two runs
//! apples-to-apples on the RECEIVER under test.
//!
//! Skips (never fails the gate) when the pinned OTP is absent or the private
//! epmd / peer cannot start.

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

/// A likely-free TCP port for the private epmd (bind-and-drop probe).
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral")
        .local_addr()
        .expect("local_addr")
        .port()
}

struct EpmdGuard {
    epmd: Child,
}

impl EpmdGuard {
    fn start(otp_root: &Path, port: u16) -> std::io::Result<Self> {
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

/// A plain OTP peer node (`erl -sname <node>`) on the private epmd: the constant
/// remote SENDER. Kept alive past the test, reaped on drop.
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        // A `relay` loop: on `{send_to, Target}` it resets its own seq_trace token
        // (so the outbound send is genuinely TOKENLESS) and does a raw
        // `erlang:send(Target, ping)` -- a clean inbound `DOP_REG_SEND` to the node
        // under test. `rpc`/`erpc` were unusable here: they propagate a seq_trace
        // token, so the "send" was not tokenless.
        let peer = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-sname",
                node,
                "-setcookie",
                cookie,
                "-eval",
                "register(relay, self()), \
                 F = fun F() -> receive {send_to, T} -> \
                     seq_trace:reset_trace(), erlang:send(T, ping), F() end end, \
                 F().",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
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

fn stdout_of(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn tagged_line<'a>(out: &'a str, tag: &str) -> Option<&'a str> {
    out.lines().find_map(|l| l.trim().strip_prefix(tag))
}

/// The receiver-node eval, parameterised by this node's short name and the
/// peer's full node name. `R` holds `label=55`; the peer is asked (via `erpc`) to
/// send `R` a tokenless registered-name message; `R` prints its token afterwards.
fn eval_src(uname: &str, peer_node: &str) -> String {
    // A single `-eval` expression sequence (no top-level function forms -- `-eval`
    // does not accept them, so the label classifier is an inline fun).
    //
    // `R` sends `r_ready` BEFORE setting its token (so the handshake does not
    // propagate a token back to this main process), and this main process
    // `reset_trace`s before instructing the relay -- both guarantee the relay's
    // inbound send is genuinely TOKENLESS, isolating the receiver-reset behaviour.
    format!(
        "Lab=fun({{label,N}})->N;([])->none;(_)->other end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         pong=net_adm:ping('{peer_node}'), \
         Self=self(), \
         R=spawn(fun() -> \
             Self ! r_ready, \
             seq_trace:set_token(label,55), \
             receive ping -> ok end, \
             Self ! {{r_after, seq_trace:get_token(label)}} \
         end), \
         register(dist_reset_rcv, R), \
         receive r_ready -> ok end, \
         seq_trace:reset_trace(), \
         {{relay, '{peer_node}'}} ! {{send_to, {{dist_reset_rcv, node()}}}}, \
         receive {{r_after, T}} -> io:format(\"RESET=~p~n\",[Lab(T)]) \
         after 5000 -> io:format(\"RESET=timeout~n\",[]) end, \
         halt(0)."
    )
}

#[test]
fn tokenless_inbound_dist_send_resets_receiver_matching_otp() {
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

    let cookie = "seqtrace_dist_cookie";
    // Slot-distinct-ish names (private epmd already isolates by port); keep short.
    let peer_short = "dsrpeer";
    let _peer = match PeerGuard::start(&otp_root, epmd_port, peer_short, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start the OTP peer node ({e})");
            return;
        }
    };

    // Resolve the peer's full node name (`dsrpeer@<host>`) from an OTP probe, so
    // both runs dial the identical peer sysname.
    let host_probe = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-eval",
                "io:format(\"HOST=~s~n\",[element(2,inet:gethostname())]), halt().",
            ])
            .stderr(Stdio::null()),
    );
    let Some(host) = tagged_line(&host_probe, "HOST=").map(|s| s.trim().to_string()) else {
        eprintln!("skip: could not resolve the short hostname; got {host_probe:?}");
        return;
    };
    let peer_node = format!("{peer_short}@{host}");

    // --- OTP reference: receiver = OTP node, sender = the OTP peer. ---
    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &eval_src("dsrotp", &peer_node),
            ])
            .stderr(Stdio::null()),
    );
    let otp = tagged_line(&otp_out, "RESET=")
        .unwrap_or_else(|| panic!("OTP reference produced no RESET= line; got {otp_out:?}"));
    assert_eq!(
        otp, "none",
        "OTP sanity: a tokenless inbound dist send must RESET the receiver's token \
         to []; got {otp:?}\n(full: {otp_out:?})"
    );

    // --- DREAM under test: receiver = DREAM node, sender = the same OTP peer. ---
    let dream_out = stdout_of(
        Command::new(dream_bin())
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .env("DREAM_OTP_ROOT", &otp_root)
            .env("RUST_LOG", "off")
            .args([
                "erl",
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &eval_src("dsrdrm", &peer_node),
            ])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "RESET=").unwrap_or_else(|| {
        panic!("DREAM produced no RESET= line (inbound-dist reset regressed or dist bring-up failed); got {dream_out:?}")
    });

    assert_eq!(
        dream, otp,
        "DREAM's inbound tokenless dist send must RESET the receiver's token like \
         OTP.\n  DREAM: {dream:?}\n  OTP:   {otp:?}\n  (DREAM full: {dream_out:?})"
    );
}
