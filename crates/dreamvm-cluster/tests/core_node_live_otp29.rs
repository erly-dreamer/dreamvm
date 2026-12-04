//! Live TCP socket 2-node cluster & real the pinned OTP `erl` differential tests for `CoreDreamNode`.

use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_cluster::core_dist::{CoreDistPeer, CoreMonitorTarget};
use dreamvm_cluster::{
    CoreDistributionRuntime, CoreDreamNode, CoreMonitorNodesOpts, CoreNodeTypeOpt, EpmdLease,
    EpmdStrategy, NodeVisibility,
};
use dreamvm_core_actor::kernel::{
    PidSlotDirectory, alloc_local_ref_on_owner, fold_signal_into_actor,
};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_heap::region::{RegionOwner, TurnRead, decode_header_layout};
use dreamvm_core_word::{
    AtomTable, BrandWord, HDR_BIG_INT, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_LOCAL_REF, HDR_REFC_BIN,
    HDR_SUBTAG_MASK, HeaderWord, NodeIdentityTable, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::NodeName;

struct NoopBody;

impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

fn make_actor(pid: RawWord) -> Actor {
    Actor::new_rust_async(pid, Box::new(NoopBody), 2048, 512)
}

fn drain_actor_signals(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> usize {
    let Some((sched, _, slot_idx)) = actor.hot.pid.as_pid() else {
        return 0;
    };
    let slot = dir.shards[sched as usize].slot_arc(slot_idx).unwrap();
    let mut drained = Vec::new_in(OriginAlloc::new());
    slot.drain_into(&mut drained);
    let count = drained.len();
    for sig in drained {
        let _ = fold_signal_into_actor(actor, sig, dir, wheel);
    }
    count
}

async fn recv_next_msg(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
    timeout: Duration,
) -> RawWord {
    let deadline = Instant::now() + timeout;
    loop {
        let _ = drain_actor_signals(actor, dir, wheel);
        let mut mh = actor.hot.msg_head;
        let mut sc = actor.hot.save_cursor;
        if let Some(msg) = actor.exec.mailbox.pop_front(&mut mh, &mut sc) {
            actor.hot.msg_head = mh;
            actor.hot.save_cursor = sc;
            return msg;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for actor mailbox message"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn pack_local_pid_id_serial(pid: RawWord) -> u64 {
    let (sched, gen_val, local_id) = pid.as_pid().expect("local pid");
    let serial = ((u32::from(sched) & 0x3FF) << 14) | (u32::from(gen_val) & 0x3FFF);
    (u64::from(serial) << 32) | u64::from(local_id)
}

fn read_tuple_elem<'a, 'turn>(
    read: &TurnRead<'a, 'turn>,
    tup: BrandWord<'turn>,
    one_based: usize,
) -> RawWord {
    read.tuple_element_1based(tup, one_based)
        .expect("tuple element")
        .raw()
}

fn read_atom_str(atoms: &AtomTable, word: RawWord) -> String {
    let id = word.as_atom().expect("atom word");
    atoms.resolve(id).expect("atom id")
}

fn alloc_u128_bigint(owner: &mut RegionOwner, val: u128) -> RawWord {
    let lo = val as u64;
    let hi = (val >> 64) as u64;
    let idx = owner.young_top;
    owner.young[idx] = RawWord::big_int_header(false, 2);
    owner.young[idx + 1] = RawWord(lo);
    owner.young[idx + 2] = RawWord(hi);
    owner.young_top = idx + 3;
    RawWord::direct(TAG_BOXED, SPACE_YOUNG, idx)
}

fn read_u128_bigint(read: &TurnRead<'_, '_>, word: RawWord) -> u128 {
    assert_eq!(word.tag(), TAG_BOXED);
    let tail = read.space_slice(word.0);
    let idx = word.ptr_index();
    let hdr = tail.get(idx).expect("bigint hdr").0;
    assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_BIG_INT);
    assert!(!RawWord::big_int_is_negative(hdr));
    assert_eq!(RawWord::header_payload(hdr), 2);
    let lo = tail.get(idx + 1).expect("lo").0;
    let hi = tail.get(idx + 2).expect("hi").0;
    (u128::from(hi) << 64) | u128::from(lo)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn core_node_to_core_node_live_tcp_cluster_roundtrip() {
    let epmd = EpmdLease::start(
        EpmdStrategy::Private,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start embedded EPMD");

    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let nodes_a = Arc::new(NodeIdentityTable::new());
    let dir_a = PidSlotDirectory::new(
        2,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );

    let atoms_b = Arc::new(AtomTable::with_bootstrap());
    let nodes_b = Arc::new(NodeIdentityTable::new());
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let name_a = NodeName::parse("core_a@127.0.0.1").unwrap();
    let name_b = NodeName::parse("core_b@127.0.0.1").unwrap();

    let node_a = CoreDreamNode::start(
        name_a.clone(),
        "cluster_secret",
        Arc::clone(&atoms_a),
        Arc::clone(&nodes_a),
        Arc::clone(&dir_a),
    )
    .expect("start node A")
    .with_epmd(epmd.address());
    let node_b = CoreDreamNode::start(
        name_b.clone(),
        "cluster_secret",
        Arc::clone(&atoms_b),
        Arc::clone(&nodes_b),
        Arc::clone(&dir_b),
    )
    .expect("start node B")
    .with_epmd(epmd.address());

    let rt_a = CoreDistributionRuntime::start_with_epmd(
        node_a,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        None,
    )
    .await
    .expect("start runtime A");
    let rt_b = CoreDistributionRuntime::start_with_epmd(
        node_b,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        None,
    )
    .await
    .expect("start runtime B");

    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let (_, pid_b2, _) = dir_b.reserve_pid_on(1);
    let mut actor_a = make_actor(pid_a);
    let mut actor_b = make_actor(pid_b);
    let mut wheel_a = LocalTimerWheel::new(1);
    let mut wheel_b = LocalTimerWheel::new(1);

    let echo_b_atom = atoms_b.intern("echo");
    assert!(dir_b.register_name(echo_b_atom, pid_b));

    // Subscribe to `net_kernel:monitor_nodes/1` AND `net_kernel:monitor_nodes/2` (proplist + reason).
    assert!(
        rt_a.node()
            .monitor_nodes(pid_a, true, CoreMonitorNodesOpts::bare())
    );
    assert!(rt_a.node().monitor_nodes(
        pid_a,
        true,
        CoreMonitorNodesOpts::info_list(CoreNodeTypeOpt::All, true),
    ));

    assert!(
        rt_a.node()
            .connect_node(&name_b)
            .await
            .expect("connect A -> B")
    );
    assert_eq!(
        rt_a.node().nodes(NodeVisibility::Visible),
        vec![name_b.clone()]
    );
    assert_eq!(
        rt_a.node().nodes(NodeVisibility::Connected),
        vec![name_b.clone()]
    );
    assert!(rt_a.node().nodes(NodeVisibility::Hidden).is_empty());
    assert_eq!(
        rt_a.node().nodes(NodeVisibility::This),
        vec![name_a.clone()]
    );
    assert!(rt_a.node().nodes(NodeVisibility::Known).contains(&name_b));

    // Verify `{nodeup, Peer}` AND `{nodeup, Peer, [{node_type, visible}]}`.
    let up1 = recv_next_msg(&mut actor_a, &dir_a, &mut wheel_a, Duration::from_secs(2)).await;
    actor_a
        .exec
        .heap
        .with_turn_read(up1, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(2));
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                "nodeup"
            );
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 2)),
                name_b.as_str()
            );
        })
        .unwrap();
    let up2 = recv_next_msg(&mut actor_a, &dir_a, &mut wheel_a, Duration::from_secs(2)).await;
    actor_a
        .exec
        .heap
        .with_turn_read(up2, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(3));
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                "nodeup"
            );
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 2)),
                name_b.as_str()
            );
            let info_list = read.tuple_element_1based(w, 3).unwrap();
            let (head, _) = read.as_cons(info_list).unwrap();
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, head, 1)),
                "node_type"
            );
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, head, 2)),
                "visible"
            );
        })
        .unwrap();

    // Wait briefly until Node B's accept loop also admits A.
    let wait_b_deadline = Instant::now() + Duration::from_secs(2);
    while !rt_b.node().is_connected(&name_a) {
        assert!(Instant::now() < wait_b_deadline, "Node B did not admit A");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 1. Registered-name small immediate `{echo, 'core_b@127.0.0.1'} ! small_ping`.
    let echo_a_atom = atoms_a.intern("echo");
    let ping_atom = atoms_a.intern("small_ping");
    rt_a.node()
        .reg_send_detached(
            &name_b,
            pid_a,
            echo_a_atom,
            dreamvm_core_actor::kernel::DetachedTerm::immediate(RawWord::atom(ping_atom)),
            None,
        )
        .expect("send small immediate reg_send");
    let got_small = recv_next_msg(&mut actor_b, &dir_b, &mut wheel_b, Duration::from_secs(2)).await;
    assert_eq!(read_atom_str(&atoms_b, got_small), "small_ping");

    // 2. Registered-name `256 KiB` fragmented binary `{echo, 'core_b@127.0.0.1'} ! {big_bin, Bin}`.
    let big_bytes: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
    let mut owner_a = RegionOwner::with_capacity(1024, 256);
    let bin_w = owner_a.try_alloc_refc_bin(&big_bytes).unwrap();
    let tag_w = RawWord::atom(atoms_a.intern("big_bin"));
    let big_tup = owner_a.try_alloc_tuple2(tag_w, bin_w).unwrap();
    owner_a.with_turn_read(big_tup, |read, w| {
        rt_a.node()
            .reg_send(&name_b, pid_a, echo_a_atom, read, w.raw(), None)
            .expect("send 256 KiB fragmented reg_send");
    });

    let got_big = recv_next_msg(&mut actor_b, &dir_b, &mut wheel_b, Duration::from_secs(4)).await;
    actor_b
        .exec
        .heap
        .with_turn_read(got_big, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(2));
            assert_eq!(
                read_atom_str(&atoms_b, read_tuple_elem(read, w, 1)),
                "big_bin"
            );
            let bw = read_tuple_elem(read, w, 2);
            let tail = read.space_slice(bw.0);
            let idx = bw.ptr_index();
            let hdr = tail.get(idx).unwrap().0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_REFC_BIN);
            let len = RawWord::header_payload(hdr);
            assert_eq!(len, 256 * 1024);
            let bin_id = tail.get(idx + 1).unwrap().0 as u32;
            let slice = read.bins().get_slice(bin_id, len).unwrap();
            assert_eq!(slice, &big_bytes[..]);
        })
        .unwrap();

    // 3. Cross-node `monitor(process, RemotePid)` -> remote exit -> exact 5-tuple `'DOWN'`.
    let peer_b_slot = rt_a.node().peer_handle(&name_b).unwrap().peer_slot();
    let b2_id_serial = pack_local_pid_id_serial(pid_b2);
    let mon_ref_id = CoreDistPeer::alloc_monitor_ref_id();
    rt_a.node()
        .monitor_p(
            &name_b,
            pid_a,
            CoreMonitorTarget::Pid {
                node_slot: peer_b_slot,
                packed_id_serial: b2_id_serial,
            },
            mon_ref_id,
            None,
        )
        .expect("send DOP_MONITOR_P");

    // Causal fence: wait for Node B's peer task to ingest DOP_MONITOR_P before exiting `pid_b2`.
    tokio::time::sleep(Duration::from_millis(60)).await;
    let boom_atom = atoms_b.intern("remote_boom");
    rt_b.node().notify_local_process_exit(
        pid_b2,
        dreamvm_core_actor::kernel::DetachedTerm::immediate(RawWord::atom(boom_atom)),
        None,
    );

    let down_msg = recv_next_msg(&mut actor_a, &dir_a, &mut wheel_a, Duration::from_secs(2)).await;
    actor_a
        .exec
        .heap
        .with_turn_read(down_msg, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(5));
            assert_eq!(read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)), "DOWN");
            let ref_w = read_tuple_elem(read, w, 2);
            assert_eq!(ref_w.tag(), TAG_BOXED);
            let ref_tail = read.space_slice(ref_w.0);
            let ridx = ref_w.ptr_index();
            assert_eq!(
                ref_tail.get(ridx).unwrap().0 & HDR_SUBTAG_MASK,
                HDR_LOCAL_REF
            );
            assert_eq!(ref_tail.get(ridx + 1).unwrap().0, mon_ref_id);
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 3)),
                "process"
            );
            let obj_w = read_tuple_elem(read, w, 4);
            let obj_tail = read.space_slice(obj_w.0);
            assert_eq!(
                obj_tail.get(obj_w.ptr_index()).unwrap().0 & HDR_SUBTAG_MASK,
                HDR_EXTERNAL_ID
            );
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 5)),
                "remote_boom"
            );
        })
        .unwrap();

    // 4. `erlang:monitor_node/2` + peer shutdown -> `{nodedown, Peer}` + `{nodedown, Peer, InfoList}`.
    assert!(rt_a.node().monitor_node(pid_a, &name_b, true));
    rt_b.finish_shutdown().await;

    let mut seen_bare_down = false;
    let mut seen_info_down = false;
    let mut bare_down_count = 0usize;
    for _ in 0..3 {
        let msg = recv_next_msg(&mut actor_a, &dir_a, &mut wheel_a, Duration::from_secs(2)).await;
        actor_a
            .exec
            .heap
            .with_turn_read(msg, |read, w| match read.tuple_arity(w) {
                Some(2) => {
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                        "nodedown"
                    );
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 2)),
                        name_b.as_str()
                    );
                    seen_bare_down = true;
                    bare_down_count += 1;
                }
                Some(3) => {
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                        "nodedown"
                    );
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 2)),
                        name_b.as_str()
                    );
                    let mut cur = read.tuple_element_1based(w, 3).unwrap();
                    let mut keys = Vec::new();
                    while let Some((pair, tail)) = read.as_cons(cur) {
                        let k = read_atom_str(&atoms_a, read_tuple_elem(read, pair, 1));
                        let v = read_atom_str(&atoms_a, read_tuple_elem(read, pair, 2));
                        keys.push((k, v));
                        cur = tail;
                    }
                    assert!(keys.iter().any(|(k, v)| k == "node_type" && v == "visible"));
                    assert!(
                        keys.iter()
                            .any(|(k, v)| k == "nodedown_reason" && v == "connection_closed")
                    );
                    seen_info_down = true;
                }
                other => panic!("unexpected nodedown tuple arity: {other:?}"),
            })
            .unwrap();
    }
    assert!(seen_bare_down && bare_down_count == 2);
    assert!(seen_info_down);

    // Clean teardown.
    drop(actor_a);
    drop(actor_b);
    drop(owner_a);
    rt_a.finish_shutdown().await;
    epmd.shutdown().await;
}

