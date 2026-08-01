//! Two-node differential: the reverse link-death exit carries the dying
//! process's seq_trace token, with the serial bump, byte-for-byte vs OTP-29.
//!
//! # What it proves
//!
//! Link-death is the one exit family OTP threads a sequential-trace token
//! through. `erts_proc_exit_handle_link` (`erl_process.c:14068`) reaches
//! `erts_dsig_send_exit_tt` (`dist.c:1715`) with the dying process's live
//! `SEQ_TRACE_TOKEN(c_p)` (`erl_process.c:14030` and `erl_process.c:14131`);
//! under `have_seqtrace(token)` that emitter calls `seq_trace_update_serial(c_p)`
//! and `seq_trace_output_exit(...)`, then emits `DOP_EXIT_TT` (13) rather than
//! `DOP_EXIT` (3). A remote linker that traps exits therefore ends up holding
//! the dying process's token, with the serial one higher than the dying process
//! carried.
//!
//! DREAM's `PeerConnection::notify_local_exit` had no token anywhere in its
//! path, so the reverse exit always went out as the plain op and the remote
//! linker observed no token at all.
//!
//! The unit tests in `dreamvm-distribution` pin the opcode and the field; only
//! a live tracer can pin the *serial*, because the bump happens on the DREAM
//! side and is observable only on the peer. That is what this test is for.
//!
//! # Topology
//!
//! A single OTP peer node `P` (`erl -sname`, private epmd) is the constant
//! OBSERVER in both runs. It runs a `relay` loop that, on `{link_to, Target,
//! Reporter}`, spawns a trap-exit linker `L`, links it to `Target`, and reports
//! back what `L` sees. The node UNDER TEST -- OTP `erl` for the reference,
//! `dreamvm erl` for DREAM -- brings up distribution, connects to `P`, spawns a
//! process `R`, has `P` link to it, then gives `R` a token and kills it. The
//! reverse link-death exit crosses the wire into `P`; `L` reports its own
//! seq_trace token afterwards. Keeping the observer on a constant OTP node
//! makes both runs measure the EMITTER under test.
//!
//! The probe is derived rather than absolute: it reports the label `L` ended up
//! with and whether the serial `L` received is strictly higher than the one `R`
//! was still holding an instant before it died. Absolute serials are
//! deliberately not asserted -- the observer's own scheduling moves them, and
//! this test is about the emitter. Without the token the label reads `none`;
//! without the bump the comparison reads `false`.
//!
//! One thing this test does NOT compare is the token's `LastCnt` field, and
//! that omission is deliberate rather than convenient. OTP's
//! `seq_trace_update_serial` (`erl_trace.c:920`) takes both the new serial and
//! the lastcnt from PROCESS counters -- `++p->seq_trace_clock` and
//! `p->seq_trace_lastcnt` -- so a send leaves lastcnt where the last *receive*
//! put it, whereas DREAM's `SeqTraceToken::update_serial_for_send` moves it to
//! the pre-bump serial. The two agree whenever a send follows a receive and
//! diverge on consecutive sends. That is a send-side model difference on every
//! send path, not something this item introduced or could fix here; it is
//! recorded in `docs/process/backlog.md`.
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
/// remote OBSERVER of the reverse link-death exit. Kept alive past the test,
/// reaped on drop.
struct PeerGuard {
    peer: Child,
}

