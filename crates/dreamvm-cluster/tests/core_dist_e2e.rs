//! End-to-end 2-node `CoreDistPeer` <-> `CoreDistPeer` + the pinned OTP differential suite.

use std::process::{Command, Stdio};

use dreamvm_cluster::core_dist::{
    CoreDistErr, CoreDistEvent, CoreDistPeer, CoreMonitorTarget, DOP_ALIAS_SEND,
    DOP_ALTACT_SIG_SEND, DOP_EXIT_TT, DOP_EXIT2_TT, DOP_GROUP_LEADER, DOP_LINK, DOP_MONITOR_P,
    DOP_PAYLOAD_EXIT, DOP_REG_SEND, DOP_SEND, DOP_SPAWN_REPLY, DOP_SPAWN_REQUEST, DOP_UNLINK_ID,
    RemoteWireRef, core_dist_ctrl_opcode_probe,
};
use dreamvm_core_actor::kernel::{
    DetachedTerm, PidSlotDirectory, SignalEnvelope, SignalFoldResult, fold_signal_into_actor,
    pack_alias_ref_id_for_pid,
};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::etf_wire::{
    DetachedEtfSlab, EXT_KIND_PID, EtfContext, EtfDecodeErr, VmIdentity,
    decode_etf_v131_to_detached, encode_etf_v131,
};
use dreamvm_core_heap::origin_alloc::{AllocCategory, Binary, OriginAlloc, Processes};
use dreamvm_core_heap::region::{RegionOwner, TurnRead};
use dreamvm_core_word::{
    AtomTable, HDR_EXTERNAL_ID, HDR_LOCAL_REF, HDR_SUBTAG_MASK, HeaderWord, NodeIdentityTable,
    RawWord,
};
use dreamvm_test_toolchain::OtpInstallation;
use erly_dist::{DFlag, DFlags, NodeDownReason};

struct NoopBody;
impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

fn make_actor(pid: RawWord) -> Actor {
    Actor::new_rust_async(pid, Box::new(NoopBody), 512, 256)
}

/// Asserts `word` is a 2-word external PID boxed term and returns its
/// `(node_slot, packed_id_serial)` so callers can compare full identities.
fn assert_external_pid(read: &TurnRead<'_, '_>, word: RawWord) -> (u32, u64) {
    let tail = read.space_slice(word.0);
    let idx = word.ptr_index();
    let hdr = HeaderWord(tail[idx].0);
    assert_eq!(
        hdr.subtag_raw(),
        HDR_EXTERNAL_ID,
        "expected an external identity header"
    );
    assert_eq!(hdr.flags(), EXT_KIND_PID, "expected the PID kind");
    let slot = u32::try_from(hdr.payload()).expect("node slot fits u32");
    (slot, tail[idx + 1].0)
}

fn drain_actor_signals(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> Vec<SignalFoldResult> {
    let mut out = Vec::new();
    let Some((sched, _, slot_idx)) = actor.hot.pid.as_pid() else {
        return out;
    };
    let slot = dir.shards[sched as usize].slot_arc(slot_idx).unwrap();
    let mut drained = Vec::new_in(OriginAlloc::new());
    slot.drain_into(&mut drained);
    for sig in drained {
        out.push(fold_signal_into_actor(actor, sig, dir, wheel));
    }
    out
}

fn discover_otp() -> Option<OtpInstallation> {
    match OtpInstallation::discover() {
        Ok(otp) => {
            otp.require_canonical_beam()
                .expect("discovered erl must be canonical BEAM");
            Some(otp)
        }
        Err(err) if err.is_absent() => None,
        Err(err) => panic!("invalid OTP installation: {err}"),
    }
}

#[test]
fn two_node_fragmented_256kib_send_monitor_and_nodedown() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        2,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );

    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let id_a = VmIdentity::new(&atoms_a, "node_a@127.0.0.1", 1);
    let id_b = VmIdentity::new(&atoms_b, "node_b@127.0.0.1", 2);
    let dflags = DFlags::default();

    let mut peer_a_to_b = CoreDistPeer::new(
        id_a.clone(),
        "node_b@127.0.0.1",
        2,
        dflags,
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b_to_a = CoreDistPeer::new(
        id_b.clone(),
        "node_a@127.0.0.1",
        1,
        dflags,
        &atoms_b,
        &nodes_b,
    );

    let (_, pid_a1, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b1, _) = dir_b.reserve_pid_on(1);
    let mut actor_a1 = make_actor(pid_a1);
    let mut actor_b1 = make_actor(pid_b1);
    let mut wheel_a = LocalTimerWheel::new(1);
    let mut wheel_b = LocalTimerWheel::new(1);

    // 1. Fragmented `256 KiB` `DOP_SEND` across `64 KiB` `'E'`/`'F'` frames + interleaved heartbeat tick!
    let big_bytes: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
    let mut owner_a = RegionOwner::with_capacity(1024, 256);
    let bin_w = owner_a.try_alloc_refc_bin(&big_bytes).unwrap();
    let tag_atom = RawWord::atom(atoms_a.intern("big_msg_tag"));
    let big_msg_on_a = owner_a.try_alloc_tuple2(tag_atom, bin_w).unwrap();

    let (_, gen_b1, lid_b1) = pid_b1.as_pid().unwrap();
    let serial_b1 = ((1u32) << 14) | u32::from(gen_b1);
    let hdr_ext_b1 = RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(peer_a_to_b.peer_slot.0),
        )
        .0,
    );
    let pay_ext_b1 = RawWord((u64::from(serial_b1) << 32) | u64::from(lid_b1));
    let idx = owner_a.young_top;
    owner_a.young[idx] = hdr_ext_b1;
    owner_a.young[idx + 1] = pay_ext_b1;
    owner_a.young_top = idx + 2;
    let ext_b1_young = RawWord::direct(
        dreamvm_core_word::TAG_BOXED,
        dreamvm_core_word::SPACE_YOUNG,
        idx,
    );

    owner_a.with_turn_read(big_msg_on_a, |read, payload_w| {
        peer_a_to_b
            .send_dop_send_turn_read(
                read,
                ext_b1_young,
                payload_w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .expect("send 256 KiB fragmented DOP_SEND");
    });
    // Queue an urgent heartbeat tick AFTER the 256 KiB send -> Lane 0 interleaves ahead of Lane 2!
    peer_a_to_b.queue_heartbeat_tick();

    let first_frame = peer_a_to_b.pop_next_wire_frame().unwrap();
    assert_eq!(
        first_frame,
        [0, 0, 0, 0],
        "Lane 0 tick must preempt Lane 2 fragments"
    );
    let remaining_wire = peer_a_to_b.drain_wire_bytes();
    assert!(
        remaining_wire.len() > 256 * 1024,
        "256 KiB payload should span multiple 64 KiB DFLAG_FRAGMENTS frames"
    );

    // Feed fragmented bytes in awkward 17-byte chunks to `peer_b_to_a`!
    let mut total_frames = 0usize;
    let mut total_ticks = 0u64;
    for chunk in [&first_frame[..], &remaining_wire[..]].concat().chunks(17) {
        let poll = peer_b_to_a
            .feed_wire_bytes(chunk, &atoms_b, &nodes_b, &dir_b)
            .expect("feed fragmented chunk");
        total_frames += poll.frames_decoded;
        total_ticks += poll.ticks_received;
    }
    assert_eq!(total_ticks, 1);
    assert_eq!(total_frames, 1);
    assert_eq!(peer_b_to_a.reassembler.inflight_count(), 0);
    assert!(peer_a_to_b.framer.out_cache.occupied_count() > 0);
    assert!(peer_b_to_a.reassembler.in_cache.occupied_count() > 0);

    drain_actor_signals(&mut actor_b1, &dir_b, &mut wheel_b);
    let mut mh = actor_b1.hot.msg_head;
    let mut sc = actor_b1.hot.save_cursor;
    let delivered = actor_b1
        .exec
        .mailbox
        .pop_front(&mut mh, &mut sc)
        .expect("256 KiB msg in actor_b1 mailbox");
    actor_b1
        .exec
        .heap
        .with_turn_read(delivered, |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(2));
            let tag_w = read.tuple_element_1based(bw, 1).unwrap().raw();
            assert_eq!(
                atoms_b.resolve(tag_w.as_atom().unwrap()).as_deref(),
                Some("big_msg_tag")
            );
            let bin_w = read.tuple_element_1based(bw, 2).unwrap().raw();
            let tail = read.space_slice(bin_w.0);
            let idx = bin_w.ptr_index();
            let byte_len = RawWord::header_payload(tail[idx].0);
            assert_eq!(byte_len, 256 * 1024);
            let bin_id = tail[idx + 1].0 as u32;
            let got = read.bins().get_slice(bin_id, byte_len).unwrap();
            assert_eq!(got, &big_bytes[..]);
        })
        .unwrap();

    // 2. `DOP_MONITOR_P` + `nodedown` bulk `'DOWN'` delivery into `actor_a1` mailbox!
    let mon_ref = CoreDistPeer::alloc_monitor_ref_id();
    peer_a_to_b
        .send_dop_monitor_p(
            pid_a1,
            CoreMonitorTarget::Pid {
                node_slot: peer_a_to_b.peer_slot,
                packed_id_serial: (u64::from(serial_b1) << 32) | u64::from(lid_b1),
            },
            mon_ref,
            None,
            &atoms_a,
            &nodes_a,
        )
        .expect("send DOP_MONITOR_P");
    let mon_wire = peer_a_to_b.drain_wire_bytes();
    let mon_poll = peer_b_to_a
        .feed_wire_bytes(&mon_wire, &atoms_b, &nodes_b, &dir_b)
        .expect("recv DOP_MONITOR_P");
    assert_eq!(mon_poll.frames_decoded, 1);
    assert_eq!(peer_b_to_a.active_inbound_monitor_count(), 1);
    assert_eq!(peer_a_to_b.active_local_monitor_count(), 1);

    // Also establish `DOP_LINK` + verify `nodedown` triggers BOTH `{'EXIT', ..., noconnection}` and
    // `{'DOWN', Ref, process, ..., noconnection}`!
    let (_, pid_a2, _) = dir_a.reserve_pid_on(0);
    let mut actor_a2 = make_actor(pid_a2);
    actor_a2.hot.trap_exit = true;
    // What `link/1` to the remote pid records locally.
    let remote_b1 = dreamvm_core_actor::RemoteLink {
        slot: peer_a_to_b.peer_slot,
        id_serial: (u64::from(serial_b1) << 32) | u64::from(lid_b1),
    };
    actor_a2
        .exec
        .cold_suspended
        .get_or_insert_with(dreamvm_core_actor::ColdSuspendedState::new_empty)
        .remote_links
        .push(remote_b1);
    peer_a_to_b
        .send_dop_link(
            pid_a2,
            remote_b1.slot,
            remote_b1.id_serial,
            &atoms_a,
            &nodes_a,
        )
        .expect("send DOP_LINK");
    let link_wire = peer_a_to_b.drain_wire_bytes();
    let _ = peer_b_to_a
        .feed_wire_bytes(&link_wire, &atoms_b, &nodes_b, &dir_b)
        .expect("recv DOP_LINK");
    assert_eq!(peer_b_to_a.active_link_count(), 1);

    // Simulate abrupt `nodedown` on Node A!
    let nd = peer_a_to_b.on_nodedown(&dir_a, &atoms_a, Some(NodeDownReason::NetTickTimeout));
    assert_eq!(nd.links_notified, 1);
    assert_eq!(nd.monitors_notified, 1);
    assert_eq!(peer_a_to_b.active_link_count(), 0);
    assert_eq!(peer_a_to_b.active_local_monitor_count(), 0);

    drain_actor_signals(&mut actor_a1, &dir_a, &mut wheel_a);
    let mut mh_a1 = actor_a1.hot.msg_head;
    let mut sc_a1 = actor_a1.hot.save_cursor;
    let down_msg = actor_a1
        .exec
        .mailbox
        .pop_front(&mut mh_a1, &mut sc_a1)
        .expect("DOWN message after nodedown");
    actor_a1
        .exec
        .heap
        .with_turn_read(down_msg, |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(5));
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 1)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("DOWN")
            );
            // `{DOWN, Ref, process, Pid, Reason}`: the ref is the monitor
            // this fixture registered, the object is exactly the monitored
            // remote pid.
            let ref_w = read.tuple_element_1based(bw, 2).unwrap().raw();
            let ref_tail = read.space_slice(ref_w.0);
            let ref_idx = ref_w.ptr_index();
            assert_eq!(ref_tail[ref_idx].0 & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
            assert_eq!(ref_tail[ref_idx + 1].0, mon_ref);
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 3)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("process")
            );
            let (obj_slot, obj_packed) =
                assert_external_pid(read, read.tuple_element_1based(bw, 4).unwrap().raw());
            assert_eq!(obj_slot, peer_a_to_b.peer_slot.0);
            assert_eq!(obj_packed, (u64::from(serial_b1) << 32) | u64::from(lid_b1));
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 5)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("noconnection")
            );
        })
        .unwrap();

    drain_actor_signals(&mut actor_a2, &dir_a, &mut wheel_a);
    let mut mh_a2 = actor_a2.hot.msg_head;
    let mut sc_a2 = actor_a2.hot.save_cursor;
    let exit_msg = actor_a2
        .exec
        .mailbox
        .pop_front(&mut mh_a2, &mut sc_a2)
        .expect("EXIT message after nodedown");
    actor_a2
        .exec
        .heap
        .with_turn_read(exit_msg, |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(3));
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 1)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("EXIT")
            );
            // The exiting sender is exactly the linked remote pid.
            let (from_slot, from_packed) =
                assert_external_pid(read, read.tuple_element_1based(bw, 2).unwrap().raw());
            assert_eq!(from_slot, peer_a_to_b.peer_slot.0);
            assert_eq!(from_packed, remote_b1.id_serial);
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 3)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("noconnection")
            );
        })
        .unwrap();

    // Dropping the actors, heaps, and slabs exercises their `OriginAlloc`
    // drop paths (a double free would trip here); live-bytes leak accounting
    // has its dedicated `detached_slab_origin_alloc_zero_byte_leak_check`.
    drop(actor_a1);
    drop(actor_a2);
    drop(actor_b1);
    drop(owner_a);
}