struct ErlChildGuard {
    child: Child,
}

impl Drop for ErlChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn core_node_live_otp29_erl_bidirectional_echo_and_monitor_down() {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => {
            otp.require_canonical_beam()
                .expect("discovered erl must be canonical BEAM");
            otp
        }
        Err(err) if err.is_absent() => {
            eprintln!("skipping the pinned OTP live distribution test: {err}");
            return;
        }
        Err(err) => panic!("invalid OTP installation: {err}"),
    };
    let erl_bin = otp.executable("erl").expect("erl executable");

    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start embedded EPMD");
    let epmd_port = epmd.address().port();
    let cookie = "dream_otp29_ce8_cookie";
    let sname = format!("otp_ce8_{}", std::process::id());

    let eval_code = r#"
        EchoLoop = fun Loop() ->
            receive
                {echo, FromPid, Term} ->
                    FromPid ! {echo_reply, node(), self(), make_ref(), Term},
                    Loop();
                {spawn_target, FromPid} ->
                    Target = spawn(fun() ->
                        receive
                            {die, Reason} -> exit(Reason)
                        end
                    end),
                    FromPid ! {target_spawned, Target},
                    Loop();
                {kill_target, Target, Reason} ->
                    Target ! {die, Reason},
                    Loop();
                {monitor_dream, DreamPid, ReplyTo} ->
                    MonRef = erlang:monitor(process, DreamPid),
                    ReplyTo ! {erl_mon_started, MonRef},
                    receive
                        {'DOWN', MonRef, process, DreamPid, Reason} ->
                            ReplyTo ! {erl_observed_down, Reason}
                    end,
                    Loop();
                stop ->
                    ok
            end
        end,
        register(echo, spawn(EchoLoop)),
        io:format("READY ~s~n", [node()]),
        timer:sleep(20000).
    "#;

    let mut child = Command::new(erl_bin)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .env("ERL_EPMD_PORT", epmd_port.to_string())
        .env("ERL_EPMD_ADDRESS", "127.0.0.1")
        .args([
            "-sname",
            &sname,
            "-setcookie",
            cookie,
            "-noinput",
            "-noshell",
            "-eval",
            eval_code,
        ])
        .spawn()
        .expect("spawn erl -sname");

    let stdout = child.stdout.take().expect("piped erl stdout");
    let _guard = ErlChildGuard { child };
    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<String>(1);
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("READY ") {
                let _ = ready_tx.send(rest.trim().to_owned());
                break;
            }
        }
    });

    let otp_node_str = tokio::task::spawn_blocking(move || {
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("The pinned OTP erl node did not become ready")
    })
    .await
    .expect("join ready wait");
    let otp_node_name = NodeName::parse(&otp_node_str).expect("valid OTP node name");
    let (_, host_part) = otp_node_str.split_once('@').expect("sname@host");

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let nodes = Arc::new(NodeIdentityTable::new());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let dream_name = NodeName::parse(&format!("dream_ce8_{}@{host_part}", std::process::id()))
        .expect("valid dream node name");

    let dream_node = CoreDreamNode::start(
        dream_name.clone(),
        cookie,
        Arc::clone(&atoms),
        Arc::clone(&nodes),
        Arc::clone(&dir),
    )
    .expect("start CoreDreamNode")
    .with_epmd(epmd.address());
    dream_node
        .listen(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
        .await
        .expect("listen");
    let rt = CoreDistributionRuntime::start(dream_node, None).expect("start runtime");

    assert!(
        rt.node()
            .connect_node(&otp_node_name)
            .await
            .expect("connect CoreDreamNode -> the pinned OTP erl")
    );
    assert!(rt.node().is_connected(&otp_node_name));
    assert!(
        rt.node()
            .nodes(NodeVisibility::Visible)
            .contains(&otp_node_name)
    );
    assert_eq!(
        rt.node().nodes_list(&[
            NodeVisibility::This,
            NodeVisibility::Visible,
            NodeVisibility::This
        ]),
        vec![otp_node_name.clone(), dream_name.clone()]
    );
    assert!(rt.node().nodes(NodeVisibility::Known).contains(&dream_name));

    let (_, pid_a, _) = dir.reserve_pid_on(0);
    let (_, pid_a2, _) = dir.reserve_pid_on(1);
    let mut actor_a = make_actor(pid_a);
    let mut wheel_a = LocalTimerWheel::new(1);

    // 1A. Bidirectional `{echo, SelfPid, Term}` roundtrip with map, tuple, binary, BigInt, Pid, Ref!
    let mut owner = RegionOwner::with_capacity(4096, 512);
    let big_val: u128 = 123_456_789_012_345_678_901_234_567_890;
    let bigint_w = alloc_u128_bigint(&mut owner, big_val);
    let bin_bytes =
        b"hello_otp29_zero_ast_wire_roundtrip_payload_0123456789_extended_refc_bin_bytes";
    let bin_w = owner.try_alloc_refc_bin(bin_bytes).unwrap();
    let local_ref_id = CoreDistPeer::alloc_monitor_ref_id();
    let local_ref_w = alloc_local_ref_on_owner(&mut owner, local_ref_id);
    let pair_tup = owner
        .try_alloc_tuple2(RawWord::atom(atoms.intern("pair")), RawWord::small(777))
        .unwrap();

    // Build flatmap `#{kind => ce8, val => bigint_w, bin => bin_w, ref => local_ref_w, sub => pair_tup}`.
    let mut pairs = [
        (atoms.intern("kind"), RawWord::atom(atoms.intern("ce8"))),
        (atoms.intern("val"), bigint_w),
        (atoms.intern("bin"), bin_w),
        (atoms.intern("ref"), local_ref_w),
        (atoms.intern("sub"), pair_tup),
    ];
    pairs.sort_by(|(a, _), (b, _)| RawWord::atom(*a).immediate_key_cmp(RawWord::atom(*b)));
    let key_words: Vec<RawWord> = pairs.iter().map(|(k, _)| RawWord::atom(*k)).collect();
    let kt_flags = dreamvm_core_heap::region::compute_flatmap_flags(&key_words);
    let kt_idx = owner.young_top;
    owner.young[kt_idx] = RawWord::tuple_header(key_words.len());
    for (i, kw) in key_words.iter().enumerate() {
        owner.young[kt_idx + 1 + i] = *kw;
    }
    owner.young_top = kt_idx + 1 + key_words.len();
    let kt_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, kt_idx);

    let fm_idx = owner.young_top;
    owner.young[fm_idx] = RawWord::flatmap_header(pairs.len(), kt_flags);
    owner.young[fm_idx + 1] = kt_w;
    for (i, (_, vw)) in pairs.iter().enumerate() {
        owner.young[fm_idx + 2 + i] = *vw;
    }
    owner.young_top = fm_idx + 2 + pairs.len();
    let map_w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, fm_idx);

    // `{echo, pid_a, map_w}`
    let echo_req_idx = owner.young_top;
    owner.young[echo_req_idx] = RawWord::tuple_header(3);
    owner.young[echo_req_idx + 1] = RawWord::atom(atoms.intern("echo"));
    owner.young[echo_req_idx + 2] = pid_a;
    owner.young[echo_req_idx + 3] = map_w;
    owner.young_top = echo_req_idx + 4;
    let echo_req_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, echo_req_idx);

    let echo_atom = atoms.intern("echo");
    owner.with_turn_read(echo_req_w, |read, w| {
        rt.node()
            .reg_send(&otp_node_name, pid_a, echo_atom, read, w.raw(), None)
            .expect("send {echo, SelfPid, Map} to erl");
    });

    let echo_reply = recv_next_msg(
        &mut actor_a,
        &dir,
        &mut wheel_a,
        Duration::from_millis(1200),
    )
    .await;
    actor_a
        .exec
        .heap
        .with_turn_read(echo_reply, |read, w| {
            // `{echo_reply, node(), self(), make_ref(), Term}`
            assert_eq!(read.tuple_arity(w), Some(5));
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 1)),
                "echo_reply"
            );
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 2)),
                otp_node_name.as_str()
            );
            let erl_pid_w = read_tuple_elem(read, w, 3);
            let erl_ref_w = read_tuple_elem(read, w, 4);
            assert_eq!(
                read.space_slice(erl_pid_w.0)
                    .get(erl_pid_w.ptr_index())
                    .unwrap()
                    .0
                    & HDR_SUBTAG_MASK,
                HDR_EXTERNAL_ID
            );
            assert_eq!(
                read.space_slice(erl_ref_w.0)
                    .get(erl_ref_w.ptr_index())
                    .unwrap()
                    .0
                    & HDR_SUBTAG_MASK,
                HDR_EXTERNAL_ID
            );

            let ret_map = read.tuple_element_1based(w, 5).unwrap().raw();
            let tail = read.space_slice(ret_map.0);
            let m_hdr = tail.get(ret_map.ptr_index()).unwrap().0;
            assert_eq!(m_hdr & HDR_SUBTAG_MASK, HDR_FLATMAP);
            assert_eq!(RawWord::header_payload(m_hdr), 5);
            let keys_w = *tail.get(ret_map.ptr_index() + 1).unwrap();
            let k_tail = read.space_slice(keys_w.0);
            let k_slice = &k_tail[keys_w.ptr_index() + 1..keys_w.ptr_index() + 6];
            // The echo path may return map keys in any order, so compare the
            // normalized key set before matching each value by name.
            let mut keys: Vec<String> = k_slice
                .iter()
                .map(|kw| read_atom_str(&atoms, *kw))
                .collect();
            keys.sort();
            assert_eq!(keys, ["bin", "kind", "ref", "sub", "val"]);
            for (idx, kw) in k_slice.iter().enumerate() {
                let val_w = *tail.get(ret_map.ptr_index() + 2 + idx).unwrap();
                match read_atom_str(&atoms, *kw).as_str() {
                    "kind" => assert_eq!(read_atom_str(&atoms, val_w), "ce8"),
                    "val" => assert_eq!(read_u128_bigint(read, val_w), big_val),
                    "bin" => {
                        let btail = read.space_slice(val_w.0);
                        let bidx = val_w.ptr_index();
                        let bhdr = btail.get(bidx).unwrap().0;
                        let layout = decode_header_layout(bhdr).unwrap();
                        assert!(layout.marks_refc_bin);
                        let blen = RawWord::header_payload(bhdr);
                        let bid = btail.get(bidx + 1).unwrap().0 as u32;
                        assert_eq!(read.bins().get_slice(bid, blen).unwrap(), bin_bytes);
                    }
                    "ref" => {
                        let rtail = read.space_slice(val_w.0);
                        let ridx = val_w.ptr_index();
                        assert_eq!(rtail.get(ridx).unwrap().0 & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
                        assert_eq!(rtail.get(ridx + 1).unwrap().0, local_ref_id);
                    }
                    "sub" => {
                        let val_bw = BrandWord::from_raw_unchecked_brand(val_w);
                        assert_eq!(read.tuple_arity(val_bw), Some(2));
                        assert_eq!(
                            read_atom_str(&atoms, read_tuple_elem(read, val_bw, 1)),
                            "pair"
                        );
                        assert_eq!(read_tuple_elem(read, val_bw, 2).as_small(), Some(777));
                    }
                    other => panic!("unexpected map key {other}"),
                }
            }
        })
        .unwrap();

    // 1B. Three messages repeating the same atoms: the DIST_HEADER (68) atom-cache
    // eligibility path in both directions. Payload fidelity is asserted here; the
    // wire encoding choice itself is not observed by this fixture.
    let cached_atoms = [
        atoms.intern("dist_cache_alpha_key"),
        atoms.intern("dist_cache_beta_key"),
        atoms.intern("dist_cache_gamma_key"),
        atoms.intern("dist_cache_delta_key"),
    ];
    for seq in 1..=3_i64 {
        let tup_idx = owner.young_top;
        owner.young[tup_idx] = RawWord::tuple_header(5);
        owner.young[tup_idx + 1] = RawWord::atom(cached_atoms[0]);
        owner.young[tup_idx + 2] = RawWord::atom(cached_atoms[1]);
        owner.young[tup_idx + 3] = RawWord::atom(cached_atoms[2]);
        owner.young[tup_idx + 4] = RawWord::atom(cached_atoms[3]);
        owner.young[tup_idx + 5] = RawWord::small(seq);
        let probe_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, tup_idx);
        owner.young[tup_idx + 6] = RawWord::tuple_header(3);
        owner.young[tup_idx + 7] = RawWord::atom(echo_atom);
        owner.young[tup_idx + 8] = pid_a;
        owner.young[tup_idx + 9] = probe_tup;
        owner.young_top = tup_idx + 10;
        let req_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, tup_idx + 6);

        owner.with_turn_read(req_w, |read, w| {
            rt.node()
                .reg_send(&otp_node_name, pid_a, echo_atom, read, w.raw(), None)
                .expect("send repeated atom-cache message");
        });
        let cache_reply = recv_next_msg(
            &mut actor_a,
            &dir,
            &mut wheel_a,
            Duration::from_millis(1200),
        )
        .await;
        actor_a
            .exec
            .heap
            .with_turn_read(cache_reply, |read, w| {
                assert_eq!(read.tuple_arity(w), Some(5));
                let echoed = read.tuple_element_1based(w, 5).unwrap();
                assert_eq!(read.tuple_arity(echoed), Some(5));
                assert_eq!(
                    read_atom_str(&atoms, read_tuple_elem(read, echoed, 1)),
                    "dist_cache_alpha_key"
                );
                assert_eq!(
                    read_atom_str(&atoms, read_tuple_elem(read, echoed, 2)),
                    "dist_cache_beta_key"
                );
                assert_eq!(
                    read_atom_str(&atoms, read_tuple_elem(read, echoed, 3)),
                    "dist_cache_gamma_key"
                );
                assert_eq!(
                    read_atom_str(&atoms, read_tuple_elem(read, echoed, 4)),
                    "dist_cache_delta_key"
                );
                assert_eq!(read_tuple_elem(read, echoed, 5).as_small(), Some(seq));
            })
            .unwrap();
    }

    // 1C. 256 KiB binary payload roundtrip with C-BEAM `erl`, verified after a real
    // Minor GC on the receiving actor. The fixture never inspects negotiated flags
    // or wire frames, so any fragmentation carrying the payload is unobserved.
    let frag_payload: Vec<u8> = (0usize..(256 * 1024))
        .map(|i| ((i.wrapping_mul(37).wrapping_add(11)) & 0xFF) as u8)
        .collect();
    let frag_bin_w = owner.try_alloc_refc_bin(&frag_payload).unwrap();
    let frag_req_idx = owner.young_top;
    owner.young[frag_req_idx] = RawWord::tuple_header(3);
    owner.young[frag_req_idx + 1] = RawWord::atom(echo_atom);
    owner.young[frag_req_idx + 2] = pid_a;
    owner.young[frag_req_idx + 3] = frag_bin_w;
    owner.young_top = frag_req_idx + 4;
    let frag_req_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, frag_req_idx);
    owner.with_turn_read(frag_req_w, |read, w| {
        rt.node()
            .reg_send(&otp_node_name, pid_a, echo_atom, read, w.raw(), None)
            .expect("send 256 KiB fragmented binary to erl");
    });

    let mut frag_reply = recv_next_msg(
        &mut actor_a,
        &dir,
        &mut wheel_a,
        Duration::from_millis(2500),
    )
    .await;
    // Survive a real Minor GC on `actor_a` before verifying the reassembled 256 KiB binary!
    let _ = actor_a
        .exec
        .heap
        .collect_minor(core::slice::from_mut(&mut frag_reply), None);
    actor_a
        .exec
        .heap
        .with_turn_read(frag_reply, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(5));
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 1)),
                "echo_reply"
            );
            let ret_bin = read_tuple_elem(read, w, 5);
            let btail = read.space_slice(ret_bin.0);
            let bidx = ret_bin.ptr_index();
            let bhdr = btail.get(bidx).unwrap().0;
            assert_eq!(bhdr & HDR_SUBTAG_MASK, HDR_REFC_BIN);
            let blen = RawWord::header_payload(bhdr);
            assert_eq!(blen, 256 * 1024);
            let bid = btail.get(bidx + 1).unwrap().0 as u32;
            assert_eq!(read.bins().get_slice(bid, blen).unwrap(), &frag_payload[..]);
        })
        .unwrap();

    // 2A. Cross-node `monitor(process, ErlTarget)` -> `erl` exits -> DREAM receives `'DOWN'`.
    let spawn_req = owner
        .try_alloc_tuple2(RawWord::atom(atoms.intern("spawn_target")), pid_a)
        .unwrap();
    owner.with_turn_read(spawn_req, |read, w| {
        rt.node()
            .reg_send(&otp_node_name, pid_a, echo_atom, read, w.raw(), None)
            .expect("send spawn_target");
    });

    let spawned_msg = recv_next_msg(
        &mut actor_a,
        &dir,
        &mut wheel_a,
        Duration::from_millis(1200),
    )
    .await;
    let (erl_slot, erl_id_serial) = actor_a
        .exec
        .heap
        .with_turn_read(spawned_msg, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(2));
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 1)),
                "target_spawned"
            );
            let target_w = read_tuple_elem(read, w, 2);
            let tail = read.space_slice(target_w.0);
            let idx = target_w.ptr_index();
            let hdr = tail.get(idx).unwrap().0;
            let id_serial = tail.get(idx + 1).unwrap().0;
            let slot = dreamvm_core_word::NodeSlot(RawWord::header_payload(hdr) as u32);
            (slot, id_serial)
        })
        .unwrap();

    let mon_ref_a = CoreDistPeer::alloc_monitor_ref_id();
    rt.node()
        .monitor_p(
            &otp_node_name,
            pid_a,
            CoreMonitorTarget::Pid {
                node_slot: erl_slot,
                packed_id_serial: erl_id_serial,
            },
            mon_ref_a,
            None,
        )
        .expect("monitor ErlTarget");

    // Ask `erl` to terminate `ErlTarget` with `custom_erl_down`. The monitor request
    // above and this message share the peer's wire FIFO, so `erl` always processes
    // the monitor before the target can die; no timing hedge is needed.
    let mut kill_slab = dreamvm_core_heap::etf_wire::DetachedEtfSlab::new();
    let pid_idx = kill_slab.words.len();
    kill_slab.words.push(RawWord(
        HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(erl_slot.0),
        )
        .0,
    ));
    kill_slab.words.push(RawWord(erl_id_serial));
    let target_word_in_slab =
        RawWord::direct(TAG_BOXED, dreamvm_core_word::SPACE_DETACHED, pid_idx);
    let kt_idx = kill_slab.words.len();
    kill_slab.words.push(RawWord::tuple_header(3));
    kill_slab
        .words
        .push(RawWord::atom(atoms.intern("kill_target")));
    kill_slab.words.push(target_word_in_slab);
    kill_slab
        .words
        .push(RawWord::atom(atoms.intern("custom_erl_down")));
    let kill_tup_w = RawWord::direct(TAG_TUPLE, dreamvm_core_word::SPACE_DETACHED, kt_idx);
    rt.node()
        .reg_send(
            &otp_node_name,
            pid_a,
            echo_atom,
            &kill_slab.as_turn_read(),
            kill_tup_w,
            None,
        )
        .expect("send kill_target");

    let erl_down_msg = recv_next_msg(
        &mut actor_a,
        &dir,
        &mut wheel_a,
        Duration::from_millis(1200),
    )
    .await;
    actor_a
        .exec
        .heap
        .with_turn_read(erl_down_msg, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(5));
            assert_eq!(read_atom_str(&atoms, read_tuple_elem(read, w, 1)), "DOWN");
            let r_w = read_tuple_elem(read, w, 2);
            let r_tail = read.space_slice(r_w.0);
            assert_eq!(r_tail.get(r_w.ptr_index() + 1).unwrap().0, mon_ref_a);
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 3)),
                "process"
            );
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 5)),
                "custom_erl_down"
            );
        })
        .unwrap();

    // 2B. Reverse direction: `erl` calls `erlang:monitor(process, CorePid)` -> `CoreDreamNode` exits -> `erl` receives `'DOWN'`.
    let mon_dream_idx = owner.young_top;
    owner.young[mon_dream_idx] = RawWord::tuple_header(3);
    owner.young[mon_dream_idx + 1] = RawWord::atom(atoms.intern("monitor_dream"));
    owner.young[mon_dream_idx + 2] = pid_a2;
    owner.young[mon_dream_idx + 3] = pid_a;
    owner.young_top = mon_dream_idx + 4;
    let mon_dream_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, mon_dream_idx);

    owner.with_turn_read(mon_dream_w, |read, w| {
        rt.node()
            .reg_send(&otp_node_name, pid_a, echo_atom, read, w.raw(), None)
            .expect("send monitor_dream");
    });
    let mon_started = recv_next_msg(
        &mut actor_a,
        &dir,
        &mut wheel_a,
        Duration::from_millis(1200),
    )
    .await;
    actor_a
        .exec
        .heap
        .with_turn_read(mon_started, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(2));
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 1)),
                "erl_mon_started"
            );
        })
        .unwrap();

    rt.node().notify_local_process_exit(
        pid_a2,
        dreamvm_core_actor::kernel::DetachedTerm::immediate(RawWord::atom(
            atoms.intern("dream_stopped"),
        )),
        None,
    );

    let erl_observed = recv_next_msg(
        &mut actor_a,
        &dir,
        &mut wheel_a,
        Duration::from_millis(1200),
    )
    .await;
    actor_a
        .exec
        .heap
        .with_turn_read(erl_observed, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(2));
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 1)),
                "erl_observed_down"
            );
            assert_eq!(
                read_atom_str(&atoms, read_tuple_elem(read, w, 2)),
                "dream_stopped"
            );
        })
        .unwrap();

    // Ask `erl` to exit; the `ErlChildGuard` enforces child teardown either way.
    let _ = rt.node().reg_send_detached(
        &otp_node_name,
        pid_a,
        echo_atom,
        dreamvm_core_actor::kernel::DetachedTerm::immediate(RawWord::atom(atoms.intern("stop"))),
        None,
    );
    drop(actor_a);
    drop(owner);
    rt.finish_shutdown().await;
    epmd.shutdown().await;
}

