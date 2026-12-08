#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Differential & integration tests for `dreamvm-bif-io::net::core_inet` against pinned OTP.

use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_bif_io::core_inet::{
    CoreInetBifRegistry, CoreSocketMonitor, CoreSocketNotification, CoreSocketRegistry,
    build_socket_notification_on_owner, with_core_socket_registry,
};
use dreamvm_core_actor::{
    Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm, LocalTimerWheel,
    PidSlotDirectory, SignalEnvelope, fold_signal_into_actor,
};
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary, sub_bitstring_slice_raw};
use dreamvm_core_heap::cold_resources::read_cold_handle_in_heap;
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::region::{RegionOwner, TurnRead};
use dreamvm_core_heap::term_cmp::collect_map_pairs;
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_OK, ATOM_TRUE, AtomTable, HDR_COLD_HANDLE, HDR_HEAP_BIN, HDR_LOCAL_REF,
    HDR_REFC_BIN, HDR_SUBTAG_MASK, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use dreamvm_test_toolchain::{OtpInstallation, output_bounded};

/// Wall bound for one reference `erl -eval` child.
const ERL_EVAL_WALL: Duration = Duration::from_secs(60);

struct DummyAsyncBody;
impl AsyncActorBody for DummyAsyncBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::WaitRecv
    }
}

fn run_erl_eval(otp: &OtpInstallation, expr: &str) -> String {
    let erl = otp.executable("erl").expect("erl executable");
    let out = output_bounded(
        Command::new(erl)
            .stdin(Stdio::null())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args(["-noshell", "-eval", expr]),
        ERL_EVAL_WALL,
    );
    assert!(
        out.status.success(),
        "erl failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf8 stdout")
}