#[test]
fn all_dop_control_opcodes_and_alias_spawn_unlink_roundtrip() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        2,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );

    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let id_a = VmIdentity::new(&atoms_a, "alpha@localhost", 1);
    let id_b = VmIdentity::new(&atoms_b, "beta@localhost", 1);
    let dflags = DFlags::default();

    let mut peer_a = CoreDistPeer::new(
        id_a.clone(),
        "beta@localhost",
        1,
        dflags,
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        id_b.clone(),
        "alpha@localhost",
        1,
        dflags,
        &atoms_b,
        &nodes_b,
    );

    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let mut actor_a = make_actor(pid_a);
    let mut actor_b = make_actor(pid_b);
    let mut wheel_a = LocalTimerWheel::new(1);
    let mut wheel_b = LocalTimerWheel::new(1);

    let reg_b_atom = atoms_b.intern("echo_server");
    assert!(dir_b.register_name(reg_b_atom, pid_b));
    let reg_b_on_a = atoms_a.intern("echo_server");

    // 1. `DOP_REG_SEND (6)` + `DOP_REG_SEND_TT (16)`
    let slab_empty = DetachedEtfSlab::new();
    {
        let mut s = DetachedEtfSlab::new();
        let idx = s.words.len();
        s.words.push(RawWord::tuple_header(5));
        s.words.push(RawWord::small(1));
        s.words.push(RawWord::atom(atoms_a.intern("trace_lbl")));
        s.words.push(RawWord::small(99));
        s.words.push(pid_a);
        s.words.push(RawWord::small(0));
        let tok_word = RawWord::direct(
            dreamvm_core_word::TAG_TUPLE,
            dreamvm_core_word::SPACE_DETACHED,
            idx,
        );
        peer_a
            .send_dop_reg_send(
                &s.as_turn_read(),
                pid_a,
                reg_b_on_a,
                RawWord::atom(atoms_a.intern("ping_reg")),
                Some(tok_word),
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    }
    let poll = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    assert_eq!(poll.frames_decoded, 1);
    assert!(matches!(
        poll.events.as_slice(),
        [CoreDistEvent::Delivered {
            opcode: DOP_REG_SEND,
            ..
        }] | [CoreDistEvent::Delivered { opcode: 16, .. }]
    ));

    // 2. `DOP_UNLINK_ID (35)` -> automatic `DOP_UNLINK_ID_ACK (36)`
    let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
    let ser_b = u64::from(gen_b);
    let id_ser_b = (ser_b << 32) | u64::from(lid_b);
    let mut ext_b_slab = DetachedEtfSlab::new();
    let idx_b = ext_b_slab.words.len();
    ext_b_slab.words.push(RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(peer_a.peer_slot.0),
        )
        .0,
    ));
    ext_b_slab.words.push(RawWord(id_ser_b));
    let ext_b_w = RawWord::direct(
        dreamvm_core_word::TAG_BOXED,
        dreamvm_core_word::SPACE_DETACHED,
        idx_b,
    );
    peer_a
        .send_dop_unlink_id(
            777,
            pid_a,
            &ext_b_slab.as_turn_read(),
            ext_b_w,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let p_un = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    assert!(matches!(
        p_un.events.as_slice(),
        [CoreDistEvent::Delivered {
            opcode: DOP_UNLINK_ID,
            ..
        }]
    ));
    let p_ack = peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert!(matches!(
        p_ack.events.as_slice(),
        [CoreDistEvent::UnlinkAck { unlink_id: 777, .. }]
    ));

    // 3. `DOP_SPAWN_REQUEST (29)` + `DOP_SPAWN_REPLY (31)`
    let req_ref_id = CoreDistPeer::alloc_monitor_ref_id();
    let mut spawn_slab = DetachedEtfSlab::new();
    let link_cons = {
        let idx = spawn_slab.words.len();
        spawn_slab.words.push(RawWord::atom(atoms_a.intern("link")));
        spawn_slab.words.push(RawWord::NIL);
        RawWord::direct(
            dreamvm_core_word::TAG_CONS,
            dreamvm_core_word::SPACE_DETACHED,
            idx,
        )
    };
    peer_a
        .send_dop_spawn_request(
            req_ref_id,
            pid_a,
            &slab_empty.as_turn_read(),
            pid_a,
            atoms_a.intern("lists"),
            atoms_a.intern("reverse"),
            1,
            &spawn_slab.as_turn_read(),
            link_cons,
            &slab_empty.as_turn_read(),
            RawWord::NIL,
            None,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let p_sr = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    let (req_ref_b, from_slot_b, from_id_ser_b) = match p_sr.events.as_slice() {
        [
            CoreDistEvent::SpawnRequest {
                request_ref,
                from_slot,
                from_id_serial,
                opts,
                arity: 1,
                ..
            },
        ] => {
            assert!(opts.link);
            assert!(!opts.badopt);
            (*request_ref, *from_slot, *from_id_serial)
        }
        other => panic!("unexpected spawn request event: {other:?}"),
    };
    peer_b
        .send_dop_spawn_reply(
            req_ref_b,
            from_slot_b,
            from_id_ser_b,
            1,
            Ok(pid_b),
            None,
            &atoms_b,
            &nodes_b,
        )
        .unwrap();
    let p_rep = peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert!(matches!(
        p_rep.events.as_slice(),
        [CoreDistEvent::SpawnReply { req_ref_id: r, spawned_ok: true, .. }] if *r == req_ref_id
    ));

    // 4. `DOP_ALIAS_SEND (33)` delivering `AliasReply` directly to `actor_a`!
    let alias_id = pack_alias_ref_id_for_pid(pid_a, false, false);
    actor_a.register_alias(alias_id);
    // The reference numbers peer A's encoder gives its alias on the wire.
    let alias_remote_ref = RemoteWireRef::new3(
        peer_b.peer_slot,
        dreamvm_core_word::local_ref_numbers(0, alias_id),
    );
    peer_b
        .send_dop_alias_send(
            &slab_empty.as_turn_read(),
            pid_b,
            alias_remote_ref,
            RawWord::small(4242),
            None,
            &atoms_b,
            &nodes_b,
        )
        .unwrap();
    let p_al = peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert!(matches!(
        p_al.events.as_slice(),
        [CoreDistEvent::Delivered {
            opcode: DOP_ALIAS_SEND,
            ..
        }]
    ));
    drain_actor_signals(&mut actor_a, &dir_a, &mut wheel_a);
    let mut mh_a = actor_a.hot.msg_head;
    let mut sc_a = actor_a.hot.save_cursor;
    let spawn_reply_msg = actor_a
        .exec
        .mailbox
        .pop_front(&mut mh_a, &mut sc_a)
        .unwrap();
    actor_a
        .exec
        .heap
        .with_turn_read(spawn_reply_msg, |read, bw| {
            // The pinned OTP delivers a 4-tuple `{spawn_reply, ReqRef, ok, Pid}`.
            assert_eq!(read.tuple_arity(bw), Some(4));
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 1)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("spawn_reply")
            );
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 3)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("ok")
            );
            // The correlation ref in the tuple is the request ref this
            // fixture allocated.
            let req_ref_w = read.tuple_element_1based(bw, 2).unwrap().raw();
            let req_ref_tail = read.space_slice(req_ref_w.0);
            let req_ref_idx = req_ref_w.ptr_index();
            assert_eq!(req_ref_tail[req_ref_idx].0 & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
            assert_eq!(req_ref_tail[req_ref_idx + 1].0, req_ref_id);
            // The spawned pid is exactly `pid_b` seen from node A's slot for
            // node B.
            let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
            let (pid_slot, pid_packed) =
                assert_external_pid(read, read.tuple_element_1based(bw, 4).unwrap().raw());
            assert_eq!(pid_slot, peer_a.peer_slot.0);
            assert_eq!(pid_packed, (u64::from(gen_b) << 32) | u64::from(lid_b));
        })
        .unwrap();
    // Verify `flags = 1` (`link`) established the link in `peer_a`!
    assert_eq!(peer_a.active_link_count(), 1);
    let alias_delivered = actor_a
        .exec
        .mailbox
        .pop_front(&mut mh_a, &mut sc_a)
        .unwrap();
    assert_eq!(alias_delivered.as_small(), Some(4242));
    actor_a.hot.msg_head = mh_a;
    actor_a.hot.save_cursor = sc_a;

    // 5. `DOP_PAYLOAD_EXIT (24)` via `notify_local_process_exit`!
    // Link pid_a <-> pid_b on peer_b, then terminate pid_b with `shutdown`!
    let (_, gen_a, lid_a) = pid_a.as_pid().unwrap();
    let ser_a = u64::from(gen_a);
    let id_ser_a = (ser_a << 32) | u64::from(lid_a);
    peer_b
        .send_dop_link(pid_b, peer_b.peer_slot, id_ser_a, &atoms_b, &nodes_b)
        .unwrap();
    let _ = peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    let _ = (
        DOP_LINK,
        DOP_SEND,
        DOP_MONITOR_P,
        DOP_SPAWN_REQUEST,
        DOP_SPAWN_REPLY,
        DOP_PAYLOAD_EXIT,
    );
    let (lc, _) = peer_b
        .notify_local_process_exit(
            pid_b,
            &slab_empty.as_turn_read(),
            RawWord::atom(atoms_b.intern("shutdown")),
            None,
            &mut Vec::new(),
            &atoms_b,
            &nodes_b,
        )
        .unwrap();
    assert_eq!(lc, 1);
    actor_a.hot.trap_exit = true;
    let exit_wire = peer_b.drain_wire_bytes();
    let p_ex = peer_a
        .feed_wire_bytes(&exit_wire, &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert!(matches!(
        p_ex.events.as_slice(),
        [CoreDistEvent::Delivered {
            opcode: DOP_PAYLOAD_EXIT,
            ..
        }]
    ));

    // Control-tuple opcode probe: `lo` is the decoded opcode, `hi` its shape
    // fields.
    let p = core_dist_ctrl_opcode_probe(&[104, 3, 97, DOP_SEND, 106]);
    assert_eq!(p.lo, u64::from(DOP_SEND));
    assert_eq!(p.hi & 3, 3);
    assert_eq!(p.hi >> 8, 3);

    drain_actor_signals(&mut actor_b, &dir_b, &mut wheel_b);
}