#[cfg(feature = "tls")]
const TEST_TLS_CA_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIBkzCCATmgAwIBAgIUVm8CIjjRZENYlk/1cirwb2v4JT0wCgYIKoZIzj0EAwIw
FjEUMBIGA1UEAwwLRHJlYW1UZXN0Q0EwIBcNMjYxMTE5MDIwMjE2WhgPMjA1MTA3
MTEwMjAyMTZaMBYxFDASBgNVBAMMC0RyZWFtVGVzdENBMFkwEwYHKoZIzj0CAQYI
KoZIzj0DAQcDQgAEINHfbeD6B/ueBkbztD8tEZYWbfDuqrKaSvVZeMNrIC5IWpjl
/DRtvLxO4a01ssR3jREt7/pbFG2mwY6G+Zw5XqNjMGEwHQYDVR0OBBYEFPmzPV+O
8wYDzojTLWVqZqgvh8L7MB8GA1UdIwQYMBaAFPmzPV+O8wYDzojTLWVqZqgvh8L7
MA8GA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgEGMAoGCCqGSM49BAMCA0gA
MEUCIQDFmehISq4LzlmTiSLJSX1cG+WqBu/L8rm5mDC7EmkvOQIgTUapIUi3ePvO
vQ6zqLk1h2qbW2uiqMhzXNwUJsHG6yY=
-----END CERTIFICATE-----
";