impl PeerGuard {
    fn start(otp_root: &Path, epmd_port: u16, node: &str, cookie: &str) -> std::io::Result<Self> {
        // `relay` loop: on `{link_to, Target, Reporter}` spawn a trap-exit
        // linker, link it to the remote `Target`, acknowledge, and on the
        // resulting `{'EXIT', Target, Why}` report the linker's own seq_trace
        // token. The token is whatever the reverse link-death exit installed --
        // `[]` if the wire frame carried none.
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
                 F = fun F() -> receive {link_to, T, Rep} -> \
                     spawn(fun() -> \
                         process_flag(trap_exit, true), \
                         link(T), \
                         Rep ! linked, \
                         receive {'EXIT', _, Why} -> \
                             Rep ! {tok, seq_trace:get_token(label), \
                                    seq_trace:get_token(serial), Why} \
                         after 8000 -> Rep ! {tok, timeout, timeout, timeout} end \
                     end), F() end end, \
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

/// The under-test-node eval, parameterised by this node's short name and the
/// peer's full node name.
///
/// `R` is spawned parked on `receive go`, the peer links to it, and only THEN
/// does `R` take its token -- so the link handshake cannot perturb the token,
/// and `seq_trace:reset_trace/0` (which is node-global, not per-process) has
/// already run before any token exists on this node.
///
/// The probe line is derived, not absolute: `{Label, Bumped, Why}` where
/// `Bumped` compares the serial the observer received against the serial `R`
/// was still holding an instant before it died (read non-invasively through
/// `process_info/2`, so the read itself cannot advance anything). The absolute
/// serials are NOT asserted on -- the observer's own scheduling can move them,
/// and this test is about the emitter, not about the arithmetic baseline. The
/// raw pair is printed on a separate `RAW=` line for failure diagnosis only.
fn eval_src(uname: &str, peer_node: &str) -> String {
    // A single `-eval` expression sequence (no top-level function forms --
    // `-eval` does not accept them, so the classifiers are inline funs).
    //
    // `Lab` / `Cur` normalise the two shapes `seq_trace:get_token/1` can
    // return: `{label,N}` / `{serial,{LastCnt,Serial}}` when the observer holds
    // a token, and `[]` when it holds none -- which is precisely what a
    // tokenless reverse exit leaves behind.
    format!(
        "Lab=fun({{label,N}})->N;([])->none;(X)->X end, \
         Cur=fun({{serial,{{_,C}}}})->C;([])->none;(X)->X end, \
         Bump=fun(C,Was) when is_integer(C), is_integer(Was) -> C > Was; \
                 (C,_) -> C end, \
         {{ok,_}}=net_kernel:start([{uname},shortnames]), \
         pong=net_adm:ping('{peer_node}'), \
         Self=self(), \
         seq_trace:reset_trace(), \
         R=spawn(fun() -> \
             receive go -> ok end, \
             seq_trace:set_token(label,55), \
             receive never -> ok end \
         end), \
         {{relay, '{peer_node}'}} ! {{link_to, R, Self}}, \
         receive linked -> ok after 5000 -> io:format(\"LINKEXIT=nolink~n\",[]) end, \
         R ! go, \
         timer:sleep(300), \
         Was=case erlang:process_info(R, sequential_trace_token) of \
                 {{_, {{_,_,RS,_,_}}}} -> RS; \
                 Other -> Other end, \
         exit(R, boom), \
         receive {{tok,L,S,W}} -> \
             io:format(\"RAW=~p~n\",[{{Was,S}}]), \
             io:format(\"LINKEXIT=~p~n\",[{{Lab(L),Bump(Cur(S),Was),W}}]) \
         after 8000 -> io:format(\"LINKEXIT=timeout~n\",[]) end, \
         halt(0)."
    )
}

#[test]
fn reverse_link_exit_carries_the_dying_token_matching_otp() {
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

    let cookie = "linkexit_tt_cookie";
    let peer_short = "dlepeer";
    let _peer = match PeerGuard::start(&otp_root, epmd_port, peer_short, cookie) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("skip: could not start the OTP peer node ({e})");
            return;
        }
    };

    // Resolve the peer's full node name from an OTP probe, so both runs dial
    // the identical peer sysname.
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

    // --- OTP reference: the dying process lives on an OTP node. ---
    let otp_out = stdout_of(
        Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-noshell",
                "-setcookie",
                cookie,
                "-eval",
                &eval_src("dleotp", &peer_node),
            ])
            .stderr(Stdio::null()),
    );
    let otp = tagged_line(&otp_out, "LINKEXIT=")
        .unwrap_or_else(|| panic!("OTP reference produced no LINKEXIT= line; got {otp_out:?}"));
    assert_eq!(
        otp, "{55,true,boom}",
        "OTP sanity: the remote linker must observe the dying process's label, \
         a serial strictly higher than the one the dying process still held \
         (`seq_trace_update_serial` inside `erts_dsig_send_exit_tt`), and the \
         exit reason; got {otp:?}\n(full: {otp_out:?})"
    );

    // --- DREAM under test: the dying process lives on the DREAM node. ---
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
                &eval_src("dledrm", &peer_node),
            ])
            .stderr(Stdio::null()),
    );
    let dream = tagged_line(&dream_out, "LINKEXIT=").unwrap_or_else(|| {
        panic!(
            "DREAM produced no LINKEXIT= line (reverse link-exit regressed or \
             dist bring-up failed); got {dream_out:?}"
        )
    });

    assert_eq!(
        dream, otp,
        "DREAM's reverse link-death exit must carry the dying process's \
         seq_trace token, with the serial bump OTP applies. A `none` label \
         means the frame went out as the tokenless DOP_EXIT instead of \
         DOP_EXIT_TT; `false` in the middle slot means the token rode but the \
         serial did not advance.\n  DREAM: {dream:?}\n  OTP:   {otp:?}\n  \
         (DREAM full: {dream_out:?})"
    );
}