#[test]
fn otp_etf_wire_payload_decodes_zero_ast_in_core_dist() {
    let Some(otp) = discover_otp() else {
        return;
    };
    let erl = otp.executable("erl").expect("erl");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args([
            "-noshell",
            "-eval",
            "B = erlang:term_to_binary(#{kind => dist_probe, items => [1, 2, <<\"abc\">>]}), \
             io:format(\"~s~n\", [binary:encode_hex(B)]), halt().",
        ])
        .output()
        .expect("run erl");
    assert!(out.status.success());
    let hex = String::from_utf8(out.stdout).unwrap();
    let hex = hex.trim();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();

    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let id = VmIdentity::new(&atoms, "dream_dist@localhost", 1);
    let (slab, used) =
        decode_etf_v131_to_detached(&bytes, &atoms, &nodes, &id, None, Default::default())
            .expect("decode OTP term zero-AST");
    assert_eq!(used, bytes.len());
    let reencoded = encode_etf_v131(
        &slab.as_turn_read(),
        slab.root,
        &atoms,
        &nodes,
        &id,
        Default::default(),
    )
    .unwrap();
    // Round-trip fidelity: the decoded slab must re-encode to a payload
    // carrying exactly the same term OTP produced, including integer/float
    // distinctions; ETF permits equivalent maps with reordered pairs, so
    // compare decoded terms rather than bytes.
    let otp_term = erly_etf::decode_with_prefix(&bytes).expect("decode OTP bytes");
    let round_term = erly_etf::decode_with_prefix(&reencoded).expect("decode re-encoded bytes");
    assert_eq!(
        erly_etf::compare_terms_exact(&otp_term, &round_term),
        std::cmp::Ordering::Equal,
        "zero-AST decode + re-encode must preserve the OTP term exactly"
    );
}

#[test]
fn detached_slab_origin_alloc_zero_byte_leak_check() {
    // Dedicated check verifying DetachedEtfSlab -> ProcessSlab -> drop leaks 0 OriginAlloc bytes.
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let id = VmIdentity::new(&atoms, "leak_check@localhost", 1);
    let ctx = EtfContext {
        atoms: &atoms,
        nodes: &nodes,
        local_id: &id,
        cold_table: None,
    };

    let mut owner = RegionOwner::with_capacity(1024, 256);
    let big = vec![0xABu8; 4096];
    let bin = owner.try_alloc_refc_bin(&big).unwrap();
    let wire = owner
        .with_turn_read(bin, |read, w| {
            encode_etf_v131(
                read,
                w.raw(),
                ctx.atoms,
                ctx.nodes,
                ctx.local_id,
                Default::default(),
            )
        })
        .unwrap()
        .unwrap();

    let (slab, _) =
        decode_etf_v131_to_detached(&wire, &atoms, &nodes, &id, None, Default::default()).unwrap();
    let term = dreamvm_cluster::core_dist::detached_slab_to_term(
        slab,
        RawWord::direct(
            dreamvm_core_word::TAG_BOXED,
            dreamvm_core_word::SPACE_DETACHED,
            1,
        ),
    );
    let mut dst = RegionOwner::with_capacity(1024, 256);
    let materialized = term.materialize_into(&mut dst);
    assert!(materialized.is_direct_ptr());
    assert!(Processes::live_bytes() > base_proc);
    assert!(Binary::live_bytes() >= base_bin + 4096);
    drop(term);
    drop(dst);
    drop(owner);
    assert_eq!(
        Processes::live_bytes(),
        base_proc,
        "0 Processes OriginAlloc leak"
    );
    assert_eq!(Binary::live_bytes(), base_bin, "0 Binary OriginAlloc leak");
}

/// `erlang:group_leader(Leader, PidOnPeer)` sends `{7, Leader, Pid}`; the peer sets its local
/// member's group leader to the sender's pid, which is remote there.
#[test]
fn dop_group_leader_sets_the_remote_member_group_leader() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        2,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let id_a = VmIdentity::new(&atoms_a, "gl_a@localhost", 1);
    let id_b = VmIdentity::new(&atoms_b, "gl_b@localhost", 1);
    let dflags = DFlags::default();
    let mut peer_a = CoreDistPeer::new(id_a, "gl_b@localhost", 1, dflags, &atoms_a, &nodes_a);
    let mut peer_b = CoreDistPeer::new(id_b, "gl_a@localhost", 1, dflags, &atoms_b, &nodes_b);

    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let mut actor_b = make_actor(pid_b);
    let mut wheel_b = LocalTimerWheel::new(1);
    let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
    let id_ser_b = (u64::from(gen_b) << 32) | u64::from(lid_b);

    let empty = DetachedEtfSlab::new();
    peer_a
        .send_dop_group_leader_turn_read(
            pid_a,
            &empty.as_turn_read(),
            pid_a,
            peer_a.peer_slot,
            id_ser_b,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let processed = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    assert!(
        matches!(
            processed.events.as_slice(),
            [CoreDistEvent::Delivered {
                opcode: DOP_GROUP_LEADER,
                target_pid: Some(target),
            }] if *target == pid_b
        ),
        "{:?}",
        processed.events
    );
    drain_actor_signals(&mut actor_b, &dir_b, &mut wheel_b);
    let leader = actor_b
        .exec
        .heap
        .group_leader_opt()
        .expect("the member's group leader is set");
    assert!(
        leader.as_pid().is_none() && leader.is_direct_ptr(),
        "the leader is the sender's pid, an external pid on the receiver: {leader:?}"
    );
}