#[cfg(feature = "tls")]
const TEST_TLS_CERT_PEM: &str = "\
-----BEGIN CERTIFICATE-----
MIIByjCCAXGgAwIBAgIUA97UHK0gQ0+qLcj9dXJvXBJlCSowCgYIKoZIzj0EAwIw
FjEUMBIGA1UEAwwLRHJlYW1UZXN0Q0EwIBcNMjYxMTE5MDIwMjE2WhgPMjA1MTA3
MTEwMjAyMTZaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEGCCqG
SM49AwEHA0IABKuh1MbHFhmnaHXID6be/87XiC6chGphnB/GijNmCP6yHiJ5Kkm4
CnF4JbOo4TnqvWMsgUIJ/oX3XgrIoivn1DKjgZwwgZkwDAYDVR0TAQH/BAIwADAO
BgNVHQ8BAf8EBAMCBaAwHQYDVR0lBBYwFAYIKwYBBQUHAwEGCCsGAQUFBwMCMBoG
A1UdEQQTMBGCCWxvY2FsaG9zdIcEfwAAATAdBgNVHQ4EFgQU04wR6X35IvsNtdyR
jF5jcDZU3KIwHwYDVR0jBBgwFoAU+bM9X47zBgPOiNMtZWpmqC+HwvswCgYIKoZI
zj0EAwIDRwAwRAIgMXPIoLWcHck1Elzp80KnPBiwQj6ZLp0mIGQAWS3JUvQCICng
034A3Opg9ygV+Th7MhBEtOplhzPgPHD8sTFzROgW
-----END CERTIFICATE-----
";

