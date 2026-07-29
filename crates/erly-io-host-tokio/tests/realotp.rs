//! Real-OTP integration tests for `erly-io-host-tokio`.
//!
//! These tests exercise the `{io_request, From, MRef, Request}` wire surface
//! against a real OTP node. The approach mirrors the blocking sibling
//! (`erly-io-host-blocking/tests/realotp.rs`): an `rpc:call` with the
//! io host pid as the group-leader is issued to OTP's `rex`, which routes
//! `{io_request, ...}` messages to the Rust-side host as IO is produced.
//!
//! ## How the gleader-RPC pattern works
//!
//! OTP's rex worker sets its group leader to the `Gleader` field in the
//! `{call, M, F, A, Gleader}` request (rpc.erl:173). Any `io:format` the
//! worker calls sends `{io_request, ...}` to that pid -- which here is on the
//! Rust tokio node. The io host receives those messages, handles them, replies
//! `{io_reply, ...}`, and the worker continues. When the MFA returns, rex
//! sends the RPC reply to the blocking caller.
//!
//! A blocking `DistConnection` / `Rpc` pair handles the RPC send and receives
//! the final reply; the tokio node receives the side-channel `{io_request, ...}`
//! messages in its io host mailbox.
//!
//! The two drives interleave: non-blocking `conn.poll(0)` flushes buffered
//! events; `io.mailbox().try_recv()` drains io_request messages; async
//! `handle_mailbox_event` sends the io_reply via the tokio node's dist
//! connection; `yield_now()` lets the tokio peer task flush the reply on the
//! wire; a short `conn.poll(20ms)` waits for OTP to send back the RPC
//! acknowledgement.
//!
//! The `conn.poll(20ms)` call blocks a tokio worker thread briefly; with two
//! worker threads the other thread continues running the io_reply flush. This
//! is safe with a multi-thread runtime (`flavor = "multi_thread"`).
//!
//! ## Asymmetry vs the blocking sibling
//!
//! The blocking test gates on OTP release 29 to exercise `io_ansi:fwrite`
//! specifically. This test uses `io:format/2` (the
//! `{put_chars, unicode, io_lib, format, [Fmt, Args]}` shape) -- stable across
//! the full supported OTP range -- and covers the same bridge-tier differential
//! gap: real OTP rex routing `{io_request, ...}` to the Rust host.
//!
//! ## Oracle posture (ADR 0036)
//!
//! `erly-io-host-tokio` owns its differential coverage. There is no `erly-io`
//! sans-io codec crate whose round-trip tests could pin the wire shape; the
//! oracle ships here in the real-OTP bridge integration tests. This is the
//! ADR-0036 "owns" posture (see `erly-pg-host-core` for the canonical example).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_io_host_tokio::{IoHost, IoRequest, IoSink, handle_mailbox_event};
use erly_node_tokio::{MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_otp_harness::{OtpFixture, OtpNodeSpec, SentinelStep, epmd_available, erl_available};
use erly_rpc::{GleaderSlot, LocalCaller, Rpc, Status};
use erly_symbols::{Atom, NodeName};

static TEST_SERIAL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const TIMEOUT: Duration = Duration::from_secs(30);

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

fn node_config_for_fixture(short_name: &str, fixture: &OtpFixture) -> NodeConfig {
    NodeConfig {
        name: node_name(&format!("{short_name}@127.0.0.1")),
        cookie: fixture.cookie().to_string(),
        mode: NodeMode::Visible,
        bind: "127.0.0.1:0".parse().expect("valid bind"),
        creation: 4,
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port())),
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        outbound_queue_capacity: 64,
        spawn_defer_timeout: None,
    }
}

fn connect_to_fixture(
    fixture: &OtpFixture,
    local_short: &str,
) -> (erly_erldist_blocking::DistConnection, Rpc) {
    fixture
        .connect_live_with_retry(
            local_short,
            Duration::from_secs(15),
            |local, peer, cookie, opts| {
                let conn = erly_erldist_blocking::connect(local, peer, cookie, opts).ok()?;
                let caller =
                    LocalCaller::try_from_raw(local.node_name.clone(), 1).expect("nonzero literal");
                Some((conn, Rpc::new(caller, false)))
            },
            |(conn, rpc)| {
                let (id, msg) = rpc.call(Atom::known("erlang"), Atom::known("node"), Term::Nil);
                if conn.send(msg).is_err() {
                    return SentinelStep::Transient;
                }
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return SentinelStep::Transient;
                    }
                    let events = match conn.poll(remaining.min(Duration::from_millis(100))) {
                        Ok(events) => events,
                        Err(_) => return SentinelStep::Transient,
                    };
                    for event in &events {
                        rpc.on_event(event);
                    }
                    match rpc.poll(id) {
                        Status::Ready(_) => return SentinelStep::Ready,
                        Status::Pending => continue,
                        Status::Unknown => return SentinelStep::Transient,
                    }
                }
            },
        )
        .expect("warmed fixture connection")
}

#[derive(Default, Clone)]
struct CollectSink {
    texts: Arc<Mutex<Vec<String>>>,
}

impl IoSink for CollectSink {
    fn handle(&mut self, req: &IoRequest) {
        if let IoRequest::PutChars { text, .. } = req {
            self.texts.lock().expect("sink lock").push(text.clone());
        }
    }
}

// ---------------------------------------------------------------------------
// Test: io:format/2 via gleader-RPC reaches the tokio io host
// ---------------------------------------------------------------------------