#[test]
fn dop_exit_tt_13_18_remote_down_object_fidelity_and_demonitor_gate() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        2,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );

    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let id_a = VmIdentity::new(&atoms_a, "tt_a@localhost", 1);
    let id_b = VmIdentity::new(&atoms_b, "tt_b@localhost", 1);
    // Clear `ExitPayload` so `send_dop_exit` / `send_dop_exit2_traced` emit legacy `DOP_EXIT_TT (13)`
    // and `DOP_EXIT2_TT (18)` `{Op, From, To, TraceToken, Reason}`!
    let no_payload_dflags = DFlags::default().clear(DFlag::ExitPayload);

    let mut peer_a = CoreDistPeer::new(
        id_a,
        "tt_b@localhost",
        1,
        no_payload_dflags,
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        id_b,
        "tt_a@localhost",
        1,
        no_payload_dflags,
        &atoms_b,
        &nodes_b,
    );

    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let mut actor_a = make_actor(pid_a);
    let mut actor_b = make_actor(pid_b);
    actor_b.hot.trap_exit = true;
    let mut wheel_a = LocalTimerWheel::new(1);
    let mut wheel_b = LocalTimerWheel::new(1);

    let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
    let id_ser_b = (u64::from(gen_b) << 32) | u64::from(lid_b);

    let mut slab = DetachedEtfSlab::new();
    let ext_b_idx = slab.words.len();
    slab.words.push(RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(peer_a.peer_slot.0),
        )
        .0,
    ));
    slab.words.push(RawWord(id_ser_b));
    let ext_b_w = RawWord::direct(
        dreamvm_core_word::TAG_BOXED,
        dreamvm_core_word::SPACE_DETACHED,
        ext_b_idx,
    );
    let tok_w = RawWord::atom(atoms_a.intern("seq_token_marker"));

    // 1. `DOP_EXIT_TT (13)` `{13, From, To, TraceToken, Reason}` must deliver `Reason`, NOT `TraceToken`!
    peer_a
        .send_dop_link(pid_a, peer_a.peer_slot, id_ser_b, &atoms_a, &nodes_a)
        .unwrap();
    let _ = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    drain_actor_signals(&mut actor_b, &dir_b, &mut wheel_b);

    let reason13 = RawWord::atom(atoms_a.intern("exact_reason_13"));
    peer_a
        .send_dop_exit(
            pid_a,
            &slab.as_turn_read(),
            ext_b_w,
            &slab.as_turn_read(),
            reason13,
            Some((&slab.as_turn_read(), tok_w)),
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let p13 = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    assert!(matches!(
        p13.events.as_slice(),
        [CoreDistEvent::Delivered {
            opcode: DOP_EXIT_TT,
            ..
        }]
    ));

    // 2. `DOP_EXIT2_TT (18)` `{18, From, To, TraceToken, Reason}` must also deliver `Reason`!
    let reason18 = RawWord::atom(atoms_a.intern("exact_reason_18"));
    peer_a
        .send_dop_exit2_traced(
            pid_a,
            &slab.as_turn_read(),
            ext_b_w,
            &slab.as_turn_read(),
            reason18,
            Some(tok_w),
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let p18 = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    assert!(matches!(
        p18.events.as_slice(),
        [CoreDistEvent::Delivered {
            opcode: DOP_EXIT2_TT,
            ..
        }]
    ));

    drain_actor_signals(&mut actor_b, &dir_b, &mut wheel_b);
    let mut mh_b = actor_b.hot.msg_head;
    let mut sc_b = actor_b.hot.save_cursor;
    for expected_reason in ["exact_reason_13", "exact_reason_18"] {
        let msg = actor_b
            .exec
            .mailbox
            .pop_front(&mut mh_b, &mut sc_b)
            .unwrap();
        actor_b
            .exec
            .heap
            .with_turn_read(msg, |read, bw| {
                assert_eq!(read.tuple_arity(bw), Some(3));
                let r_atom = read
                    .tuple_element_1based(bw, 3)
                    .unwrap()
                    .raw()
                    .as_atom()
                    .unwrap();
                assert_eq!(atoms_b.resolve(r_atom).as_deref(), Some(expected_reason));
            })
            .unwrap();
    }
    actor_b.hot.msg_head = mh_b;
    actor_b.hot.save_cursor = sc_b;

    // 3. Remote `{RegName, PeerNode}` monitor -> unregistered target synthesizes `DOP_MONITOR_P_EXIT`
    // and delivers `{'DOWN', Ref, process, {RegName, 'tt_b@localhost'}, noproc}` (matching the pinned OTP)!
    let reg_mon_ref = CoreDistPeer::alloc_monitor_ref_id();
    let missing_name = atoms_a.intern("missing_remote_srv");
    peer_a
        .send_dop_monitor_p(
            pid_a,
            CoreMonitorTarget::RegisteredName {
                name_atom: missing_name,
            },
            reg_mon_ref,
            None,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let _ = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    let _ = peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    drain_actor_signals(&mut actor_a, &dir_a, &mut wheel_a);
    let mut mh_a = actor_a.hot.msg_head;
    let mut sc_a = actor_a.hot.save_cursor;
    let down_reg = actor_a
        .exec
        .mailbox
        .pop_front(&mut mh_a, &mut sc_a)
        .unwrap();
    actor_a
        .exec
        .heap
        .with_turn_read(down_reg, |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(5));
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 1)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("DOWN")
            );
            // `{DOWN, Ref, process, {RegName, Node}, noproc}`: the ref is the
            // registered-name monitor this fixture registered.
            let ref_w = read.tuple_element_1based(bw, 2).unwrap().raw();
            let ref_tail = read.space_slice(ref_w.0);
            let ref_idx = ref_w.ptr_index();
            assert_eq!(ref_tail[ref_idx].0 & HDR_SUBTAG_MASK, HDR_LOCAL_REF);
            assert_eq!(ref_tail[ref_idx + 1].0, reg_mon_ref);
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 3)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("process")
            );
            let obj = read.tuple_element_1based(bw, 4).unwrap();
            assert_eq!(read.tuple_arity(obj), Some(2));
            let n_atom = read
                .tuple_element_1based(obj, 1)
                .unwrap()
                .raw()
                .as_atom()
                .unwrap();
            let node_atom = read
                .tuple_element_1based(obj, 2)
                .unwrap()
                .raw()
                .as_atom()
                .unwrap();
            assert_eq!(
                atoms_a.resolve(n_atom).as_deref(),
                Some("missing_remote_srv")
            );
            assert_eq!(
                atoms_a.resolve(node_atom).as_deref(),
                Some("tt_b@localhost")
            );
            assert_eq!(
                atoms_a
                    .resolve(
                        read.tuple_element_1based(bw, 5)
                            .unwrap()
                            .raw()
                            .as_atom()
                            .unwrap()
                    )
                    .as_deref(),
                Some("noproc")
            );
        })
        .unwrap();
    actor_a.hot.msg_head = mh_a;
    actor_a.hot.save_cursor = sc_a;

    // 4. `send_dop_demonitor_p` before inbound `DOP_MONITOR_P_EXIT` suppresses late `'DOWN'`!
    let demon_ref = CoreDistPeer::alloc_monitor_ref_id();
    peer_a
        .send_dop_monitor_p(
            pid_a,
            CoreMonitorTarget::RegisteredName {
                name_atom: missing_name,
            },
            demon_ref,
            None,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let mon_bytes = peer_a.drain_wire_bytes();
    peer_a
        .send_dop_demonitor_p(
            pid_a,
            CoreMonitorTarget::RegisteredName {
                name_atom: missing_name,
            },
            demon_ref,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let _ = peer_a.drain_wire_bytes(); // demonitor sent locally before peer's noproc exit arrives
    let _ = peer_b
        .feed_wire_bytes(&mon_bytes, &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    let late_exit_bytes = peer_b.drain_wire_bytes();
    let late_poll = peer_a
        .feed_wire_bytes(&late_exit_bytes, &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert!(matches!(
        late_poll.events.as_slice(),
        [CoreDistEvent::TargetNotFound { .. }]
    ));
    drain_actor_signals(&mut actor_a, &dir_a, &mut wheel_a);
    let mut mh_a2 = actor_a.hot.msg_head;
    let mut sc_a2 = actor_a.hot.save_cursor;
    assert!(
        actor_a
            .exec
            .mailbox
            .pop_front(&mut mh_a2, &mut sc_a2)
            .is_none()
    );
}

#[test]
fn a_peer_reports_the_outbound_monitors_it_ends_by_down_or_nodedown() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let mut peer_a = CoreDistPeer::new(
        VmIdentity::new(&atoms_a, "ret_a@localhost", 1),
        "ret_b@localhost",
        1,
        DFlags::default(),
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        VmIdentity::new(&atoms_b, "ret_b@localhost", 1),
        "ret_a@localhost",
        1,
        DFlags::default(),
        &atoms_b,
        &nodes_b,
    );
    let (_, watcher, _) = dir_a.reserve_pid_on(0);
    let target = CoreMonitorTarget::RegisteredName {
        name_atom: atoms_a.intern("nobody_home"),
    };
    let tag = DetachedTerm::immediate(RawWord::small(9));
    let monitor = |peer_a: &mut CoreDistPeer, mon_ref_id| {
        let tag = Some(tag.clone());
        peer_a
            .send_dop_monitor_p(watcher, target, mon_ref_id, tag, &atoms_a, &nodes_a)
            .unwrap();
    };
    // Every monitor that ends reaches its watcher as a signal of its own kind, which the
    // watcher accepts only while it holds the monitor.
    let downs = || {
        let mut signals = Vec::new_in(OriginAlloc::new());
        dir_a
            .slot_for_pid(watcher)
            .unwrap()
            .drain_into(&mut signals);
        signals
            .iter()
            .map(|signal| match signal {
                SignalEnvelope::RemoteDown {
                    monitor_ref,
                    object,
                    reason: DetachedTerm::Immediate(reason),
                    tag: Some(DetachedTerm::Immediate(tag)),
                } => {
                    assert_eq!(*tag, RawWord::small(9));
                    let named = object.with_read(|read, root| {
                        let at = |i| read.tuple_element_1based(root, i)?.raw().as_atom();
                        Some([at(1)?, at(2)?])
                    });
                    let expected = ["nobody_home", "ret_b@localhost"].map(|a| atoms_a.intern(a));
                    assert_eq!(named, Some(expected));
                    (
                        *monitor_ref,
                        atoms_a.resolve(reason.as_atom().unwrap()).unwrap(),
                    )
                }
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>()
    };

    // A target that is not there answers `noproc`: the monitor ends on the
    // `DOWN` the peer sends back, which the peer reports once.
    monitor(&mut peer_a, 501);
    peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert_eq!(peer_a.take_retired_monitors(), [501]);
    assert!(peer_a.take_retired_monitors().is_empty());
    assert_eq!(downs(), [(501, "noproc".to_owned())]);

    // A monitor the watcher drops itself is not the peer's to report.
    monitor(&mut peer_a, 502);
    peer_a
        .send_dop_demonitor_p(watcher, target, 502, &atoms_a, &nodes_a)
        .unwrap();
    assert!(peer_a.take_retired_monitors().is_empty());

    // A monitor still outstanding when the connection goes down ends with it.
    monitor(&mut peer_a, 503);
    let _ = peer_a.on_nodedown(&dir_a, &atoms_a, None);
    assert_eq!(peer_a.take_retired_monitors(), [503]);
    assert_eq!(downs(), [(503, "noconnection".to_owned())]);
}

#[test]
fn guardrail_10_remote_external_pid_port_ref_survive_minor_gc_and_promotion() {
    let Some(otp) = discover_otp() else {
        return;
    };
    let erl = otp.executable("erl").expect("erl");
    let out = Command::new(erl)
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args([
            "-noshell",
            "-eval",
            "ExtPid = erlang:binary_to_term(<<131, 88, 119, 16, \"remote@127.0.0.1\", 77:32, 3:32, 5:32>>), \
             ExtPort = erlang:binary_to_term(<<131, 120, 119, 16, \"remote@127.0.0.1\", 99:64, 5:32>>), \
             ExtRef = erlang:binary_to_term(<<131, 90, 3:16, 119, 16, \"remote@127.0.0.1\", 5:32, 11:32, 22:32, 33:32>>), \
             B = erlang:term_to_binary({ExtPid, ExtPort, ExtRef}), \
             io:format(\"~s~n\", [binary:encode_hex(B)]), halt().",
        ])
        .output()
        .expect("run erl");
    assert!(out.status.success());
    let hex = String::from_utf8(out.stdout).unwrap();
    let hex = hex.trim();
    let otp_wire: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();

    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let id_a = VmIdentity::new(&atoms_a, "sender@127.0.0.1", 1);

    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let id_b = VmIdentity::new(&atoms_b, "receiver@127.0.0.1", 2);

    let mut peer_a = CoreDistPeer::new(
        id_a.clone(),
        "receiver@127.0.0.1",
        2,
        DFlags::default(),
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        id_b.clone(),
        "sender@127.0.0.1",
        1,
        DFlags::default(),
        &atoms_b,
        &nodes_b,
    );

    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let mut actor_b = make_actor(pid_b);
    let mut wheel_b = LocalTimerWheel::new(1);

    let (src_slab, _) = decode_etf_v131_to_detached(
        &otp_wire,
        &atoms_a,
        &nodes_a,
        &id_a,
        None,
        Default::default(),
    )
    .expect("decode external pid/port/ref");
    let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
    let mut to_slab = src_slab;
    let to_idx = to_slab.words.len();
    to_slab.words.push(RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(peer_a.peer_slot.0),
        )
        .0,
    ));
    to_slab
        .words
        .push(RawWord((u64::from(gen_b) << 32) | u64::from(lid_b)));
    let to_remote_w = RawWord::direct(
        dreamvm_core_word::TAG_BOXED,
        dreamvm_core_word::SPACE_DETACHED,
        to_idx,
    );
    let pay_root = to_slab.root;
    peer_a
        .send_dop_send(
            &to_slab.as_turn_read(),
            to_remote_w,
            pay_root,
            None,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();

    let _ = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    // Fold SignalEnvelope::Message into `actor_b` (`Young` materialization)!
    drain_actor_signals(&mut actor_b, &dir_b, &mut wheel_b);

    let mut mh = actor_b.hot.msg_head;
    let mut sc = actor_b.hot.save_cursor;
    let mut root = actor_b
        .exec
        .mailbox
        .pop_front(&mut mh, &mut sc)
        .expect("materialized message on Young heap");
    actor_b.hot.msg_head = mh;
    actor_b.hot.save_cursor = sc;

    // Minor GC #1: survives Young -> Young Cheney copy (`mature_limit` advances)!
    let _ = actor_b
        .exec
        .heap
        .collect_minor(core::slice::from_mut(&mut root), None);
    // Minor GC #2: promotes `HDR_EXTERNAL_ID` (`EXT_PID`, `EXT_PORT`, `EXT_REF`) to `Old` (`SPACE_OLD`)!
    let stats2 = actor_b
        .exec
        .heap
        .collect_minor(core::slice::from_mut(&mut root), None);
    assert!(
        stats2.promoted_old_words > 0,
        "expected promotion of remote identities to Old generation"
    );

    let reencoded = actor_b
        .exec
        .heap
        .with_turn_read(root, |read, bw| {
            encode_etf_v131(
                read,
                bw.raw(),
                &atoms_b,
                &nodes_b,
                &id_b,
                Default::default(),
            )
        })
        .unwrap()
        .expect("re-encode after 2 Minor GCs");
    assert_eq!(
        reencoded, otp_wire,
        "remote HDR_EXTERNAL_ID Pid/Port/Ref must survive Young materialization + Minor GC byte-for-byte"
    );
}

#[test]
fn peer_fragment_aggregate_cap_and_nodedown_eviction() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let id_a = VmIdentity::new(&atoms_a, "frag_a@localhost", 1);

    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let id_b = VmIdentity::new(&atoms_b, "frag_b@localhost", 2);

    let mut peer_a = CoreDistPeer::with_fragment_size(
        id_a,
        "frag_b@localhost",
        2,
        DFlags::default(),
        1024,
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::with_fragment_size(
        id_b,
        "frag_a@localhost",
        1,
        DFlags::default(),
        1024,
        &atoms_b,
        &nodes_b,
    );
    peer_b.max_peer_frag_bytes = 2048;

    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
    let payload_bytes = vec![0x5Au8; 4096];
    let mut owner_a = RegionOwner::with_capacity(256, 64);
    let bin_w = owner_a.try_alloc_refc_bin(&payload_bytes).unwrap();
    let idx = owner_a.young_top;
    owner_a.young[idx] = RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(peer_a.peer_slot.0),
        )
        .0,
    );
    owner_a.young[idx + 1] = RawWord((u64::from(gen_b) << 32) | u64::from(lid_b));
    owner_a.young_top = idx + 2;
    let ext_b_w = RawWord::direct(
        dreamvm_core_word::TAG_BOXED,
        dreamvm_core_word::SPACE_YOUNG,
        idx,
    );

    // Queue 3 concurrent 4 KiB fragmented streams (`seq = 1, 2, 3`) and pop ONLY the first
    // fragment (`DIST_FRAG_HEADER`) of each stream!
    let mut first_frags = Vec::new();
    for _ in 0..3 {
        owner_a.with_turn_read(bin_w, |read, pay| {
            peer_a
                .send_dop_send_turn_read(read, ext_b_w, pay.raw(), None, &atoms_a, &nodes_a)
                .unwrap();
        });
        first_frags.push(peer_a.pop_next_wire_frame().unwrap());
        let _ = peer_a.drain_wire_bytes();
    }

    // Stream 1 & Stream 2 fit inside `max_peer_frag_bytes = 2048`, while Stream 3 exceeds it!
    peer_b
        .feed_wire_bytes(&first_frags[0], &atoms_b, &nodes_b, &dir_b)
        .expect("frag header 1 fits cap");
    assert!(peer_b.inflight_fragment_bytes() > 0);
    peer_b
        .feed_wire_bytes(&first_frags[1], &atoms_b, &nodes_b, &dir_b)
        .expect("frag header 2 fits cap");
    let third = peer_b.feed_wire_bytes(&first_frags[2], &atoms_b, &nodes_b, &dir_b);
    assert_eq!(
        third.err(),
        Some(CoreDistErr::Decode(EtfDecodeErr::SystemLimit))
    );

    // `on_nodedown` must evict all abandoned in-flight fragment buffers cleanly (`0` bytes retained)!
    assert_eq!(peer_b.stream_table.inflight_count(), 2);
    assert_eq!(peer_b.reassembler.inflight_count(), 0);
    assert_eq!(peer_b.inflight_fragment_streams(), 2);
    let _ = peer_b.on_nodedown(&dir_b, &atoms_b, Some(NodeDownReason::ConnectionClosed));
    assert_eq!(peer_b.inflight_fragment_streams(), 0);
    assert_eq!(peer_b.inflight_fragment_bytes(), 0);
}

#[test]
fn buffered_fragment_aggregate_refusal_preserves_existing_sequences() {
    let atoms = AtomTable::with_bootstrap();
    let nodes = NodeIdentityTable::new();
    let mut peer = CoreDistPeer::with_fragment_size(
        VmIdentity::new(&atoms, "local@localhost", 1),
        "peer@localhost",
        1,
        DFlags::default(),
        1024,
        &atoms,
        &nodes,
    );
    peer.max_peer_frag_bytes = 28;
    let frame = |tag, seq: u64, remaining: u64, body: &[u8]| {
        let mut wire = u32::try_from(18 + body.len())
            .unwrap()
            .to_be_bytes()
            .to_vec();
        wire.extend_from_slice(&[131, tag]);
        wire.extend_from_slice(&seq.to_be_bytes());
        wire.extend_from_slice(&remaining.to_be_bytes());
        wire.extend_from_slice(body);
        wire
    };
    for seq in 1..=2 {
        let start = frame(b'E', seq, 2, &[0; 10]);
        assert!(
            peer.extract_wire_frames(&start, &atoms)
                .unwrap()
                .0
                .is_empty()
        );
    }
    let refused = frame(b'F', 1, 1, &[0; 9]);
    assert_eq!(
        peer.extract_wire_frames(&refused, &atoms).err(),
        Some(CoreDistErr::Decode(EtfDecodeErr::SystemLimit))
    );
    assert_eq!(peer.inflight_fragment_streams(), 2);
    assert_eq!(
        peer.extract_wire_frames(&frame(b'F', 2, 1, &[0]), &atoms)
            .unwrap()
            .0
            .len(),
        1
    );
    assert_eq!(
        peer.extract_wire_frames(&refused, &atoms).unwrap().0.len(),
        1
    );
}

/// A sender's signals reach the peer in send order: a small message queued after
/// a fragmented one is written after all of its fragments, as OTP's FIFO dist
/// queue writes them; only heartbeat ticks go first.
#[test]
fn small_frames_never_pass_an_earlier_fragmented_message() {
    let mut queue = dreamvm_cluster::core_dist::FairPeerTxQueue::new();
    queue
        .push_dist_frames(vec![vec![1], vec![2], vec![3]], false)
        .unwrap();
    queue.push_dist_frames(vec![vec![4]], false).unwrap();
    queue.push_tick();
    let order: Vec<Vec<u8>> = std::iter::from_fn(|| queue.pop_next_wire_frame()).collect();
    let bodies: Vec<&[u8]> = order.iter().map(|w| &w[4..]).collect();
    assert_eq!(bodies, [&[][..], &[1], &[2], &[3], &[4]]);
}

/// The opcode of the one event a decoded frame produced.
fn single_event_opcode(events: &[CoreDistEvent]) -> Option<u8> {
    match events {
        [CoreDistEvent::Delivered { opcode, .. } | CoreDistEvent::TargetNotFound { opcode }] => {
            Some(*opcode)
        }
        _ => None,
    }
}

/// `dist.c` (`erts_net_message`) binds a control message's source to the carrying
/// connection by node name: a source pid of another node is an invalid message,
/// while one of the peer's earlier incarnation is accepted. A `DOP_LINK` to a pid
/// of this node's earlier incarnation is answered with a `noproc` exit.
#[test]
fn link_sources_bind_to_the_peer_name_and_stale_targets_answer_noproc() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let dflags = DFlags::default();
    let id_b = VmIdentity::new(&atoms_b, "beta@localhost", 7);
    let mut peer_b = CoreDistPeer::new(id_b, "alpha@localhost", 1, dflags, &atoms_b, &nodes_b);
    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let _actor_b = make_actor(pid_b);
    let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
    let id_ser_b = (u64::from(gen_b) << 32) | u64::from(lid_b);

    // A sender whose frames claim `gamma`, carried by beta's connection to alpha.
    let sender = |name: &str, creation: u32| {
        CoreDistPeer::new(
            VmIdentity::new(&atoms_a, name, creation),
            "beta@localhost",
            7,
            dflags,
            &atoms_a,
            &nodes_a,
        )
    };
    let mut spoof = sender("gamma@localhost", 1);
    let beta_on_a = spoof.peer_slot;
    spoof
        .send_dop_link(pid_a, beta_on_a, id_ser_b, &atoms_a, &nodes_a)
        .unwrap();
    let refused = peer_b.feed_wire_bytes(&spoof.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b);
    assert!(
        matches!(
            refused,
            Err(CoreDistErr::PeerSourceMismatch { ref expected, ref actual })
                if expected == "alpha@localhost" && actual == "gamma@localhost"
        ),
        "a source of another node must be refused: {refused:?}"
    );

    // alpha's earlier incarnation is still alpha.
    let mut earlier = sender("alpha@localhost", 2);
    earlier
        .send_dop_link(pid_a, earlier.peer_slot, id_ser_b, &atoms_a, &nodes_a)
        .unwrap();
    let accepted = peer_b
        .feed_wire_bytes(&earlier.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .expect("a source of the peer's earlier incarnation is accepted");
    assert_eq!(single_event_opcode(&accepted.events), Some(DOP_LINK));

    // A link to beta's earlier incarnation (creation 6) names no process.
    let mut current = sender("alpha@localhost", 1);
    let beta_earlier = nodes_a.intern("beta@localhost", 6);
    current
        .send_dop_link(pid_a, beta_earlier, id_ser_b, &atoms_a, &nodes_a)
        .unwrap();
    let stale = peer_b
        .feed_wire_bytes(&current.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .expect("a stale link target keeps the connection");
    assert_eq!(single_event_opcode(&stale.events), Some(DOP_LINK));
    assert!(matches!(
        stale.events.as_slice(),
        [CoreDistEvent::TargetNotFound { .. }]
    ));
    let answer = current
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .expect("decode the noproc answer");
    assert_eq!(answer.frames_decoded, 1);
    assert_eq!(single_event_opcode(&answer.events), Some(DOP_PAYLOAD_EXIT));
}

/// A `DOP_GROUP_LEADER` naming a member of this node's earlier incarnation is
/// discarded and the connection stays up (`dist.c` drops the signal).
#[test]
fn a_group_leader_signal_for_an_earlier_incarnation_keeps_the_connection() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let dflags = DFlags::default();
    let mut peer_a = CoreDistPeer::new(
        VmIdentity::new(&atoms_a, "alpha@localhost", 1),
        "beta@localhost",
        7,
        dflags,
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        VmIdentity::new(&atoms_b, "beta@localhost", 7),
        "alpha@localhost",
        1,
        dflags,
        &atoms_b,
        &nodes_b,
    );
    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let _actor_b = make_actor(pid_b);
    let (_, gen_b, lid_b) = pid_b.as_pid().unwrap();
    let id_ser_b = (u64::from(gen_b) << 32) | u64::from(lid_b);

    // beta's earlier incarnation (creation 6).
    let beta_earlier = nodes_a.intern("beta@localhost", 6);
    let empty = DetachedEtfSlab::new();
    peer_a
        .send_dop_group_leader_turn_read(
            pid_a,
            &empty.as_turn_read(),
            pid_a,
            beta_earlier,
            id_ser_b,
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    let stale = peer_b
        .feed_wire_bytes(&peer_a.drain_wire_bytes(), &atoms_b, &nodes_b, &dir_b)
        .expect("a stale group-leader target keeps the connection");
    assert!(
        matches!(
            stale.events.as_slice(),
            [CoreDistEvent::TargetNotFound {
                opcode: DOP_GROUP_LEADER
            }]
        ),
        "{:?}",
        stale.events
    );
}

/// `exit(Alias, Reason)` to a process alias on another node travels as
/// `DOP_ALTACT_SIG_SEND` with the alias and exit flags (`erts_dsig_send_exit2`).
/// The alias's owner traps it as an `exit/2` from the remote sender, while the
/// alias is active; an alias no process has is dropped with the connection kept.
#[test]
fn an_exit_through_a_remote_alias_reaches_its_owner_from_the_sender() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );
    let dflags = DFlags::default();
    let mut peer_a = CoreDistPeer::new(
        VmIdentity::new(&atoms_a, "alpha@localhost", 1),
        "beta@localhost",
        1,
        dflags,
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        VmIdentity::new(&atoms_b, "beta@localhost", 1),
        "alpha@localhost",
        1,
        dflags,
        &atoms_b,
        &nodes_b,
    );
    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let mut actor_a = make_actor(pid_a);
    actor_a.hot.trap_exit = true;
    let mut wheel_a = LocalTimerWheel::new(1);
    let empty = DetachedEtfSlab::new();
    let reason = RawWord::atom(atoms_b.intern("custom_alias_reason"));

    let alias_id = pack_alias_ref_id_for_pid(pid_a, false, false);
    actor_a.register_alias(alias_id);
    let alias = RemoteWireRef::new3(
        peer_b.peer_slot,
        dreamvm_core_word::local_ref_numbers(0, alias_id),
    );
    peer_b
        .send_dop_altact_alias_exit(
            pid_b,
            alias,
            &empty.as_turn_read(),
            reason,
            &atoms_b,
            &nodes_b,
        )
        .unwrap();
    let delivered = peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert!(matches!(
        delivered.events.as_slice(),
        [CoreDistEvent::Delivered { opcode, .. }] if *opcode == DOP_ALTACT_SIG_SEND
    ));
    drain_actor_signals(&mut actor_a, &dir_a, &mut wheel_a);
    let mut head = actor_a.hot.msg_head;
    let mut cursor = actor_a.hot.save_cursor;
    let exit = actor_a
        .exec
        .mailbox
        .pop_front(&mut head, &mut cursor)
        .expect("the trapped exit");
    actor_a.exec.heap.with_turn_read(exit, |read, bw| {
        assert_eq!(read.tuple_arity(bw), Some(3));
        let tag = read.tuple_element_1based(bw, 1).unwrap().raw();
        assert_eq!(
            atoms_a.resolve(tag.as_atom().unwrap()).as_deref(),
            Some("EXIT")
        );
        // `From` is the sender on beta, not a local word standing for its node.
        let from = read.tuple_element_1based(bw, 2).unwrap().raw();
        assert!(
            from.as_pid().is_none() && from.as_atom().is_none(),
            "{from:?}"
        );
        let why = read.tuple_element_1based(bw, 3).unwrap().raw();
        assert_eq!(
            atoms_a.resolve(why.as_atom().unwrap()).as_deref(),
            Some("custom_alias_reason")
        );
    });

    // An alias its owner does not hold is dropped, and the connection stays up.
    let inactive = RemoteWireRef::new3(
        peer_b.peer_slot,
        dreamvm_core_word::local_ref_numbers(0, pack_alias_ref_id_for_pid(pid_a, true, false)),
    );
    peer_b
        .send_dop_altact_alias_exit(
            pid_b,
            inactive,
            &empty.as_turn_read(),
            reason,
            &atoms_b,
            &nodes_b,
        )
        .unwrap();
    peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .expect("an inactive alias keeps the connection");
    drain_actor_signals(&mut actor_a, &dir_a, &mut wheel_a);
    assert!(
        actor_a
            .exec
            .mailbox
            .pop_front(&mut head, &mut cursor)
            .is_none()
    );
}