#[cfg(feature = "tls")]
const TEST_TLS_KEY_PEM: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg1eNTiZNnJt+k7ias
8GW66mDgslYJWnlmNKipo6QXgPGhRANCAASrodTGxxYZp2h1yA+m3v/O14gunIRq
YZwfxoozZgj+sh4ieSpJuApxeCWzqOE56r1jLIFCCf6F914KyKIr59Qy
-----END PRIVATE KEY-----
";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn core_node_simultaneous_connect_duplicate_monitor_nodes_and_backpressure() {
    use dreamvm_cluster::{CorePeerDirection, DistNodeError};
    use dreamvm_core_heap::term_cmp::map_get_general;

    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .expect("start embedded EPMD");

    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let nodes_a = Arc::new(NodeIdentityTable::new());
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );

    let atoms_b = Arc::new(AtomTable::with_bootstrap());
    let nodes_b = Arc::new(NodeIdentityTable::new());
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let name_a = NodeName::parse("sim_alpha@127.0.0.1").unwrap();
    let name_b = NodeName::parse("sim_beta@127.0.0.1").unwrap();

    let node_a = CoreDreamNode::start(
        name_a.clone(),
        "sim_cookie",
        Arc::clone(&atoms_a),
        Arc::clone(&nodes_a),
        Arc::clone(&dir_a),
    )
    .unwrap()
    .with_max_tx_queue_bytes(4096)
    .with_epmd(epmd.address());
    // Before EPMD registration, static creation defaults to `>= 4`.
    assert!(node_a.creation() >= 4);

    let node_b = CoreDreamNode::start(
        name_b.clone(),
        "sim_cookie",
        Arc::clone(&atoms_b),
        Arc::clone(&nodes_b),
        Arc::clone(&dir_b),
    )
    .unwrap()
    .with_epmd(epmd.address());

    node_a
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    node_b
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let node_a = Arc::new(node_a);
    let rt_a = CoreDistributionRuntime::start_arc(Arc::clone(&node_a), None).unwrap();
    // `sim_beta` listens but accepts only once its own dial has won, below.
    let node_b = Arc::new(node_b);

    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let mut actor_a = make_actor(pid_a);
    let mut wheel_a = LocalTimerWheel::new(1);

    // Subscribe TWICE with bare() and TWICE with info_map() (`net_kernel:monitor_nodes` semantics).
    let map_opts = CoreMonitorNodesOpts {
        node_type: CoreNodeTypeOpt::All,
        reason: true,
        conn_id: true,
        info_map: true,
    };
    assert!(
        rt_a.node()
            .monitor_nodes(pid_a, true, CoreMonitorNodesOpts::bare())
    );
    assert!(
        rt_a.node()
            .monitor_nodes(pid_a, true, CoreMonitorNodesOpts::bare())
    );
    assert!(rt_a.node().monitor_nodes(pid_a, true, map_opts));
    assert!(rt_a.node().monitor_nodes(pid_a, true, map_opts));
    // Unsubscribing an absent option set still returns `true` (`ok` in OTP).
    assert!(rt_a.node().monitor_nodes(
        pid_a,
        false,
        CoreMonitorNodesOpts::info_list(CoreNodeTypeOpt::Hidden, false)
    ));

    // Simultaneous connect: `sim_alpha < sim_beta`, so `sim_beta`'s Outbound (= `sim_alpha`'s
    // Inbound) wins. A race reaches the name tie-break only when both setups are in flight
    // together, so cross them deterministically: `sim_alpha` commits to its dial (the peer
    // becomes known) while `sim_beta` is not accepting, `sim_beta`'s own dial then completes,
    // and only afterwards does `sim_beta` accept `sim_alpha`'s setup. Whether that setup
    // reached `sim_alpha`'s pending-dial check before or after `sim_beta`'s inbound
    // handshake, it must yield to the greater-named node's connection (`nok`, or `alive`
    // refused).
    let dial_a = tokio::spawn({
        let node = Arc::clone(&node_a);
        let peer = name_b.clone();
        async move { node.connect_node(&peer).await }
    });
    let committed = tokio::time::Instant::now() + Duration::from_secs(10);
    while !node_a.nodes(NodeVisibility::Known).contains(&name_b) {
        assert!(
            tokio::time::Instant::now() < committed,
            "alpha never committed to its dial"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        node_b
            .connect_node(&name_a)
            .await
            .expect("beta connect_node")
    );
    let rt_b = CoreDistributionRuntime::start_arc(Arc::clone(&node_b), None).unwrap();
    assert!(
        dial_a
            .await
            .expect("alpha dial task")
            .expect("alpha connect_node")
    );

    assert_eq!(
        rt_a.node().peer_handle(&name_b).unwrap().direction(),
        CorePeerDirection::Inbound
    );
    assert_eq!(
        rt_b.node().peer_handle(&name_a).unwrap().direction(),
        CorePeerDirection::Outbound
    );

    // Verify exact 4 `nodeup` notifications (2 bare + 2 info_map) and canonical `FlatMap` lookup!
    let mut bare_ups = 0usize;
    let mut map_ups = 0usize;
    let nt_key = RawWord::atom(atoms_a.intern("node_type"));
    let cid_key = RawWord::atom(atoms_a.intern("connection_id"));
    for _ in 0..4 {
        let msg = recv_next_msg(
            &mut actor_a,
            &dir_a,
            &mut wheel_a,
            Duration::from_millis(800),
        )
        .await;
        actor_a
            .exec
            .heap
            .with_turn_read(msg, |read, w| match read.tuple_arity(w) {
                Some(2) => {
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                        "nodeup"
                    );
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 2)),
                        name_b.as_str(),
                        "bare nodeup must name the connected peer"
                    );
                    bare_ups += 1;
                }
                Some(3) => {
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                        "nodeup"
                    );
                    assert_eq!(
                        read_atom_str(&atoms_a, read_tuple_elem(read, w, 2)),
                        name_b.as_str(),
                        "map nodeup must name the connected peer"
                    );
                    let info_map = read.tuple_element_1based(w, 3).unwrap().raw();
                    let nt_val = map_get_general(read, None, info_map, nt_key, None)
                        .unwrap()
                        .expect("node_type in FlatMap");
                    assert_eq!(read_atom_str(&atoms_a, nt_val), "visible");
                    let cid_val = map_get_general(read, None, info_map, cid_key, None)
                        .unwrap()
                        .expect("connection_id in FlatMap");
                    let conn_id = rt_a
                        .node()
                        .peer_connection_id(&name_b)
                        .expect("peer connection recorded once connected");
                    assert_eq!(
                        cid_val.as_small(),
                        Some(i64::try_from(conn_id).expect("connection id fits i64")),
                        "nodeup connection_id must be the peer's recorded connection"
                    );
                    map_ups += 1;
                }
                other => panic!("unexpected nodeup arity {other:?}"),
            })
            .unwrap();
    }
    assert_eq!(bare_ups, 2);
    assert_eq!(map_ups, 2);

    // `send_to_pid` must reject a non-ExternalPid boxed term (e.g., `LocalRef`).
    let mut tmp_owner = RegionOwner::with_capacity(512, 64);
    let bogus_ref = alloc_local_ref_on_owner(&mut tmp_owner, 42);
    tmp_owner.with_turn_read(bogus_ref, |read, w| {
        let err = rt_a
            .node()
            .send_to_pid(&name_b, read, w.raw(), RawWord::small(1), None)
            .expect_err("LocalRef must not be accepted as ExternalPid");
        assert!(matches!(err, DistNodeError::CoreDist(_)));
    });

    // Synchronous `TxQueueFull` backpressure (`max_tx_queue_bytes = 4096`): burst pre-detached
    // `64 KiB` slabs synchronously so `pending_cmd_bytes` + `wire_tx_bytes` catch overflow!
    let big_64k = vec![0xABu8; 64 * 1024];
    let bin_64k = tmp_owner.try_alloc_refc_bin(&big_64k).unwrap();
    let echo_atom = atoms_a.intern("echo");
    let detached_64k = tmp_owner
        .with_turn_read(bin_64k, |read, w| {
            let mut bins = dreamvm_core_actor::kernel::ProcBinVec::new_in(OriginAlloc::new());
            let tail = read.space_slice(w.raw().0);
            let idx = w.raw().ptr_index();
            let hdr = tail.get(idx).unwrap().0;
            let bid = tail.get(idx + 1).unwrap().0 as u32;
            let slice = read
                .bins()
                .get_slice(bid, RawWord::header_payload(hdr))
                .unwrap();
            bins.push(Arc::new(dreamvm_core_heap::region::alloc_tracked_bin_box(
                slice,
            )));
            let mut words = dreamvm_core_heap::ProcWordVec::new_in(OriginAlloc::new());
            words.push(RawWord(hdr));
            words.push(RawWord(0));
            dreamvm_core_actor::kernel::DetachedTerm::Slab(
                dreamvm_core_actor::kernel::ProcessSlab {
                    words,
                    shared_bins: bins,
                    root: RawWord::direct(TAG_BOXED, dreamvm_core_word::SPACE_DETACHED, 0),
                    custody: dreamvm_core_actor::SlabCustody::default(),
                },
            )
        })
        .unwrap();
    let mut saw_tx_full = false;
    for _ in 0..128 {
        match rt_a
            .node()
            .reg_send_detached(&name_b, pid_a, echo_atom, detached_64k.clone(), None)
        {
            Ok(()) => {}
            Err(DistNodeError::TxQueueFull {
                peer,
                queued_bytes,
                max_bytes,
            }) => {
                assert_eq!(peer, name_b, "backpressure must name the congested peer");
                assert_eq!(
                    max_bytes, 4096,
                    "backpressure must report the configured byte watermark"
                );
                // Each burst message estimates far above the 4 KiB watermark,
                // so the byte budget (not the 4,096-slot command channel)
                // must be what refused the send.
                assert!(
                    queued_bytes >= max_bytes,
                    "byte-budget refusal must report queued {queued_bytes} >= max {max_bytes}"
                );
                saw_tx_full = true;
                break;
            }
            Err(other) => panic!("unexpected send error: {other:?}"),
        }
    }
    assert!(
        saw_tx_full,
        "expected synchronous TxQueueFull under 64 KiB burst"
    );

    // Unsubscribing `map_opts` ONCE removes BOTH `map_opts` subscriptions, leaving only the 2 bare ones!
    assert!(rt_a.node().monitor_nodes(pid_a, false, map_opts));
    assert!(rt_a.node().disconnect_node(&name_b).await.unwrap());

    for _ in 0..2 {
        let msg = recv_next_msg(
            &mut actor_a,
            &dir_a,
            &mut wheel_a,
            Duration::from_millis(800),
        )
        .await;
        actor_a
            .exec
            .heap
            .with_turn_read(msg, |read, w| {
                assert_eq!(read.tuple_arity(w), Some(2));
                assert_eq!(
                    read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                    "nodedown"
                );
            })
            .unwrap();
    }
    assert_eq!(drain_actor_signals(&mut actor_a, &dir_a, &mut wheel_a), 0);

    rt_b.finish_shutdown().await;
    rt_a.finish_shutdown().await;
    epmd.shutdown().await;
}