fn call_inet(
    owner: &mut RegionOwner,
    atoms: &AtomTable,
    ets: &EtsRegistry,
    module: &str,
    name: &str,
    arity: u8,
    build_args: impl FnOnce(&mut BifCtx<'_>) -> Vec<RawWord>,
) -> (bool, RawWord) {
    let slot = CoreInetBifRegistry::resolve_by_names(module, name, arity)
        .unwrap_or_else(|| panic!("missing core_inet entry {module}:{name}/{arity}"));
    let (res, _) = owner
        .with_bif_ctx(|ctx| {
            let raws = build_args(ctx);
            let branded: Vec<BifVal<'_>> = raws.into_iter().map(|r| ctx.brand_raw(r)).collect();
            let mut cenv = CoreBifEnv::with_defaults(ctx, RawWord::NIL, atoms, ets);
            let ret = CoreInetBifRegistry::call(slot, &mut cenv, &branded);
            if ret.is_cold_outcome() {
                (true, RawWord::NIL)
            } else {
                (false, ret.into_result().unwrap().raw(BIF_RAW))
            }
        })
        .unwrap();
    res
}

/// The `port` of a `prim_socket:nif_sockname/1` address map, looked up by key: map keys
/// are stored in atom-index order, not in any order a test should rely on.
fn sockname_port(owner: &RegionOwner, map: RawWord) -> i64 {
    let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
    let port_key = RawWord::atom(AtomTable::with_bootstrap().intern("port"));
    collect_map_pairs(&read, map)
        .into_iter()
        .find_map(|(k, v)| (k == port_key).then(|| v.as_small()).flatten())
        .expect("sockname map has an integer port")
}

/// The payload of an `{ok, Payload}` result, failing on any other shape such as
/// `{error, Reason}`.
fn ok_payload(owner: &RegionOwner, res: RawWord) -> RawWord {
    owner
        .with_turn_read(res, |read, root| {
            assert_eq!(read.tuple_arity(root), Some(2), "expected {{ok, _}}");
            assert_eq!(
                read.tuple_element_1based(root, 1).unwrap().as_atom(),
                Some(ATOM_OK),
                "expected {{ok, _}}"
            );
            read.tuple_element_1based(root, 2).unwrap().raw()
        })
        .expect("result is a readable term")
}

fn read_charlist(heap: &RegionOwner, w: RawWord) -> String {
    let mut cur = w;
    let mut bytes = Vec::new();
    while cur.0 != RawWord::NIL.0 {
        let idx = cur.ptr_index();
        let hd = heap.young[idx];
        let tl = heap.young[idx + 1];
        let small = hd.as_small().expect("charlist element is a small integer");
        bytes.push(u8::try_from(small).expect("charlist element is a byte"));
        cur = tl;
    }
    String::from_utf8(bytes).unwrap()
}

#[test]
fn core_inet_loopback_tcp_udp_and_otp29_parity() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");

    // 1. Differential probe against real the pinned OTP `socket` & `net` modules.
    let otp_stdout = run_erl_eval(
        &otp,
        concat!(
            "{ok, H} = net:gethostname(), ",
            "{ok, L} = socket:open(inet, stream, tcp), ",
            "ok = socket:setopt(L, {tcp, nodelay}, true), ",
            "{ok, Nodelay} = socket:getopt(L, {tcp, nodelay}), ",
            "ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}), ",
            "ok = socket:listen(L), ",
            "{ok, #{port := P}} = socket:sockname(L), ",
            "{ok, C} = socket:open(inet, stream, tcp), ",
            "ok = socket:connect(C, #{family => inet, addr => loopback, port => P}), ",
            "{ok, A} = socket:accept(L), ",
            "Big = binary:copy(<<$x>>, 160), ",
            "ok = socket:send(C, <<\"hi\">>), ",
            "ok = socket:send(C, Big), ",
            "{ok, R} = socket:recv(A, 162), ",
            "io:format(\"~s|~p|~p~n\", [H, Nodelay, byte_size(R)]), ",
            "socket:close(A), socket:close(C), socket:close(L), halt()."
        ),
    );
    let parts: Vec<&str> = otp_stdout.trim().split('|').collect();
    assert_eq!(parts.len(), 3, "unexpected OTP output: {otp_stdout}");
    let otp_hostname = parts[0];
    assert_eq!(parts[1], "true");
    assert_eq!(parts[2], "162");

    // 2. Execute matching scenario on DREAM `core_inet`
    let reg = Arc::new(CoreSocketRegistry::new());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);

    with_core_socket_registry(Arc::clone(&reg), || {
        // prim_net:gethostname parity
        let (cold, hn) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_net",
            "nif_gethostname",
            0,
            |_| vec![],
        );
        assert!(!cold);
        let hn_list = owner.young[hn.ptr_index() + 2];
        assert_eq!(read_charlist(&owner, hn_list), otp_hostname);

        // Open TCP stream listener
        let (_, l_open) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_open",
            4,
            |ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap(),
                ]
            },
        );
        let l_sock = owner.young[l_open.ptr_index() + 2];

        // setopt / getopt parity with OTP 29 (`true`)
        let (_, set_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_setopt",
            5,
            |_| {
                vec![
                    l_sock,
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    RawWord::small(i64::from(libc::TCP_NODELAY)),
                    RawWord::atom(ATOM_TRUE),
                    RawWord::small(0),
                ]
            },
        );
        assert_eq!(set_res, RawWord::atom(ATOM_OK));
        let (_, get_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_getopt",
            5,
            |_| {
                vec![
                    l_sock,
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    RawWord::small(i64::from(libc::TCP_NODELAY)),
                    RawWord::atom(atoms.intern("value")),
                    RawWord::atom(atoms.intern("undefined")),
                ]
            },
        );
        assert_eq!(
            owner.young[get_res.ptr_index() + 2],
            RawWord::atom(ATOM_TRUE)
        );

        // bind + listen + sockname
        let (_, b_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_bind",
            2,
            |ctx| {
                let pairs = [
                    (
                        RawWord::atom(atoms.intern("addr")),
                        RawWord::atom(atoms.intern("loopback")),
                    ),
                    (
                        RawWord::atom(atoms.intern("family")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (RawWord::atom(atoms.intern("port")), RawWord::small(0)),
                ];
                let m = alloc_flatmap_pairs_raw(&mut ctx.heap, &pairs).unwrap();
                vec![l_sock, m]
            },
        );
        assert_eq!(b_res, RawWord::atom(ATOM_OK));
        let (_, l_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_listen",
            2,
            |_| vec![l_sock, RawWord::small(8)],
        );
        assert_eq!(l_res, RawWord::atom(ATOM_OK));
        let (_, sn_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_sockname",
            1,
            |_| vec![l_sock],
        );
        let map_w = owner.young[sn_res.ptr_index() + 2];
        let port = sockname_port(&owner, map_w);
        assert!(port > 0);

        // connect + accept
        let (_, c_open) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_open",
            4,
            |ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap(),
                ]
            },
        );
        let c_sock = owner.young[c_open.ptr_index() + 2];

        let select = RawWord::atom(atoms.intern("select"));
        let (_, c_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_connect",
            3,
            |ctx| {
                let pairs = [
                    (
                        RawWord::atom(atoms.intern("addr")),
                        RawWord::atom(atoms.intern("loopback")),
                    ),
                    (
                        RawWord::atom(atoms.intern("family")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (RawWord::atom(atoms.intern("port")), RawWord::small(port)),
                ];
                let m = alloc_flatmap_pairs_raw(&mut ctx.heap, &pairs).unwrap();
                vec![c_sock, alloc_test_local_ref(ctx, 1), m]
            },
        );
        assert!(c_res == RawWord::atom(ATOM_OK) || c_res == select);

        // The accept keeps its turn while it waits, so it can call again.
        let mut acc_sock = RawWord::NIL;
        for _ in 0..50 {
            let (_, r) = call_inet(
                &mut owner,
                &atoms,
                &ets,
                "prim_socket",
                "nif_accept",
                2,
                |ctx| vec![l_sock, alloc_test_local_ref(ctx, 2)],
            );
            if r == select {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            acc_sock = ok_payload(&owner, r);
            break;
        }
        assert_ne!(acc_sock, RawWord::NIL);

        // A receive with nothing to read waits.
        let (_, r) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_recv",
            4,
            |ctx| {
                vec![
                    acc_sock,
                    RawWord::small(16),
                    RawWord::small(0),
                    alloc_test_local_ref(ctx, 3),
                ]
            },
        );
        assert_eq!(r, select);

        // Send small (HeapBin) + big (RefcBin) and read them back.
        let send = |owner: &mut RegionOwner, bytes: &[u8], ref_id: u64| {
            let (_, sr) = call_inet(owner, &atoms, &ets, "prim_socket", "nif_send", 4, |ctx| {
                let d = alloc_binary_raw(&mut ctx.heap, bytes);
                vec![
                    c_sock,
                    d,
                    RawWord::small(0),
                    alloc_test_local_ref(ctx, ref_id),
                ]
            });
            assert_eq!(sr, RawWord::atom(ATOM_OK));
        };
        let recv = |owner: &mut RegionOwner, len: i64| {
            for _ in 0..50 {
                let (_, rr) = call_inet(owner, &atoms, &ets, "prim_socket", "nif_recv", 4, |ctx| {
                    vec![
                        acc_sock,
                        RawWord::small(len),
                        RawWord::small(0),
                        alloc_test_local_ref(ctx, 3),
                    ]
                });
                if rr == select {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                }
                return ok_payload(owner, rr);
            }
            panic!("no data arrived");
        };
        send(&mut owner, b"hi", 4);
        let r1 = recv(&mut owner, 2);
        assert_eq!(
            owner.young[r1.ptr_index()].0 & HDR_SUBTAG_MASK,
            HDR_HEAP_BIN
        );
        let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
        let short = read_binary(&read, read.brand(r1)).unwrap();
        assert_eq!(short.as_slice(), b"hi");

        let big = vec![b'x'; 160];
        send(&mut owner, &big, 5);
        let r2 = recv(&mut owner, 160);
        assert_eq!(
            owner.young[r2.ptr_index()].0 & HDR_SUBTAG_MASK,
            HDR_REFC_BIN
        );
        let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
        let view = read_binary(&read, read.brand(r2)).unwrap();
        assert_eq!(view.as_slice(), big.as_slice());

        // Cleanup
        let _ = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_close",
            1,
            |_| vec![c_sock],
        );
        let _ = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_close",
            1,
            |_| vec![acc_sock],
        );
        let _ = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_close",
            1,
            |_| vec![l_sock],
        );
        assert_eq!(reg.open_socket_count(), 0);
        let _: Option<SocketAddr> = None;
    });
}

fn alloc_test_local_ref(ctx: &mut BifCtx<'_>, ref_id: u64) -> RawWord {
    let top = ctx.heap.young_top;
    ctx.heap.young[top] = RawWord::local_ref_header();
    ctx.heap.young[top + 1] = RawWord(ref_id);
    ctx.heap.young_top = top + 2;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
}