#[test]
fn three_lane_fair_scheduler_interleaves_small_rpc_round_robins_frags_and_syncs_with_otp29() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        2,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );

    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        2,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let id_a = VmIdentity::new(&atoms_a, "fair_a@127.0.0.1", 1);
    let id_b = VmIdentity::new(&atoms_b, "fair_b@127.0.0.1", 1);
    let mut peer_a = CoreDistPeer::new(
        id_a,
        "fair_b@127.0.0.1",
        1,
        DFlags::default(),
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        id_b,
        "fair_a@127.0.0.1",
        1,
        DFlags::default(),
        &atoms_b,
        &nodes_b,
    );

    let (_, pid_p1, _) = dir_a.reserve_pid_on(0);
    let (_, pid_p2, _) = dir_a.reserve_pid_on(0);
    let (_, pid_p3, _) = dir_a.reserve_pid_on(1);

    let (_, pid_sink, _) = dir_b.reserve_pid_on(0);
    let mut sink_actor = make_actor(pid_sink);
    let mut wheel_b = LocalTimerWheel::new(1);
    let sink_name_a = atoms_a.intern("fair_sink");
    let sink_name_b = atoms_b.intern("fair_sink");
    assert!(dir_b.register_name(sink_name_b, pid_sink));

    // Build payloads on `owner_a`:
    // - P1 msg 1: `{p1_bulk, <<1 MiB>>}` (~17 fragments)
    // - P1 msg 2 (follow-up from same P1): `{p1_followup, after_bulk_atom}`
    // - P2 small RPC: `{p2_small_rpc, fast_lane_atom}`
    // - P3 msg 1: `{p3_bulk, <<512 KiB>>}` (~9 fragments)
    let mut owner_a = RegionOwner::with_capacity(4096, 512);
    let p1_bytes: Vec<u8> = (0..(1024 * 1024)).map(|i| (i % 251) as u8).collect();
    let p3_bytes: Vec<u8> = (0..(512 * 1024)).map(|i| ((i * 7) % 253) as u8).collect();

    let p1_bin = owner_a.try_alloc_refc_bin(&p1_bytes).unwrap();
    let p1_bulk = owner_a
        .try_alloc_tuple2(RawWord::atom(atoms_a.intern("p1_bulk")), p1_bin)
        .unwrap();
    let p1_follow = owner_a
        .try_alloc_tuple2(
            RawWord::atom(atoms_a.intern("p1_followup")),
            RawWord::atom(atoms_a.intern("after_bulk_atom")),
        )
        .unwrap();
    let p2_rpc = owner_a
        .try_alloc_tuple2(
            RawWord::atom(atoms_a.intern("p2_small_rpc")),
            RawWord::atom(atoms_a.intern("fast_lane_atom")),
        )
        .unwrap();
    let p3_bin = owner_a.try_alloc_refc_bin(&p3_bytes).unwrap();
    let p3_bulk = owner_a
        .try_alloc_tuple2(RawWord::atom(atoms_a.intern("p3_bulk")), p3_bin)
        .unwrap();

    // Enqueue P1 bulk, P1 follow-up, P2 small RPC, P3 bulk, and a Lane 0 tick!
    owner_a.with_turn_read(p1_bulk, |read, w| {
        peer_a
            .send_dop_reg_send_turn_read(
                read,
                pid_p1,
                sink_name_a,
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });
    owner_a.with_turn_read(p1_follow, |read, w| {
        peer_a
            .send_dop_reg_send_turn_read(
                read,
                pid_p1,
                sink_name_a,
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });
    owner_a.with_turn_read(p2_rpc, |read, w| {
        peer_a
            .send_dop_reg_send_turn_read(
                read,
                pid_p2,
                sink_name_a,
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });
    owner_a.with_turn_read(p3_bulk, |read, w| {
        peer_a
            .send_dop_reg_send_turn_read(
                read,
                pid_p3,
                sink_name_a,
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });
    peer_a.queue_heartbeat_tick();
    assert_eq!(peer_a.tx_queue.active_stream_count(), 2);

    let mut frames = Vec::new();
    while let Some(f) = peer_a.pop_next_wire_frame() {
        frames.push(f);
    }

    // 1. Frame 0 is Lane 0 tick `[0, 0, 0, 0]`.
    assert_eq!(frames[0], [0, 0, 0, 0]);
    // 2. Next 3 frames are Lane 1: P1 `'E'`, P2 `'D'` small RPC (interleaved ahead of ALL `'F'`!), P3 `'E'`.
    assert_eq!(frames[1][5], b'E', "P1 frag header first in Lane 1");
    assert_eq!(
        frames[2][5], b'D',
        "P2 small RPC must interleave in Lane 1 ahead of P1's 16 continuation fragments"
    );
    assert_eq!(frames[3][5], b'E', "P3 frag header third in Lane 1");
    // 3. Lane 2 round-robins 1 `'F'` fragment from P1 (`seq_id = 1`) and 1 `'F'` from P3 (`seq_id = 2`)!
    assert_eq!(frames[4][5], b'F');
    assert_eq!(frames[5][5], b'F');
    let seq_f4 = u64::from_be_bytes(frames[4][6..14].try_into().unwrap());
    let seq_f5 = u64::from_be_bytes(frames[5][6..14].try_into().unwrap());
    assert_ne!(
        seq_f4, seq_f5,
        "Lane 2 must round-robin 1 x 64 KiB continuation fragment per stream"
    );
    // 4. The very last frame is P1's small follow-up `'D'` (held until P1's 1 MiB stream completed!).
    assert_eq!(
        frames.last().unwrap()[5],
        b'D',
        "P1 follow-up must not pass P1's earlier fragmented message"
    );

    let full_wire: Vec<u8> = frames.concat();
    let poll = peer_b
        .feed_wire_bytes(&full_wire, &atoms_b, &nodes_b, &dir_b)
        .expect("interleaved 3-lane wire stream decodes with 0 UnknownCacheSlot errors");
    assert_eq!(poll.ticks_received, 1);
    assert_eq!(poll.frames_decoded, 4);

    drain_actor_signals(&mut sink_actor, &dir_b, &mut wheel_b);
    let mut mh = sink_actor.hot.msg_head;
    let mut sc = sink_actor.hot.save_cursor;
    let mut tags = Vec::new();
    while let Some(msg) = sink_actor.exec.mailbox.pop_front(&mut mh, &mut sc) {
        let tag = sink_actor
            .exec
            .heap
            .with_turn_read(msg, |read, bw| {
                let tw = read.tuple_element_1based(bw, 1).unwrap().raw();
                atoms_b.resolve(tw.as_atom().unwrap()).unwrap()
            })
            .unwrap();
        tags.push(tag);
    }
    assert_eq!(
        tags,
        vec!["p2_small_rpc", "p3_bulk", "p1_bulk", "p1_followup"],
        "P2 small RPC arrives first, shorter P3 stream second, P1 bulk third, and P1 follow-up strictly after P1 bulk"
    );

    // Differential check against pinned OTP 29 `erl`: feed the exact interleaved wire bytes
    // into an Erlang `DIST_HEADER` / `DIST_FRAG_HEADER` / `DIST_FRAG_CONT` validator (`< /dev/null`)!
    if let Some(otp) = discover_otp() {
        let erl = otp.executable("erl").expect("erl");
        let wire_path = std::env::temp_dir().join(format!(
            "dreamvm_fair_frag_{}_{}.bin",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&wire_path, &full_wire).unwrap();
        let eval_expr = format!(
            r#"
            {{ok, Bin}} = file:read_file("{}"),
            Parse = fun Loop(<<>>, Ticks, Msgs, Frags) ->
                            {{Ticks, lists:reverse(Msgs), maps:size(Frags)}};
                        Loop(<<0:32/big, Rest/binary>>, Ticks, Msgs, Frags) ->
                            Loop(Rest, Ticks + 1, Msgs, Frags);
                        Loop(<<Len:32/big, Body:Len/binary, Rest/binary>>, Ticks, Msgs, Frags) ->
                            case Body of
                                <<131, $D, _/binary>> ->
                                    Loop(Rest, Ticks, [d | Msgs], Frags);
                                <<131, $E, Seq:64/big, FragId:64/big, Tail/binary>> ->
                                    Loop(Rest, Ticks, Msgs, Frags#{{Seq => {{FragId - 1, [Tail]}}}});
                                <<131, $F, Seq:64/big, 1:64/big, Tail/binary>> ->
                                    {{1, Parts}} = maps:get(Seq, Frags),
                                    _Joined = iolist_to_binary(lists:reverse([Tail | Parts])),
                                    Loop(Rest, Ticks, [{{e_done, Seq}} | Msgs], maps:remove(Seq, Frags));
                                <<131, $F, Seq:64/big, FragId:64/big, Tail/binary>> ->
                                    {{FragId, Parts}} = maps:get(Seq, Frags),
                                    Loop(Rest, Ticks, Msgs, Frags#{{Seq => {{FragId - 1, [Tail | Parts]}}}})
                            end
                    end,
            {{1, [d, {{e_done, _}}, {{e_done, _}}, d], 0}} = Parse(Bin, 0, [], #{{}}),
            io:format("OTP_FRAG_OK~n"),
            halt(0).
            "#,
            wire_path.display()
        );
        let out = Command::new(erl)
            .stdin(Stdio::null())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args(["-noshell", "-eval", &eval_expr])
            .output()
            .expect("run OTP erl frag check");
        let _ = std::fs::remove_file(&wire_path);
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("OTP_FRAG_OK"),
            "OTP erl rejected interleaved frames: stdout={}, stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn etf_stream_decoder_prime_chunk_splits_champ_hamt_and_early_drop_reg_send() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let mut peer_a = CoreDistPeer::with_fragment_size(
        VmIdentity::new(&atoms_a, "stream_a@127.0.0.1", 1),
        "stream_b@127.0.0.1",
        1,
        DFlags::default(),
        4096,
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::with_fragment_size(
        VmIdentity::new(&atoms_b, "stream_b@127.0.0.1", 1),
        "stream_a@127.0.0.1",
        1,
        DFlags::default(),
        4096,
        &atoms_b,
        &nodes_b,
    );

    let (_, pid_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_b, _) = dir_b.reserve_pid_on(0);
    let mut actor_b = make_actor(pid_b);
    let mut wheel_b = LocalTimerWheel::new(1);
    assert!(dir_b.register_name(atoms_b.intern("live_target"), pid_b));

    // 1. Early-drop pre-filter: send a `64 KiB` multi-fragment `DOP_REG_SEND` to an unregistered
    //    name `'unregistered_ghost'`, introducing new cached atoms in its `'E'` header, followed
    //    by a live message that hits those cached atoms!
    let mut owner_a = RegionOwner::with_capacity(8192, 1024);
    let ghost_bin = owner_a.try_alloc_refc_bin(&vec![0xCCu8; 65_536]).unwrap();
    let shared_atom_a = RawWord::atom(atoms_a.intern("cached_across_discarded_stream"));
    let ghost_msg = owner_a.try_alloc_tuple2(shared_atom_a, ghost_bin).unwrap();
    owner_a.with_turn_read(ghost_msg, |read, w| {
        peer_a
            .send_dop_reg_send_turn_read(
                read,
                pid_a,
                atoms_a.intern("unregistered_ghost"),
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });

    let first_ghost_frag = peer_a.pop_next_wire_frame().unwrap();
    let rest_ghost_wire = peer_a.drain_wire_bytes();
    peer_b
        .feed_wire_bytes(&first_ghost_frag, &atoms_b, &nodes_b, &dir_b)
        .expect("feed ghost frag header");
    // Early-drop pre-filter entered `discard_only` mode immediately after control-tuple decode!
    assert_eq!(
        peer_b.inflight_fragment_bytes(),
        0,
        "discarded DOP_REG_SEND must retain 0 buffered payload bytes across continuation fragments"
    );
    let ghost_done = peer_b
        .feed_wire_bytes(&rest_ghost_wire, &atoms_b, &nodes_b, &dir_b)
        .expect("finish discarded ghost stream");
    assert_eq!(ghost_done.frames_decoded, 1);
    assert!(matches!(
        ghost_done.events.as_slice(),
        [CoreDistEvent::TargetNotFound { opcode }] if *opcode == DOP_REG_SEND
    ));

    // 2. Rich CHAMP `HAMT` (> 32 entries) + `RefcBin` + `FlatMap` + `Float` + `Pid` streamed
    //    in 13-byte prime chunks across `4 KiB` fragments, reusing `shared_atom_a` from `InAtomCache`!
    let mut champ_pairs = Vec::with_capacity(40);
    for i in 0..40i64 {
        let k = RawWord::atom(atoms_a.intern(&format!("champ_key_{i:02}")));
        let v = RawWord::small(i * 100 + 7);
        champ_pairs.push((k, v));
    }
    let (champ_map, flt) = owner_a
        .with_heap_mut(|h| {
            let m = dreamvm_core_heap::hamt::alloc_hamt_from_pairs(h, None, &champ_pairs);
            let f = h.alloc_float(3.125);
            (m, f)
        })
        .unwrap()
        .0;
    let big_bin_data: Vec<u8> = (0..19_999).map(|i| (i % 251) as u8).collect();
    let big_bin = owner_a.try_alloc_refc_bin(&big_bin_data).unwrap();
    let rich_msg = owner_a
        .try_alloc_tuple(&[shared_atom_a, champ_map, big_bin, flt, pid_a])
        .unwrap();

    owner_a.with_turn_read(rich_msg, |read, w| {
        peer_a
            .send_dop_reg_send_turn_read(
                read,
                pid_a,
                atoms_a.intern("live_target"),
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });
    let rich_wire = peer_a.drain_wire_bytes();
    let mut decoded_count = 0usize;
    for chunk in rich_wire.chunks(13) {
        let poll = peer_b
            .feed_wire_bytes(chunk, &atoms_b, &nodes_b, &dir_b)
            .expect("13-byte prime chunk feed");
        assert_eq!(
            peer_b.reassembler.inflight_count(),
            0,
            "feed_wire_bytes must never double-buffer in FragmentReassembler"
        );
        decoded_count += poll.frames_decoded;
    }
    assert_eq!(decoded_count, 1);

    drain_actor_signals(&mut actor_b, &dir_b, &mut wheel_b);
    let mut mh = actor_b.hot.msg_head;
    let mut sc = actor_b.hot.save_cursor;
    let delivered = actor_b
        .exec
        .mailbox
        .pop_front(&mut mh, &mut sc)
        .expect("delivered rich message");
    actor_b
        .exec
        .heap
        .with_turn_read(delivered, |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(5));
            let a0 = read.tuple_element_1based(bw, 1).unwrap().raw();
            assert_eq!(
                atoms_b.resolve(a0.as_atom().unwrap()).as_deref(),
                Some("cached_across_discarded_stream")
            );
            let m_w = read.tuple_element_1based(bw, 2).unwrap().raw();
            let pairs = dreamvm_core_heap::term_cmp::collect_map_pairs(read, m_w);
            assert_eq!(pairs.len(), 40);
            let bin_w = read.tuple_element_1based(bw, 3).unwrap().raw();
            let tail = read.space_slice(bin_w.0);
            let idx = bin_w.ptr_index();
            let blen = RawWord::header_payload(tail[idx].0);
            let bid = tail[idx + 1].0 as u32;
            assert_eq!(read.bins().get_slice(bid, blen).unwrap(), &big_bin_data[..]);
        })
        .unwrap();
}

#[test]
fn reg_name_monitored_process_256k_reply_arrives_strictly_before_down_on_exit() {
    let atoms_a = AtomTable::with_bootstrap();
    let nodes_a = NodeIdentityTable::new();
    let dir_a = PidSlotDirectory::new(
        1,
        atoms_a.intern("kill"),
        atoms_a.intern("killed"),
        atoms_a.intern("noproc"),
    );
    let atoms_b = AtomTable::with_bootstrap();
    let nodes_b = NodeIdentityTable::new();
    let dir_b = PidSlotDirectory::new(
        1,
        atoms_b.intern("kill"),
        atoms_b.intern("killed"),
        atoms_b.intern("noproc"),
    );

    let mut peer_a = CoreDistPeer::new(
        VmIdentity::new(&atoms_a, "mon_srv@127.0.0.1", 1),
        "mon_cli@127.0.0.1",
        1,
        DFlags::default(),
        &atoms_a,
        &nodes_a,
    );
    let mut peer_b = CoreDistPeer::new(
        VmIdentity::new(&atoms_b, "mon_cli@127.0.0.1", 1),
        "mon_srv@127.0.0.1",
        1,
        DFlags::default(),
        &atoms_b,
        &nodes_b,
    );

    let (_, pid_srv_a, _) = dir_a.reserve_pid_on(0);
    let (_, pid_other_a, _) = dir_a.reserve_pid_on(0);
    let _actor_srv_a = make_actor(pid_srv_a);
    assert!(dir_a.register_name(atoms_a.intern("monitored_srv"), pid_srv_a));

    let (_, pid_watcher_b, _) = dir_b.reserve_pid_on(0);
    let mut actor_watcher_b = make_actor(pid_watcher_b);
    let mut wheel_b = LocalTimerWheel::new(1);

    // 1. Watcher on node B monitors `{monitored_srv, 'mon_srv@127.0.0.1'}` by registered name!
    peer_b
        .send_dop_monitor_p(
            pid_watcher_b,
            CoreMonitorTarget::RegisteredName {
                name_atom: atoms_b.intern("monitored_srv"),
            },
            99_001,
            None,
            &atoms_b,
            &nodes_b,
        )
        .unwrap();
    peer_a
        .feed_wire_bytes(&peer_b.drain_wire_bytes(), &atoms_a, &nodes_a, &dir_a)
        .unwrap();
    assert_eq!(peer_a.active_inbound_monitor_count(), 1);

    // 2. `pid_srv_a` sends a `256 KiB` fragmented reply (`SenderKey::Pid(pid_srv_a.0)`) and
    //    IMMEDIATELY exits `normal`, while `pid_other_a` queues a small message to `pid_watcher_b`!
    let (sched_wb, gen_wb, lid_wb) = pid_watcher_b.as_pid().unwrap();
    let serial_wb = (u32::from(sched_wb) << 14) | u32::from(gen_wb);

    let mut owner_a = RegionOwner::with_capacity(4096, 512);
    let hdr_ext_wb = RawWord(
        dreamvm_core_word::HeaderWord::new(
            dreamvm_core_word::HeaderSubtag::ExternalId,
            dreamvm_core_heap::etf_wire::EXT_KIND_PID,
            u64::from(peer_a.peer_slot.0),
        )
        .0,
    );
    let pay_ext_wb = RawWord((u64::from(serial_wb) << 32) | u64::from(lid_wb));
    let idx = owner_a.young_top;
    owner_a.young[idx] = hdr_ext_wb;
    owner_a.young[idx + 1] = pay_ext_wb;
    owner_a.young_top = idx + 2;
    let ext_wb_young = RawWord::direct(
        dreamvm_core_word::TAG_BOXED,
        dreamvm_core_word::SPACE_YOUNG,
        idx,
    );

    let reply_bytes: Vec<u8> = (0..(256 * 1024)).map(|i| ((i * 7) % 251) as u8).collect();
    let reply_bin = owner_a.try_alloc_refc_bin(&reply_bytes).unwrap();
    let srv_reply = owner_a
        .try_alloc_tuple2(RawWord::atom(atoms_a.intern("srv_reply_256k")), reply_bin)
        .unwrap();
    let other_msg = owner_a
        .try_alloc_tuple2(
            RawWord::atom(atoms_a.intern("other_fast_msg")),
            RawWord::small(1),
        )
        .unwrap();

    owner_a.with_turn_read(srv_reply, |read, w| {
        peer_a
            .send_dop_send_from_turn_read(
                dreamvm_cluster::SenderKey::Pid(pid_srv_a.0),
                read,
                ext_wb_young,
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });
    let normal_slab = DetachedEtfSlab::new();
    let (_, mon_notified) = peer_a
        .notify_local_process_exit(
            pid_srv_a,
            &normal_slab.as_turn_read(),
            RawWord::atom(atoms_a.intern("normal")),
            None,
            &mut Vec::new(),
            &atoms_a,
            &nodes_a,
        )
        .unwrap();
    assert_eq!(mon_notified, 1);

    owner_a.with_turn_read(other_msg, |read, w| {
        peer_a
            .send_dop_send_from_turn_read(
                dreamvm_cluster::SenderKey::Pid(pid_other_a.0),
                read,
                ext_wb_young,
                w.raw(),
                None,
                &atoms_a,
                &nodes_a,
            )
            .unwrap();
    });

    // 3. Drain fair interleaved wire frames and deliver into `peer_b`!
    let wire = peer_a.drain_wire_bytes();
    peer_b
        .feed_wire_bytes(&wire, &atoms_b, &nodes_b, &dir_b)
        .unwrap();
    drain_actor_signals(&mut actor_watcher_b, &dir_b, &mut wheel_b);

    let mut mh = actor_watcher_b.hot.msg_head;
    let mut sc = actor_watcher_b.hot.save_cursor;
    let mut observed_tags = Vec::new();
    while let Some(msg) = actor_watcher_b.exec.mailbox.pop_front(&mut mh, &mut sc) {
        let tag = actor_watcher_b
            .exec
            .heap
            .with_turn_read(msg, |read, bw| {
                let tw = read.tuple_element_1based(bw, 1).unwrap().raw();
                atoms_b.resolve(tw.as_atom().unwrap()).unwrap()
            })
            .unwrap();
        observed_tags.push(tag);
    }
    assert_eq!(
        observed_tags,
        vec!["other_fast_msg", "srv_reply_256k", "DOWN"],
        "Unrelated small send bypasses 256 KiB stream, while {{RegName, Node}} 'DOWN' strictly waits behind dying PID's 256 KiB reply"
    );
}
