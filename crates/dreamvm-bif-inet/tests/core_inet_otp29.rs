#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Differential & integration tests for `dreamvm-bif-inet::core_inet` against pinned OTP 29.0.5.

use std::net::SocketAddr;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_bif_inet::core_inet::{
    CoreInetBifRegistry, CoreIoInterest, CoreIoOp, CoreSocketRegistry, take_pending_trap_io,
    with_core_socket_registry,
};
use dreamvm_core_bif::{BifCtx, BifVal, CoreBifEnv, RegionOwnerBifExt};
use dreamvm_core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_core_heap::ets::EtsRegistry;
use dreamvm_core_heap::flatmap::alloc_flatmap_pairs_raw;
use dreamvm_core_heap::region::{RegionOwner, TurnRead};
use dreamvm_core_word::{
    ATOM_OK, ATOM_TRUE, AtomTable, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUBTAG_MASK, RawWord,
};
use dreamvm_test_toolchain::OtpInstallation;

fn run_erl_eval(otp: &OtpInstallation, expr: &str) -> String {
    let erl = otp.executable("erl").expect("erl executable");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .args(["-noshell", "-eval", expr])
        .output()
        .expect("run erl");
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
            let mut cenv = CoreBifEnv {
                ctx,
                self_pid: RawWord::NIL,
                atoms,
                ets,
                bad_culprit: RawWord::NIL,
            };
            let ret = CoreInetBifRegistry::call(slot, &mut cenv, &branded);
            if ret.is_cold_outcome() {
                (true, RawWord::NIL)
            } else {
                (false, ret.into_result().unwrap().raw())
            }
        })
        .unwrap();
    res
}

fn read_charlist(heap: &RegionOwner, w: RawWord) -> String {
    let mut cur = w;
    let mut bytes = Vec::new();
    while cur.0 != RawWord::NIL.0 {
        let idx = cur.ptr_index();
        let hd = heap.young[idx];
        let tl = heap.young[idx + 1];
        bytes.push(hd.as_small().unwrap() as u8);
        cur = tl;
    }
    String::from_utf8(bytes).unwrap()
}

#[test]
fn core_inet_loopback_tcp_udp_and_otp29_parity() {
    let otp = OtpInstallation::discover().expect("discover OTP installation");
    otp.require_pinned_version().expect("pinned OTP 29.0.5");

    // 1. Differential probe against real OTP 29.0.5 `socket` & `net` modules.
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
            |_| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::atom(atoms.intern("tcp")),
                    RawWord::NIL,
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
            |ctx| {
                let spec = ctx
                    .tuple2(
                        ctx.brand_raw(RawWord::atom(atoms.intern("tcp"))),
                        ctx.brand_raw(RawWord::atom(atoms.intern("nodelay"))),
                    )
                    .raw();
                vec![
                    l_sock,
                    RawWord::small(0),
                    RawWord::small(0),
                    spec,
                    RawWord::atom(ATOM_TRUE),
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
            |ctx| {
                let spec = ctx
                    .tuple2(
                        ctx.brand_raw(RawWord::atom(atoms.intern("tcp"))),
                        ctx.brand_raw(RawWord::atom(atoms.intern("nodelay"))),
                    )
                    .raw();
                vec![
                    l_sock,
                    RawWord::small(0),
                    RawWord::small(0),
                    spec,
                    RawWord::NIL,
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
        let port = owner.young[map_w.ptr_index() + 4].as_small().unwrap();
        assert!(port > 0);

        // connect + accept
        let (_, c_open) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_open",
            4,
            |_| {
                vec![
                    RawWord::atom(atoms.intern("inet")),
                    RawWord::atom(atoms.intern("stream")),
                    RawWord::atom(atoms.intern("tcp")),
                    RawWord::NIL,
                ]
            },
        );
        let c_sock = owner.young[c_open.ptr_index() + 2];

        let (c_cold, _) = call_inet(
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
                vec![c_sock, m, RawWord::atom(atoms.intern("nowait"))]
            },
        );
        if c_cold {
            assert_eq!(take_pending_trap_io().unwrap().op, CoreIoOp::Connect);
        }

        let mut acc_sock = RawWord::NIL;
        for _ in 0..50 {
            let (cold_a, r) = call_inet(
                &mut owner,
                &atoms,
                &ets,
                "prim_socket",
                "nif_accept",
                2,
                |_| vec![l_sock, RawWord::atom(atoms.intern("nowait"))],
            );
            if cold_a {
                let _ = take_pending_trap_io();
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            acc_sock = owner.young[r.ptr_index() + 2];
            break;
        }
        assert_ne!(acc_sock, RawWord::NIL);

        // Recv WouldBlock -> TrapIo
        let (cold_r, _) = call_inet(
            &mut owner,
            &atoms,
            &ets,
            "prim_socket",
            "nif_recv",
            4,
            |_| {
                vec![
                    acc_sock,
                    RawWord::small(16),
                    RawWord::NIL,
                    RawWord::atom(atoms.intern("nowait")),
                ]
            },
        );
        assert!(cold_r);
        let trap = take_pending_trap_io().unwrap();
        assert_eq!(trap.op, CoreIoOp::Recv);
        assert_eq!(trap.interest, CoreIoInterest::Read);

        // Send small (HeapBin) + big (RefcBin) via gen_tcp:send fast path and read back
        let (_, sr1) = call_inet(&mut owner, &atoms, &ets, "gen_tcp", "send", 2, |ctx| {
            let d = alloc_binary_raw(&mut ctx.heap, b"hi");
            vec![c_sock, d]
        });
        assert_eq!(sr1, RawWord::atom(ATOM_OK));
        let mut r1 = RawWord::NIL;
        for _ in 0..50 {
            let (c, rr) = call_inet(&mut owner, &atoms, &ets, "gen_tcp", "recv", 2, |_| {
                vec![acc_sock, RawWord::small(2)]
            });
            if c {
                let _ = take_pending_trap_io();
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            r1 = owner.young[rr.ptr_index() + 2];
            break;
        }
        assert_eq!(
            owner.young[r1.ptr_index()].0 & HDR_SUBTAG_MASK,
            HDR_HEAP_BIN
        );

        let big = vec![b'x'; 160];
        let (_, sr2) = call_inet(&mut owner, &atoms, &ets, "gen_tcp", "send", 2, |ctx| {
            let d = alloc_binary_raw(&mut ctx.heap, &big);
            vec![c_sock, d]
        });
        assert_eq!(sr2, RawWord::atom(ATOM_OK));
        let mut r2 = RawWord::NIL;
        for _ in 0..50 {
            let (c, rr) = call_inet(&mut owner, &atoms, &ets, "gen_tcp", "recv", 2, |_| {
                vec![acc_sock, RawWord::small(160)]
            });
            if c {
                let _ = take_pending_trap_io();
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            r2 = owner.young[rr.ptr_index() + 2];
            break;
        }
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