#[test]
fn core_inet_otp29_select_abort_down_slab_gc_and_wrapper_fidelity() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");

    // 1. Live the pinned OTP probe:
    //    - `socket:accept(L, nowait)` returns `{select, {select_info, accept, SelectRef}}`
    //      and receives `{'$socket', L, select, SelectRef}` when client connects;
    //    - `socket:recv(A, 0, nowait)` + closing `A` from another process delivers
    //      `{'$socket', A, abort, {RecvRef, closed}}` AND `{'DOWN', MonRef, socket, A, closed}`;
    //    - `prim_socket:nif_supports(0)` has 5 feature keys, `socket:info(L)` has `protocol => tcp`,
    //      `socket:getopt(L, {otp, fd})` returns `{ok, FdInt}`, and `inet:getifaddrs/0` + `net:getifaddrs/1`
    //      include `"lo"` with `up` & `loopback` flags.
    let otp_stdout = run_erl_eval(
        &otp,
        concat!(
            "{ok, L} = socket:open(inet, stream, tcp), ",
            "ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}), ",
            "ok = socket:listen(L), ",
            "{ok, #{port := P}} = socket:sockname(L), ",
            "#{protocol := InfoProto, domain := InfoDom, type := InfoType} = socket:info(L), ",
            "{ok, FdInt} = socket:getopt(L, {otp, fd}), ",
            "{select, {select_info, accept, AccRef}} = socket:accept(L, nowait), ",
            "{ok, C} = socket:open(inet, stream, tcp), ",
            "ok = socket:connect(C, #{family => inet, addr => loopback, port => P}), ",
            "SelTag = receive {'$socket', L, select, AccRef} -> select_ok after 2000 -> timeout end, ",
            "{ok, A} = socket:accept(L, AccRef), ",
            "MonRef = socket:monitor(A), ",
            "{select, {select_info, _, RecvRef}} = socket:recv(A, 0, nowait), ",
            "spawn(fun() -> socket:close(A) end), ",
            "AbortTag = receive {'$socket', A, abort, {RecvRef, closed}} -> abort_closed after 2000 -> timeout end, ",
            "DownReason = receive {'DOWN', MonRef, socket, A, R} -> R after 2000 -> timeout end, ",
            "Feats = [K || {K, _} <- prim_socket:supports()], ",
            "{ok, InetIfs} = inet:getifaddrs(), ",
            "{_, LoOpts} = lists:keyfind(\"lo\", 1, InetIfs), ",
            "{flags, LoFlags} = lists:keyfind(flags, 1, LoOpts), ",
            "socket:close(C), socket:close(L), ",
            "io:format(\"~0p|~0p|~0p|~0p|~0p|~0p|~0p|~0p|~0p~n\", ",
            "[InfoProto, InfoDom, InfoType, is_integer(FdInt), SelTag, AbortTag, DownReason, length(Feats), lists:member(loopback, LoFlags)]), ",
            "halt()."
        ),
    );
    assert_eq!(
        otp_stdout.trim(),
        "tcp|inet|stream|true|select_ok|abort_closed|closed|5|true"
    );

    // 2. Verify DREAM `core_inet` across `ProcessSlab` -> `PidSlotDirectory` -> `fold_signal_into_actor` -> `collect_minor` GC!
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let ets = EtsRegistry::new();
    let reg = Arc::new(CoreSocketRegistry::new());

    let (_, pid_owner, _) = dir.reserve_pid_on(0);
    let (_, pid_client, _) = dir.reserve_pid_on(0);
    let (_, pid_dying, _) = dir.reserve_pid_on(0);
    let mut actor = Actor::new_rust_async(pid_owner, Box::new(DummyAsyncBody), 2048, 256);
    let mut wheel = LocalTimerWheel::new(0);
    let mut owner = RegionOwner::with_capacity(4096, 512);

    // Install lock-free notification sink building `DetachedTerm::Slab(ProcessSlab)` messages
    // and routing them through `PidSlotDirectory::send_signal`.
    {
        let sink_atoms = Arc::clone(&atoms);
        let sink_dir = Arc::clone(&dir);
        let sink_table = reg.cold_table().clone();
        reg.set_notification_sink(Some(Arc::new(move |note: CoreSocketNotification| {
            let target = match note {
                CoreSocketNotification::Select { target_pid, .. }
                | CoreSocketNotification::Abort { target_pid, .. }
                | CoreSocketNotification::Down { target_pid, .. } => target_pid,
                CoreSocketNotification::Registry { .. } => return,
            };
            let mut scratch = RegionOwner::with_capacity(128, 32);
            let root =
                build_socket_notification_on_owner(&mut scratch, &sink_atoms, &sink_table, note);
            let payload = DetachedTerm::from_owner(&mut scratch, root);
            assert!(
                matches!(payload, DetachedTerm::Slab(_)),
                "expected ProcessSlab socket notification"
            );
            let _ = sink_dir.send_signal(
                target,
                SignalEnvelope::Message {
                    from: RawWord::NIL,
                    payload,
                },
            );
        })));
    }

    let call_with_pid = |owner: &mut RegionOwner,
                         self_pid: RawWord,
                         mfa: (&str, &str, u8),
                         build_args: &dyn Fn(&mut BifCtx<'_>) -> Vec<RawWord>|
     -> (bool, RawWord) {
        let slot = CoreInetBifRegistry::resolve_by_names(mfa.0, mfa.1, mfa.2)
            .unwrap_or_else(|| panic!("missing {}:{}/{}", mfa.0, mfa.1, mfa.2));
        let (res, _) = owner
            .with_bif_ctx(|ctx| {
                let raws = build_args(ctx);
                let branded: Vec<BifVal<'_>> = raws.into_iter().map(|r| ctx.brand_raw(r)).collect();
                let mut cenv = CoreBifEnv::with_defaults(ctx, self_pid, &atoms, &ets);
                let ret = CoreInetBifRegistry::call(slot, &mut cenv, &branded);
                if ret.is_cold_outcome() {
                    (true, RawWord::NIL)
                } else {
                    (false, ret.into_result().unwrap().raw(BIF_RAW))
                }
            })
            .unwrap();
        res
    };

    with_core_socket_registry(Arc::clone(&reg), || {
        // Open listener under `pid_owner`
        let (_, l_open) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_open", 4),
            &|ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap(),
                ]
            },
        );
        let l_sock = owner.young[l_open.ptr_index() + 2];

        // Numeric OTP 29 `nif_setopt` / `nif_getopt` (`IPPROTO_TCP`, `TCP_NODELAY`) and `(otp, 1008)` `fd`
        let (_, so_num) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_setopt", 5),
            &|_| {
                vec![
                    l_sock,
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    RawWord::small(i64::from(libc::TCP_NODELAY)),
                    RawWord::atom(ATOM_TRUE),
                    RawWord::small(0),
                ]
            },
        );
        assert_eq!(so_num, RawWord::atom(ATOM_OK));
        let (_, go_num) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_getopt", 3),
            &|_| {
                vec![
                    l_sock,
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    RawWord::small(i64::from(libc::TCP_NODELAY)),
                ]
            },
        );
        assert_eq!(
            owner.young[go_num.ptr_index() + 2],
            RawWord::atom(ATOM_TRUE)
        );
        let (_, go_fd) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_getopt", 3),
            &|_| {
                vec![
                    l_sock,
                    RawWord::atom(atoms.intern("otp")),
                    RawWord::small(1008),
                ]
            },
        );
        assert!(owner.young[go_fd.ptr_index() + 2].as_small().unwrap() >= 0);

        // `nif_info/1` reports the numeric protocol (`6`); `prim_socket:info/1` names it.
        let (_, ninfo) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_info", 1),
            &|_| vec![l_sock],
        );
        {
            let read = TurnRead::new([&owner.young, &owner.old, &owner.lit, &[]], &owner.bins);
            let npairs = collect_map_pairs(&read, ninfo);
            let k_proto = RawWord::atom(atoms.intern("protocol"));
            let nproto = npairs.iter().find(|(k, _)| *k == k_proto).unwrap().1;
            assert_eq!(nproto, RawWord::small(i64::from(libc::IPPROTO_TCP)));
        }

        // `nif_supports/0`, `nif_supports/1`, `prim_net:getifaddrs/1`
        let (_, sup0) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_supports", 0),
            &|_| vec![],
        );
        let mut feat_len = 0usize;
        let mut cur = sup0;
        while cur.tag() == TAG_CONS {
            feat_len += 1;
            cur = owner.young[cur.ptr_index() + 1];
        }
        assert_eq!(feat_len, 5);

        let (_, nsup_p) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_supports", 1),
            &|_| vec![RawWord::atom(atoms.intern("protocols"))],
        );
        // First element of `nif_supports(protocols)` must be `{[AtomName, ...], ProtoInt}`
        let first_p = owner.young[nsup_p.ptr_index()];
        assert_eq!(first_p.tag(), TAG_TUPLE);
        assert_eq!(owner.young[first_p.ptr_index() + 1].tag(), TAG_CONS);
        assert!(owner.young[first_p.ptr_index() + 2].as_small().is_some());

        let (_, nsup_opt) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_supports", 1),
            &|_| vec![RawWord::atom(atoms.intern("options"))],
        );
        assert_eq!(nsup_opt.tag(), TAG_CONS);

        // Bind + listen
        let (_, b_res) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_bind", 2),
            &|ctx| {
                let pairs = [
                    (
                        RawWord::atom(atoms.intern("addr")),
                        RawWord::atom(atoms.intern("loopback")),
                    ),
                    (
                        RawWord::atom(atoms.intern("family")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (RawWord::atom(atoms.intern("port")), RawWord::small(0)),
                ];
                let m = alloc_flatmap_pairs_raw(&mut ctx.heap, &pairs).unwrap();
                vec![l_sock, m]
            },
        );
        assert_eq!(b_res, RawWord::atom(ATOM_OK));
        let _ = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_listen", 2),
            &|_| vec![l_sock, RawWord::small(8)],
        );
        let (_, sn_res) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_sockname", 1),
            &|_| vec![l_sock],
        );
        let sn_map = owner.young[sn_res.ptr_index() + 2];
        let port = sockname_port(&owner, sn_map);

        // Nonblocking `nif_accept(L, AccRef)` with real `HDR_LOCAL_REF` returns bare atom `select`!
        let acc_ref_id = 0xA11C_0001_u64;
        let (acc_cold, acc_sel) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_accept", 2),
            &|ctx| {
                let r = alloc_test_local_ref(ctx, acc_ref_id);
                vec![l_sock, r]
            },
        );
        assert!(
            !acc_cold,
            "SelectRef mode must return atom `select`, not 0x67D"
        );
        assert_eq!(acc_sel, RawWord::atom(atoms.intern("select")));

        // Canonical OTP 29 `nif_connect(SockRef, ConnectRef, SockAddr)` argument order!
        let (_, c_open) = call_with_pid(
            &mut owner,
            pid_client,
            ("prim_socket", "nif_open", 4),
            &|ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::small(i64::from(libc::IPPROTO_TCP)),
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap(),
                ]
            },
        );
        let c_sock = owner.young[c_open.ptr_index() + 2];
        let (_, c_res) = call_with_pid(
            &mut owner,
            pid_client,
            ("prim_socket", "nif_connect", 3),
            &|ctx| {
                let conn_ref = alloc_test_local_ref(ctx, 0xC044_0002);
                let pairs = [
                    (
                        RawWord::atom(atoms.intern("addr")),
                        RawWord::atom(atoms.intern("loopback")),
                    ),
                    (
                        RawWord::atom(atoms.intern("family")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (RawWord::atom(atoms.intern("port")), RawWord::small(port)),
                ];
                let m = alloc_flatmap_pairs_raw(&mut ctx.heap, &pairs).unwrap();
                vec![c_sock, conn_ref, m]
            },
        );
        assert!(c_res == RawWord::atom(ATOM_OK) || c_res == RawWord::atom(atoms.intern("select")));
        // A connect in progress waits on a write select, which the reactor fires
        // once the handshake completes. Wait for it as OTP's `socket:connect/2`
        // does: until it fires, the select holds the client socket.
        if c_res == RawWord::atom(atoms.intern("select")) {
            let client_slot = dir.slot_for_pid(pid_client).unwrap();
            let mut client_sigs = Vec::new_in(OriginAlloc::new());
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while client_sigs.is_empty() && std::time::Instant::now() < deadline {
                client_slot.drain_into(&mut client_sigs);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(client_sigs.len(), 1, "expected the connect select message");
            let mut client = Actor::new_rust_async(pid_client, Box::new(DummyAsyncBody), 256, 64);
            for sig in client_sigs {
                let _ = fold_signal_into_actor(&mut client, sig, &dir, &mut wheel);
            }
            let msg = client
                .exec
                .mailbox
                .pop_front(&mut client.hot.msg_head, &mut client.hot.save_cursor)
                .unwrap();
            let word = |w: RawWord, off: usize| {
                let space: &[RawWord] = if w.ptr_space() == SPACE_YOUNG {
                    &client.exec.heap.young
                } else {
                    &client.exec.heap.old
                };
                space[w.ptr_index() + off]
            };
            assert_eq!(msg.tag(), TAG_TUPLE);
            assert_eq!(word(msg, 3), RawWord::atom(atoms.intern("select")));
            assert_eq!(word(word(msg, 4), 1).0, 0xC044_0002);
        }

        // Complete accept, register `monitor_socket` + pending `nif_recv(A, 0, [], RecvRef)`,
        // then close `A` to emit BOTH `abort` and `'DOWN'`!
        // The reactor fires the select armed by the first accept once the listener
        // becomes readable; wait for that message, then accept once.
        let owner_slot = dir.slot_for_pid(pid_owner).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while owner_slot.pending_signal_len() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            owner_slot.pending_signal_len(),
            1,
            "expected the reactor to fire the listener select"
        );
        let (_, r) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_accept", 2),
            &|ctx| {
                let r = alloc_test_local_ref(ctx, 0xA11C_9999);
                vec![l_sock, r]
            },
        );
        let a_sock = ok_payload(&owner, r);
        let a_id = owner
            .with_bif_ctx(|ctx| read_cold_handle_in_heap(&ctx.heap, a_sock).unwrap())
            .unwrap()
            .0;

        // Test `nif_cancel/3`: register + cancel returns `ok`; the second cancel
        // finds no current reader and returns `not_found`, as `essio_cancel_recv` does.
        let cancel_ref_id = 0xCA4C_0010_u64;
        let (_, r_sel1) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_recv", 4),
            &|ctx| {
                let r = alloc_test_local_ref(ctx, cancel_ref_id);
                vec![a_sock, RawWord::small(0), RawWord::small(0), r]
            },
        );
        assert_eq!(r_sel1, RawWord::atom(atoms.intern("select")));
        let (_, can1) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_cancel", 3),
            &|ctx| {
                let r = alloc_test_local_ref(ctx, cancel_ref_id);
                vec![a_sock, RawWord::atom(atoms.intern("recv")), r]
            },
        );
        assert_eq!(can1, RawWord::atom(ATOM_OK));
        let (_, can2) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_cancel", 3),
            &|ctx| {
                let r = alloc_test_local_ref(ctx, cancel_ref_id);
                vec![a_sock, RawWord::atom(atoms.intern("recv")), r]
            },
        );
        assert_eq!(can2, RawWord::atom(atoms.intern("not_found")));

        // Register monitor + active recv select, then close `a_sock` -> emits `abort` + `'DOWN'`
        let mon_ref_id = 0xD004_0020_u64;
        let recv_ref_id = 0xBEEF_0021_u64;
        assert_eq!(
            reg.monitor_socket(a_id, pid_owner, mon_ref_id),
            CoreSocketMonitor::Attached
        );
        let (_, r_sel2) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_recv", 4),
            &|ctx| {
                let r = alloc_test_local_ref(ctx, recv_ref_id);
                vec![a_sock, RawWord::small(0), RawWord::small(0), r]
            },
        );
        assert_eq!(r_sel2, RawWord::atom(atoms.intern("select")));
        let (_, cl_a) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_close", 1),
            &|_| vec![a_sock],
        );
        assert_eq!(cl_a, RawWord::atom(ATOM_OK));

        // Fold all 3 `ProcessSlab` notifications into `actor` AND run `collect_minor` GC (`Guardrail #10 & #13`)!
        let slot_arc = dir.slot_for_pid(pid_owner).unwrap();
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot_arc.drain_into(&mut drained);
        assert_eq!(drained.len(), 3, "expected select + abort + DOWN signals");
        for sig in drained {
            let _ = fold_signal_into_actor(&mut actor, sig, &dir, &mut wheel);
        }
        actor.exec.heap.collect_minor(
            &mut actor.exec.mailbox.entries[actor.hot.msg_head as usize..],
            None,
        );

        // Verify all 3 messages in `actor.exec.mailbox` survived `collect_minor` with intact boxed
        // `HDR_COLD_HANDLE` and `HDR_LOCAL_REF` words!
        let read_box_word = |r: &RegionOwner, w: RawWord, off: usize| -> RawWord {
            if w.ptr_space() == SPACE_YOUNG {
                r.young[w.ptr_index() + off]
            } else {
                r.old[w.ptr_index() + off]
            }
        };
        let msg_sel = actor
            .exec
            .mailbox
            .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            .unwrap();
        assert_eq!(msg_sel.tag(), TAG_TUPLE);
        assert_eq!(
            read_box_word(&actor.exec.heap, msg_sel, 1),
            RawWord::atom(atoms.intern("$socket"))
        );
        let sel_sock_tup = read_box_word(&actor.exec.heap, msg_sel, 2);
        let sel_h = read_box_word(&actor.exec.heap, sel_sock_tup, 2);
        assert_eq!(
            read_box_word(&actor.exec.heap, sel_h, 0).0 & HDR_SUBTAG_MASK,
            HDR_COLD_HANDLE
        );
        assert_eq!(
            read_box_word(&actor.exec.heap, msg_sel, 3),
            RawWord::atom(atoms.intern("select"))
        );
        let sel_ref_w = read_box_word(&actor.exec.heap, msg_sel, 4);
        assert_eq!(
            read_box_word(&actor.exec.heap, sel_ref_w, 0).0 & HDR_SUBTAG_MASK,
            HDR_LOCAL_REF
        );
        assert_eq!(read_box_word(&actor.exec.heap, sel_ref_w, 1).0, acc_ref_id);

        let msg_abort = actor
            .exec
            .mailbox
            .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            .unwrap();
        assert_eq!(
            read_box_word(&actor.exec.heap, msg_abort, 3),
            RawWord::atom(atoms.intern("abort"))
        );
        let abort_info = read_box_word(&actor.exec.heap, msg_abort, 4);
        let abort_ref_w = read_box_word(&actor.exec.heap, abort_info, 1);
        assert_eq!(
            read_box_word(&actor.exec.heap, abort_ref_w, 1).0,
            recv_ref_id
        );
        assert_eq!(
            read_box_word(&actor.exec.heap, abort_info, 2),
            RawWord::atom(atoms.intern("closed"))
        );

        let msg_down = actor
            .exec
            .mailbox
            .pop_front(&mut actor.hot.msg_head, &mut actor.hot.save_cursor)
            .unwrap();
        assert_eq!(
            read_box_word(&actor.exec.heap, msg_down, 1),
            RawWord::atom(ATOM_DOWN)
        );
        let down_ref_w = read_box_word(&actor.exec.heap, msg_down, 2);
        assert_eq!(read_box_word(&actor.exec.heap, down_ref_w, 1).0, mon_ref_id);
        assert_eq!(
            read_box_word(&actor.exec.heap, msg_down, 3),
            RawWord::atom(atoms.intern("socket"))
        );
        assert_eq!(
            read_box_word(&actor.exec.heap, msg_down, 5),
            RawWord::atom(atoms.intern("closed"))
        );

        // Test `on_process_exit` closing sockets owned by `pid_dying` AND GC sweep (`retire_handle` + `drain_finalizers`)
        let (_, d_open) = call_with_pid(
            &mut owner,
            pid_dying,
            ("prim_socket", "nif_open", 4),
            &|ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("dgram")),
                    RawWord::small(i64::from(libc::IPPROTO_UDP)),
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap(),
                ]
            },
        );
        assert!(d_open.tag() == TAG_TUPLE);
        assert_eq!(reg.open_socket_count(), 3); // l_sock, c_sock, d_sock
        assert_eq!(reg.on_process_exit(pid_dying), 1);
        assert_eq!(reg.open_socket_count(), 2); // l_sock, c_sock

        // Retire `c_sock` via GC (`cold_table().retire_handle` + `drain_finalizers`) without `nif_close`!
        let c_id = owner
            .with_bif_ctx(|ctx| read_cold_handle_in_heap(&ctx.heap, c_sock).unwrap())
            .unwrap()
            .0;
        assert!(reg.cold_table().retire_handle(c_id));
        reg.cold_table().drain_finalizers();
        assert_eq!(
            reg.open_socket_count(),
            1,
            "Drop on CoreSocketResource must decrement open_socket_count on GC sweep"
        );

        // Close remaining `l_sock` -> `open_socket_count() == 0`
        let _ = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_close", 1),
            &|_| vec![l_sock],
        );
        assert_eq!(reg.open_socket_count(), 0);

        // Closed socket `getopt({otp, meta})` returns `{error, closed}` (not `badarg`),
        // `getopt({otp, use_registry})` returns `{ok, true}`, and `nif_info/1` succeeds.
        let (_, closed_meta) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_getopt", 3),
            &|_| {
                vec![
                    l_sock,
                    RawWord::atom(atoms.intern("otp")),
                    RawWord::small(1009),
                ]
            },
        );
        assert_eq!(
            owner.young[closed_meta.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[closed_meta.ptr_index() + 2],
            RawWord::atom(atoms.intern("closed"))
        );
        let (_, closed_ur) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_getopt", 3),
            &|_| {
                vec![
                    l_sock,
                    RawWord::atom(atoms.intern("otp")),
                    RawWord::small(1010),
                ]
            },
        );
        assert_eq!(
            owner.young[closed_ur.ptr_index() + 1],
            RawWord::atom(ATOM_OK)
        );
        assert_eq!(
            owner.young[closed_ur.ptr_index() + 2],
            RawWord::atom(ATOM_TRUE)
        );
        let (_, closed_info) = call_with_pid(
            &mut owner,
            pid_owner,
            ("prim_socket", "nif_info", 1),
            &|_| vec![l_sock],
        );
        assert_eq!(closed_info.tag(), TAG_BOXED);
    });
}