#[cfg(feature = "tls")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn core_node_mutual_tls_roundtrip() {
    use dreamvm_cluster::NodeTlsConfig;

    // Mutual-TLS (`Framing::Packet4`) two-node roundtrip!
    let tmp = tempfile::tempdir().expect("tempdir");
    let ca_path = tmp.path().join("ca.pem");
    let cert_path = tmp.path().join("cert.pem");
    let key_path = tmp.path().join("key.pem");
    std::fs::write(&ca_path, TEST_TLS_CA_PEM).unwrap();
    std::fs::write(&cert_path, TEST_TLS_CERT_PEM).unwrap();
    std::fs::write(&key_path, TEST_TLS_KEY_PEM).unwrap();
    let tls_cfg = NodeTlsConfig::mutual_auth(&cert_path, &key_path, &ca_path);

    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .unwrap();

    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let nodes_a = Arc::new(NodeIdentityTable::new());
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let atoms_b = Arc::new(AtomTable::with_bootstrap());
    let nodes_b = Arc::new(NodeIdentityTable::new());
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let tls_a = NodeName::parse("tls_alpha@localhost").unwrap();
    let tls_b = NodeName::parse("tls_beta@localhost").unwrap();

    let node_a = CoreDreamNode::start(
        tls_a.clone(),
        "tls_secret",
        Arc::clone(&atoms_a),
        Arc::clone(&nodes_a),
        Arc::clone(&dir_a),
    )
    .unwrap()
    .with_tls(tls_cfg.clone())
    .with_epmd(epmd.address());
    let node_b = CoreDreamNode::start(
        tls_b.clone(),
        "tls_secret",
        Arc::clone(&atoms_b),
        Arc::clone(&nodes_b),
        Arc::clone(&dir_b),
    )
    .unwrap()
    .with_tls(tls_cfg)
    .with_epmd(epmd.address());

    node_a
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    node_b
        .listen(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let rt_a = CoreDistributionRuntime::start(node_a, None).unwrap();
    let rt_b = CoreDistributionRuntime::start(node_b, None).unwrap();

    assert!(rt_a.node().connect_node(&tls_b).await.unwrap());
    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    assert!(dir_b.register_name(atoms_b.intern("tls_echo"), pid_b));
    let mut actor_b = make_actor(pid_b);
    let mut wheel_b = LocalTimerWheel::new(1);

    rt_a.node()
        .reg_send_detached(
            &tls_b,
            pid_a,
            atoms_a.intern("tls_echo"),
            dreamvm_core_actor::kernel::DetachedTerm::immediate(RawWord::atom(
                atoms_a.intern("tls_ok"),
            )),
            None,
        )
        .unwrap();
    let got_tls = recv_next_msg(
        &mut actor_b,
        &dir_b,
        &mut wheel_b,
        Duration::from_millis(800),
    )
    .await;
    assert_eq!(read_atom_str(&atoms_b, got_tls), "tls_ok");

    rt_b.finish_shutdown().await;
    rt_a.finish_shutdown().await;
    epmd.shutdown().await;
}