/// OTP's rex worker calls `io:format/2` with the Rust tokio io host pid set
/// as the group-leader. The `{io_request, ...}` messages are routed to the
/// tokio io host; the host replies `{io_reply, ..., ok}` and the rex worker
/// returns `ok` to the RPC caller.
///
/// Verifications:
/// - RPC returns `ok`.
/// - The io host sink received the rendered text ("tokio_io\n").
///
/// The blocking sibling exercises the same gleader-RPC wire surface via
/// `io_ansi:fwrite` (OTP-29-gated). This test uses `io:format/2` so it runs
/// across the full supported OTP range.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_otp_io_format_via_gleader_rpc_reaches_tokio_io_host() {
    if !epmd_available() || !erl_available() {
        return;
    }
    let _lock = TEST_SERIAL_LOCK.lock().await;

    let fixture = match OtpFixture::start(&OtpNodeSpec::new("iohost_tokio_realotp")) {
        Some(f) => f,
        None => return,
    };
    if !fixture.wait_for_applications(&["kernel", "stdlib"], Duration::from_secs(10)) {
        return;
    }

    let our_short = "erly_iohost_tokio";
    let config = node_config_for_fixture(our_short, &fixture);
    let node = Node::start(config).await.expect("start tokio node");

    let sink = CollectSink::default();
    let texts = Arc::clone(&sink.texts);
    let mut io = {
        let mut sub = node.substrate().await;
        IoHost::with_substrate(&mut sub, sink).expect("io host start")
    };

    // Connect the tokio node to the fixture so that the io host can route
    // `{io_reply, ...}` sends back to the OTP-side `From` pid in each
    // io_request.
    node.connect_to(fixture.peer_node_name())
        .await
        .expect("tokio node connects to fixture");

    // Blocking dist connection for RPC control. Issues the gleader-RPC and
    // waits for the final reply. Uses a different node name so the tokio node
    // and this connection are distinct BEAM nodes. The gleader pid (io host)
    // is on the tokio node; OTP's rex sends io_requests there over the
    // existing tokio-node<->fixture dist link.
    let (mut conn, mut rpc) = connect_to_fixture(&fixture, "erly_iohost_ctrl");

    // Issue rpc:call(io, format, ["tokio_io~n", []]) with the io host as gleader.
    // OTP's rex sets its group_leader to io.pid() and calls io:format/2, which
    // sends {io_request, WorkerPid, Ref, {put_chars, unicode, io_lib, format,
    // ["tokio_io~n", []]}} to the tokio io host pid.
    let (id, msg) = rpc.call_with_gleader(
        GleaderSlot::Pid(io.pid().clone()),
        Atom::known("io"),
        Atom::known("format"),
        Term::List {
            elements: vec![Term::Binary(b"tokio_io~n".to_vec()), Term::Nil],
            tail: Box::new(Term::Nil),
        },
    );
    conn.send(msg).expect("send gleader rpc");

    // Drive loop: interleave non-blocking conn poll (for RPC reply) with async
    // io host drain (for io_request handling).
    //
    // conn.poll(0) is non-blocking; conn.poll(20ms) is a brief blocking wait
    // used AFTER yielding to the async executor so the tokio peer task can
    // flush the io_reply on the wire. With two worker threads, the brief block
    // on one thread does not stall the io_reply flush on the other.
    let deadline = Instant::now() + TIMEOUT;
    let reply = loop {
        if Instant::now() >= deadline {
            panic!("RPC timed out waiting for io:format reply");
        }

        // Flush any buffered events from the blocking conn (non-blocking).
        match conn.poll(Duration::ZERO) {
            Ok(events) => {
                for event in &events {
                    rpc.on_event(event);
                }
            }
            Err(e) => panic!("conn.poll: {e}"),
        }

        // Drain io_request messages from the tokio io host mailbox.
        loop {
            match io.mailbox().try_recv() {
                Ok(Some(event)) => {
                    handle_mailbox_event(&mut io, &node, event)
                        .await
                        .expect("handle io mailbox event");
                }
                Ok(None) => break,
                Err(_) => panic!("io host mailbox closed"),
            }
        }

        if let Status::Ready(term) = rpc.poll(id) {
            break term;
        }

        // Yield: let the tokio peer task flush the io_reply on the wire.
        tokio::task::yield_now().await;

        // Brief blocking wait for the next event from OTP (e.g. the RPC reply
        // after OTP processes the io_reply). The other tokio worker thread
        // continues running the io_reply send task while this thread waits.
        match conn.poll(Duration::from_millis(20)) {
            Ok(events) => {
                for event in &events {
                    rpc.on_event(event);
                }
            }
            Err(e) => panic!("conn.poll: {e}"),
        }
    };

    assert!(
        matches!(reply, Term::Atom(ref a) if a.as_str() == "ok"),
        "io:format should return ok, got {reply:?}"
    );

    let output = texts.lock().expect("sink lock").join("");
    assert!(
        output.contains("tokio_io"),
        "sink should contain 'tokio_io', got: {output:?}"
    );

    // Model the documented shutdown contract: `Drop` cannot unregister the
    // `group_leader` name (async teardown isn't possible in `Drop`); a real
    // consumer that intends to reuse the node or re-register the name must
    // call `IoHost::shutdown` explicitly. See `crates/erly-io-host-tokio/src
    // /lib.rs` `## Shutdown`. The test fixture is torn down after this point,
    // so the call is documentary -- but mirroring the contract here keeps the
    // realotp test a usable reference example.
    {
        let mut sub = node.substrate().await;
        io.shutdown(&mut sub).expect("io host shutdown");
    }
}