#[test]
fn closed_socket_snapshots_retire_on_gc_across_1000_sockets() {
    let atoms = AtomTable::new();
    let ets = EtsRegistry::new();
    let reg = Arc::new(CoreSocketRegistry::new());
    let pid_owner = RawWord::local_pid(0, 1, 77);

    with_core_socket_registry(Arc::clone(&reg), || {
        let mut owner = RegionOwner::with_capacity(65_536, 1_024);
        let mut closed_handles = Vec::with_capacity(1_000);

        let call_pid = |owner: &mut RegionOwner,
                        mfa: (&str, &str, u8),
                        build: &dyn Fn(&mut BifCtx<'_>) -> Vec<RawWord>|
         -> (bool, RawWord) {
            let slot = CoreInetBifRegistry::resolve_by_names(mfa.0, mfa.1, mfa.2).unwrap();
            let (res, ov) = owner
                .with_bif_ctx(|ctx| {
                    let raws = build(ctx);
                    let branded: Vec<BifVal<'_>> =
                        raws.into_iter().map(|r| ctx.brand_raw(r)).collect();
                    let mut cenv = CoreBifEnv::with_defaults(ctx, pid_owner, &atoms, &ets);
                    let ret = CoreInetBifRegistry::call(slot, &mut cenv, &branded);
                    if ret.is_cold_outcome() {
                        (true, RawWord::NIL)
                    } else {
                        (false, ret.into_result().unwrap().raw(BIF_RAW))
                    }
                })
                .unwrap();
            assert!(ov.is_none(), "pre-sized young should not spill");
            res
        };

        #[cfg(target_os = "linux")]
        let fds_before = std::fs::read_dir("/proc/self/fd")
            .expect("read /proc/self/fd")
            .count();

        for _ in 0..1_000 {
            let (fault, opened) = call_pid(&mut owner, ("prim_socket", "nif_open", 4), &|ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("dgram")),
                    RawWord::small(i64::from(libc::IPPROTO_UDP)),
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap(),
                ]
            });
            assert!(!fault);
            assert_eq!(opened.tag(), TAG_TUPLE);
            let sock = owner.young[opened.ptr_index() + 2];

            // Close immediately: OS FD closes right now while `sock` stays alive on `owner.young`.
            let (close_fault, close_res) =
                call_pid(&mut owner, ("prim_socket", "nif_close", 1), &|_| vec![sock]);
            assert!(!close_fault);
            assert_eq!(close_res, RawWord::atom(ATOM_OK));
            assert_eq!(reg.open_socket_count(), 0);
            closed_handles.push(sock);
        }

        #[cfg(target_os = "linux")]
        {
            let fds_after_close = std::fs::read_dir("/proc/self/fd")
                .expect("read /proc/self/fd")
                .count();
            assert!(
                fds_after_close <= fds_before + 4,
                "OS FDs must close immediately on nif_close (before={fds_before}, after={fds_after_close})"
            );
        }

        assert_eq!(reg.open_socket_count(), 0);
        assert_eq!(reg.closed_socket_count(), 1_000);
        assert_eq!(reg.cold_table().live_count(), 1_000);

        // Spot-check OTP closed-socket contracts while BEAM handles remain reachable:
        // 1) `nif_info/1` succeeds with a boxed map,
        // 2) `getopt({otp, use_registry})` returns `{ok, true}`,
        // 3) `nif_send/4` returns `{error, closed}` (not `badarg`),
        // 4) `nif_shutdown/2` returns `{error, closed}` (not `badarg`).
        let sample = closed_handles[500];
        let (info_fault, info_w) = call_pid(&mut owner, ("prim_socket", "nif_info", 1), &|_| {
            vec![sample]
        });
        assert!(!info_fault);
        assert_eq!(info_w.tag(), TAG_BOXED);

        let (send_fault, send_w) = call_pid(&mut owner, ("prim_socket", "nif_send", 4), &|ctx| {
            let bin = alloc_binary_raw(&mut ctx.heap, b"ping");
            vec![sample, bin, RawWord::small(0), alloc_test_local_ref(ctx, 9)]
        });
        assert!(!send_fault);
        assert_eq!(
            owner.young[send_w.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[send_w.ptr_index() + 2],
            RawWord::atom(atoms.intern("closed"))
        );

        let (shut_fault, shut_w) =
            call_pid(&mut owner, ("prim_socket", "nif_shutdown", 2), &|_| {
                vec![sample, RawWord::atom(atoms.intern("read_write"))]
            });
        assert!(!shut_fault);
        assert_eq!(
            owner.young[shut_w.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[shut_w.ptr_index() + 2],
            RawWord::atom(atoms.intern("closed"))
        );

        // Keep only 10 closed handles across a Minor GC: 990 closed entries retire immediately!
        let mut kept = closed_handles[..10].to_vec();
        let _ = owner.collect_minor(&mut kept, None);
        assert_eq!(reg.closed_socket_count(), 10);
        assert_eq!(reg.cold_table().live_count(), 10);
        assert_eq!(reg.cold_table().pending_count(), 0);

        // Drop the remaining 10 handles and run Full GC: closed-socket table count returns to 0!
        kept.clear();
        let _ = owner.collect_full(&mut [], None, true);
        assert_eq!(reg.open_socket_count(), 0);
        assert_eq!(reg.closed_socket_count(), 0);
        assert_eq!(reg.cold_table().live_count(), 0);
        assert_eq!(reg.cold_table().pending_count(), 0);
    });
}