/// Plaintext two-node tick exercise: a peer that completes the handshake and
/// then sends nothing is brought down by the real silence `NetTickTimeout`
/// (`nodedown_reason => net_tick_timeout`), after at least one observable
/// `[0, 0, 0, 0]` heartbeat tick. Runs ungated so plaintext-only builds
/// (no `tls` feature) keep this coverage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn core_node_four_tick_silence_timeout() {
    use dreamvm_core_heap::term_cmp::map_get_general;
    use erly_dist::{DFlag, Framing, Handshake, HandshakeEvent, HandshakeIdentity, HandshakeRole};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let epmd = EpmdLease::start(
        EpmdStrategy::Embedded,
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    )
    .await
    .unwrap();

    let atoms_a = Arc::new(AtomTable::with_bootstrap());
    let nodes_a = Arc::new(NodeIdentityTable::new());
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );

    let silent_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let silent_port = silent_listener.local_addr().unwrap().port();
    let silent_name = NodeName::parse("silent_peer@127.0.0.1").unwrap();

    let silent_task = tokio::spawn(async move {
        let (mut sock, _) = silent_listener.accept().await.unwrap();
        let dflags = erly_dist::DFlags::default()
            .set(DFlag::Published)
            .set(DFlag::DistHdrAtomCache)
            .set(DFlag::Fragments);
        let id = HandshakeIdentity::new(
            NodeName::parse("silent_peer@127.0.0.1").unwrap(),
            4,
            HandshakeRole::Acceptor,
            dflags,
        );
        let mut hs = Handshake::accept(id, "tick_ck", Framing::Packet2);
        let mut buf = [0u8; 1024];
        'hs: loop {
            let n = sock.read(&mut buf).await.unwrap();
            assert!(n > 0);
            for ev in hs.feed_bytes(&buf[..n]) {
                match ev {
                    HandshakeEvent::WriteBytes(bytes) => sock.write_all(&bytes).await.unwrap(),
                    HandshakeEvent::HandshakeComplete { .. } => break 'hs,
                    _ => {}
                }
            }
        }
        // Read heartbeat ticks (`[0, 0, 0, 0]`) from `CoreDreamNode` while sending ZERO bytes back!
        let mut saw_zero_tick = false;
        let mut rx = Vec::new();
        while let Ok(n) = sock.read(&mut buf).await {
            if n == 0 {
                break;
            }
            rx.extend_from_slice(&buf[..n]);
            if rx.windows(4).any(|w| w == [0, 0, 0, 0]) {
                saw_zero_tick = true;
            }
        }
        saw_zero_tick
    });

    let tick_node = CoreDreamNode::start(
        NodeName::parse("tick_watcher@127.0.0.1").unwrap(),
        "tick_ck",
        Arc::clone(&atoms_a),
        Arc::clone(&nodes_a),
        Arc::clone(&dir_a),
    )
    .unwrap()
    .with_erl_dist_port(silent_port)
    .with_net_ticktime(Duration::from_millis(160))
    .with_tick_intensity(4);

    let (_, watcher_pid, _) = dir_a.reserve_pid_on(0);
    let mut watcher_actor = make_actor(watcher_pid);
    let mut watcher_wheel = LocalTimerWheel::new(1);
    assert!(tick_node.monitor_nodes(
        watcher_pid,
        true,
        CoreMonitorNodesOpts::info_map(CoreNodeTypeOpt::All, true)
    ));

    assert!(tick_node.connect_node(&silent_name).await.unwrap());
    let up_msg = recv_next_msg(
        &mut watcher_actor,
        &dir_a,
        &mut watcher_wheel,
        Duration::from_millis(800),
    )
    .await;
    watcher_actor
        .exec
        .heap
        .with_turn_read(up_msg, |read, w| {
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                "nodeup"
            );
        })
        .unwrap();

    // Without any reply ticks from `silent_peer`, `tick_node` must fire `NetTickTimeout`!
    let down_msg = recv_next_msg(
        &mut watcher_actor,
        &dir_a,
        &mut watcher_wheel,
        Duration::from_millis(1000),
    )
    .await;
    let reason_key = RawWord::atom(atoms_a.intern("nodedown_reason"));
    watcher_actor
        .exec
        .heap
        .with_turn_read(down_msg, |read, w| {
            assert_eq!(read.tuple_arity(w), Some(3));
            assert_eq!(
                read_atom_str(&atoms_a, read_tuple_elem(read, w, 1)),
                "nodedown"
            );
            let info_map = read.tuple_element_1based(w, 3).unwrap().raw();
            let reason_val = map_get_general(read, None, info_map, reason_key, None)
                .unwrap()
                .expect("nodedown_reason in FlatMap");
            assert_eq!(read_atom_str(&atoms_a, reason_val), "net_tick_timeout");
        })
        .unwrap();

    assert!(
        silent_task.await.unwrap(),
        "expected [0,0,0,0] heartbeat tick before timeout"
    );
    tick_node.shutdown().await;
    epmd.shutdown().await;
}