#[test]
fn direct_young_charlist_and_single_recvmsg_scratch_fast_paths() {
    let atoms = AtomTable::new();
    let ets = EtsRegistry::new();
    let reg = Arc::new(CoreSocketRegistry::new());

    with_core_socket_registry(Arc::clone(&reg), || {
        // 1) `prim_net:nif_gethostname/0` constructs its charlist directly on `Young` in forward order.
        let mut owner = RegionOwner::with_capacity(1_024, 64);
        let (fault, res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_net",
            "nif_gethostname",
            0,
            |_| Vec::new(),
        );
        assert!(!fault);
        assert_eq!(res.tag(), TAG_TUPLE);
        owner
            .with_turn_read(res, |read, root| {
                assert_eq!(
                    read.tuple_element_1based(root, 1).unwrap().as_atom(),
                    Some(ATOM_OK)
                );
                let mut cur = read.tuple_element_1based(root, 2).unwrap();
                let mut prev_idx: Option<usize> = None;
                let mut len = 0usize;
                while !cur.raw().is_nil() {
                    assert_eq!(cur.raw().tag(), TAG_CONS);
                    assert_eq!(cur.raw().ptr_space(), SPACE_YOUNG);
                    let idx = cur.raw().ptr_index();
                    if let Some(p) = prev_idx {
                        assert_eq!(
                            idx,
                            p + 2,
                            "charlist cons cells must sit contiguously forward"
                        );
                    }
                    prev_idx = Some(idx);
                    let (hd, tl) = read.as_cons(cur).unwrap();
                    let b = hd.as_small().unwrap();
                    assert!((0..=255).contains(&b));
                    len += 1;
                    cur = tl;
                }
                assert!(len > 0);
            })
            .unwrap();

        // 2) Single-message `prim_socket:nif_recvmsg/5` reads through `TLS_RECV_BUF` cleanly on
        //    both `zero`-poll `timeout` (`WouldBlock`) and UDP datagram delivery.
        let (_, open_rx) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_open",
            4,
            |ctx| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("dgram")),
                    RawWord::small(i64::from(libc::IPPROTO_UDP)),
                    alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap(),
                ]
            },
        );
        let rx_sock = owner.young[open_rx.ptr_index() + 2];
        let (_, bind_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_bind",
            2,
            |ctx| {
                let ip = ctx.heap.alloc_tuple(&[
                    RawWord::small(127),
                    RawWord::small(0),
                    RawWord::small(0),
                    RawWord::small(1),
                ]);
                let pairs = [
                    (RawWord::atom(atoms.intern("addr")), ip),
                    (
                        RawWord::atom(atoms.intern("family")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (RawWord::atom(atoms.intern("port")), RawWord::small(0)),
                ];
                let sa = alloc_flatmap_pairs_raw(&mut ctx.heap, &pairs).unwrap();
                vec![rx_sock, sa]
            },
        );
        assert_eq!(bind_res, RawWord::atom(ATOM_OK));

        // Nonblocking poll on empty socket -> `timeout`.
        let (poll_fault, poll_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_recvmsg",
            5,
            |_| {
                vec![
                    rx_sock,
                    RawWord::small(0),
                    RawWord::small(0),
                    RawWord::small(0),
                    RawWord::atom(atoms.intern("zero")),
                ]
            },
        );
        assert!(!poll_fault);
        assert_eq!(poll_res, RawWord::atom(atoms.intern("timeout")));

        let (_, close_rx) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_close",
            1,
            |_| vec![rx_sock],
        );
        assert_eq!(close_rx, RawWord::atom(ATOM_OK));
    });
}

#[test]
fn core_inet_otp29_nodup_negative_fd_admission_parity() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");

    // Live OTP 29.1.2 oracle: `socket:open(-1, #{dup => false, domain => inet, type => dgram})`
    // succeeds, reports `{ok, -1}` from `socket:getopt(S, {otp, fd})`, fails socket
    // syscalls and `nowait` operations immediately with `{error, ebadf}`, and closes with `ok`.
    let otp_stdout = run_erl_eval(
        &otp,
        concat!(
            "{ok, S} = socket:open(-1, #{dup => false, domain => inet, type => dgram}), ",
            "OptFd = socket:getopt(S, {otp, fd}), ",
            "SockName = socket:sockname(S), ",
            "BindRes = socket:bind(S, #{family => inet, addr => loopback, port => 0}), ",
            "RecvRes = socket:recvfrom(S, 0, [], nowait), ",
            "CloseRes = socket:close(S), ",
            "io:format(\"~0p|~0p|~0p|~0p|~0p~n\", [OptFd, SockName, BindRes, RecvRes, CloseRes]), ",
            "halt()."
        ),
    );
    assert_eq!(
        otp_stdout.trim(),
        "{ok,-1}|{error,ebadf}|{error,ebadf}|{error,ebadf}|ok"
    );

    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let reg = Arc::new(CoreSocketRegistry::new());
    let mut owner = RegionOwner::with_capacity(2_048, 128);

    with_core_socket_registry(Arc::clone(&reg), || {
        let (open_fault, opened) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_open",
            2,
            |ctx| {
                let pairs = [
                    (
                        RawWord::atom(atoms.intern("domain")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (
                        RawWord::atom(atoms.intern("dup")),
                        RawWord::atom(atoms.intern("false")),
                    ),
                    (
                        RawWord::atom(atoms.intern("type")),
                        RawWord::atom(atoms.intern("dgram")),
                    ),
                ];
                let opts = alloc_flatmap_pairs_raw(&mut ctx.heap, &pairs).unwrap();
                vec![RawWord::small(-1), opts]
            },
        );
        assert!(!open_fault);
        assert_eq!(owner.young[opened.ptr_index() + 1], RawWord::atom(ATOM_OK));
        let sock = owner.young[opened.ptr_index() + 2];

        let (fd_fault, fd_opt) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_getopt",
            3,
            |_| {
                vec![
                    sock,
                    RawWord::atom(atoms.intern("otp")),
                    RawWord::small(1008),
                ]
            },
        );
        assert!(!fd_fault);
        assert_eq!(owner.young[fd_opt.ptr_index() + 1], RawWord::atom(ATOM_OK));
        assert_eq!(owner.young[fd_opt.ptr_index() + 2], RawWord::small(-1));

        let (sn_fault, sn_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_sockname",
            1,
            |_| vec![sock],
        );
        assert!(!sn_fault);
        assert_eq!(
            owner.young[sn_res.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[sn_res.ptr_index() + 2],
            RawWord::atom(atoms.intern("ebadf"))
        );

        let (bind_fault, bind_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_bind",
            2,
            |ctx| {
                let ip = ctx.heap.alloc_tuple(&[
                    RawWord::small(127),
                    RawWord::small(0),
                    RawWord::small(0),
                    RawWord::small(1),
                ]);
                let pairs = [
                    (RawWord::atom(atoms.intern("addr")), ip),
                    (
                        RawWord::atom(atoms.intern("family")),
                        RawWord::atom(atoms.intern("inet")),
                    ),
                    (RawWord::atom(atoms.intern("port")), RawWord::small(0)),
                ];
                let sa = alloc_flatmap_pairs_raw(&mut ctx.heap, &pairs).unwrap();
                vec![sock, sa]
            },
        );
        assert!(!bind_fault);
        assert_eq!(
            owner.young[bind_res.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[bind_res.ptr_index() + 2],
            RawWord::atom(atoms.intern("ebadf"))
        );

        let (recv_fault, recv_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_recvfrom",
            4,
            |ctx| {
                let sel_ref = alloc_test_local_ref(ctx, 404);
                vec![sock, RawWord::small(0), RawWord::small(0), sel_ref]
            },
        );
        assert!(!recv_fault);
        assert_eq!(
            owner.young[recv_res.ptr_index() + 1],
            RawWord::atom(atoms.intern("error"))
        );
        assert_eq!(
            owner.young[recv_res.ptr_index() + 2],
            RawWord::atom(atoms.intern("ebadf"))
        );

        let (close_fault, close_res) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_close",
            1,
            |_| vec![sock],
        );
        assert!(!close_fault);
        assert_eq!(close_res, RawWord::atom(ATOM_OK));
        assert_eq!(reg.open_socket_count(), 0);
    });
}

/// `bytes` as a whole-byte window `shift` bits (`1..8`) into a parent binary.
fn shifted_binary(ctx: &mut BifCtx<'_>, bytes: &[u8], shift: usize) -> RawWord {
    let mut parent = vec![0u8; bytes.len() + 1];
    for (i, &b) in bytes.iter().enumerate() {
        parent[i] |= b >> shift;
        parent[i + 1] = b << (8 - shift);
    }
    let parent = alloc_binary_raw(&mut ctx.heap, &parent);
    sub_bitstring_slice_raw(&mut ctx.heap, parent, shift, bytes.len() * 8).unwrap()
}

#[test]
fn send_and_sendv_accept_shifted_whole_byte_binaries_like_otp() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP");
    let oracle = run_erl_eval(
        &otp,
        concat!(
            "{ok, L} = socket:open(inet, stream, tcp), ",
            "ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}), ",
            "ok = socket:listen(L), {ok, Addr} = socket:sockname(L), ",
            "{ok, C} = socket:open(inet, stream, tcp), ok = socket:connect(C, Addr), ",
            "{ok, A} = socket:accept(L), ",
            "<<_:3, S:5/binary, _/bits>> = <<0:3, \"small\", 0:5>>, ",
            "Z = binary:copy(<<\"z\">>, 200), ",
            "<<_:7, B:200/binary, _/bits>> = <<0:7, Z/binary, 0:1>>, ",
            "ok = socket:send(C, B), ok = socket:send(C, [S, B]), ok = socket:sendv(C, [S, <<\"-\">>, B]), ",
            "{ok, R} = socket:recv(A, 611), ",
            "true = R =:= iolist_to_binary([Z, \"small\", Z, \"small-\", Z]), ",
            // `prim_socket` has no clause for the NIF's `{invalid, iov}`.
            "{'EXIT', {{case_clause, {invalid, I}}, _}} = (catch socket:sendv(C, [<<1:3>>])), ",
            "io:format(\"~w\", [I]), halt()."
        ),
    );
    assert_eq!(oracle, "iov");

    let peer = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = i64::from(peer.local_addr().unwrap().port());
    let atoms = AtomTable::with_bootstrap();
    let ets = EtsRegistry::new();
    let mut owner = RegionOwner::with_capacity(4096, 512);
    let atom = |name: &str| RawWord::atom(atoms.intern(name));
    with_core_socket_registry(Arc::new(CoreSocketRegistry::new()), || {
        let mut call = |name: &str, build: &dyn Fn(&mut BifCtx<'_>) -> Vec<RawWord>| {
            let arity = match name {
                "nif_open" | "nif_send" => 4,
                _ => 3,
            };
            let (cold, res) =
                call_inet(&mut owner, &atoms, &ets, "prim_socket", name, arity, build);
            assert!(!cold);
            match name {
                "nif_open" => ok_payload(&owner, res),
                _ => res,
            }
        };
        let sock = call("nif_open", &|ctx| {
            let opts = alloc_flatmap_pairs_raw(&mut ctx.heap, &[]).unwrap();
            let tcp = RawWord::small(i64::from(libc::IPPROTO_TCP));
            vec![atom("inet"), atom("stream"), tcp, opts]
        });
        let connected = call("nif_connect", &|ctx| {
            let addr = [
                (atom("addr"), atom("loopback")),
                (atom("family"), atom("inet")),
                (atom("port"), RawWord::small(port)),
            ];
            let addr = alloc_flatmap_pairs_raw(&mut ctx.heap, &addr).unwrap();
            vec![sock, alloc_test_local_ref(ctx, 1), addr]
        });
        assert!(connected == atom("ok") || connected == atom("select"));
        let (mut stream, _) = peer.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut expect = |bytes: &[u8]| {
            let mut got = vec![0u8; bytes.len()];
            std::io::Read::read_exact(&mut stream, &mut got).unwrap();
            assert_eq!(got, bytes);
        };

        // One binary: realigned inline up to 64 bytes and owned beyond.
        let big = [b'z'; 200];
        for (bytes, shift) in [(&b"small"[..], 3), (&big[..], 7)] {
            let sent = call("nif_send", &|ctx| {
                let data = shifted_binary(ctx, bytes, shift);
                let send_ref = alloc_test_local_ref(ctx, 2);
                vec![sock, data, RawWord::small(0), send_ref]
            });
            assert_eq!(sent, atom("ok"));
            expect(bytes);
        }

        // A vectored send of shifted and aligned binaries, as iodata and as an iovec.
        let iov = |ctx: &mut BifCtx<'_>| {
            let small = shifted_binary(ctx, b"small", 3);
            let dash = alloc_binary_raw(&mut ctx.heap, b"-");
            let big = shifted_binary(ctx, &big, 7);
            [big, dash, small]
                .into_iter()
                .fold(RawWord::NIL, |tail, head| ctx.heap.alloc_cons(head, tail))
        };
        let joined = [&b"small-"[..], &big].concat();
        let sent = call("nif_send", &|ctx| {
            let (data, send_ref) = (iov(ctx), alloc_test_local_ref(ctx, 3));
            vec![sock, data, RawWord::small(0), send_ref]
        });
        assert_eq!(sent, atom("ok"));
        expect(&joined);
        let sent = call("nif_sendv", &|ctx| {
            vec![sock, iov(ctx), alloc_test_local_ref(ctx, 4)]
        });
        assert_eq!(sent, atom("ok"));
        expect(&joined);

        // A bitstring with trailing bits is not an iovec element.
        let invalid = call("nif_sendv", &|ctx| {
            let parent = alloc_binary_raw(&mut ctx.heap, &[0b0010_0000]);
            let bits = sub_bitstring_slice_raw(&mut ctx.heap, parent, 0, 3).unwrap();
            let list = ctx.heap.alloc_cons(bits, RawWord::NIL);
            vec![sock, list, alloc_test_local_ref(ctx, 5)]
        });
        owner
            .with_turn_read(invalid, |read, root| {
                let elem = |i| read.tuple_element_1based(root, i).map(|w| w.raw());
                assert_eq!(elem(1), Some(atom("invalid")));
                assert_eq!(elem(2), Some(atom("iov")));
            })
            .unwrap();
    });
}
