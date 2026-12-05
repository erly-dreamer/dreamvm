#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! `PidSlot` mailbox, `SchedulerDoorbell`, and `PortTable` stress and fixture tests.
//!
//! 1. Sampled producer/consumer interleavings on one `PidSlot` and multi-producer envelope
//!    conservation with strict per-producer FIFO. Consumers recheck the inbox after timed
//!    parks, so these tests check delivery, not that every notification wakes a parker.
//! 2. Repeated reserve/release and open/close cycles past the 14-bit generation range,
//!    checking that the immediately previous `Pid` or `Port` is stale.
//! 3. The simulated TCP driver's synchronous `port_command` path, `Partial`/`WouldBlock`
//!    byte accounting, `NOSUSPEND`, `FORCE` FIFO bytes, busy-waiter resumption, the
//!    configured table and buffer limits, and per-home wake counters.
//! 4. Concurrent `connect_owner` transfers between two homes racing active packet pushes,
//!    checking that the summed owner message count equals the pushed packet count.
//! 5. A selected-outcome comparison of port monitor, connect, close, and nosuspend results
//!    between the pinned OTP (live port) and `PortTable` with the simulated driver.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use dreamvm_core_actor::io_port_driver::{
    ActiveMode, DirectoryIoTrapHost, LocalIoTrapHost, LocalPortEvent, MAX_PORT_BUFFER_BYTES,
    MAX_PORTS, PORT_CMD_FLAG_FORCE, PORT_CMD_FLAG_INET_REPLY, PORT_CMD_FLAG_NOSUSPEND, PortAtomIds,
    PortCmdResult, PortConfig, PortDriver, PortDriverKind, PortError, PortPacketFormat, PortTable,
    SyncWriteOutcome, TcpSocketSimDriver, pack_local_port, unpack_local_port,
};
use dreamvm_core_actor::{
    Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, DetachedTerm, LocalTimerWheel,
    PidSlotDirectory, SignalEnvelope, SignalFoldResult, alloc_kernel_ref_id,
    alloc_local_ref_on_owner, fold_signal_into_actor, read_local_ref_id,
};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_EXIT_UPPER, ATOM_NORMAL, ATOM_OK, ATOM_PORT, HDR_SUBTAG_MASK, HDR_TUPLE,
    RawWord, TAG_TUPLE,
};

fn make_port_atoms() -> PortAtomIds {
    PortAtomIds {
        inet_reply: 100,
        tcp: 101,
        data: 102,
        down: ATOM_DOWN,
        noproc: 104,
        normal: ATOM_NORMAL,
        closed: 105,
        connected: 107,
        trace_ts: 108,
    }
}

#[test]
fn over_limit_framed_port_command_is_rejected_before_receive_trace() {
    let atoms = make_port_atoms();
    let host = LocalIoTrapHost::new(1);
    let owner = RawWord::local_pid(0, 0, 1);
    let table = PortTable::new(1, 8, atoms.noproc, atoms.closed);
    let driver = Arc::new(TcpSocketSimDriver::new());
    let port = table
        .open_port(
            0,
            owner,
            PortDriverKind::TcpSocketSim(Arc::clone(&driver)),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    table
        .set_tracing(
            port,
            None,
            true,
            dreamvm_core_actor::port_trace::flags::RECEIVE,
            owner,
            |_| true,
        )
        .unwrap()
        .unwrap();
    host.take_events();

    assert_eq!(
        table.port_command(port, owner, Some(b"1234567"), 2, 0, &host),
        Err(PortError::SystemLimit)
    );
    assert!(host.take_events().is_empty());
    assert!(driver.take_written_bytes().is_empty());
    assert_eq!(
        table.port_command(port, owner, Some(b"123456"), 2, 0, &host),
        Ok(PortCmdResult::SyncOk)
    );
    assert_eq!(driver.take_written_bytes(), b"\0\x06123456");
}

#[derive(Default)]
struct CallerRecordingDriver {
    calls: Arc<std::sync::Mutex<Vec<DriverCall>>>,
}

type DriverCall = (RawWord, Vec<u8>);

impl PortDriver for CallerRecordingDriver {
    fn driver_name(&self) -> &'static str {
        "caller_recording"
    }

    fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
        unreachable!()
    }

    fn command_from(
        &self,
        caller: RawWord,
        data: &[u8],
        _: &[dreamvm_core_actor::port_trace::PortTracer],
        _: &dyn dreamvm_core_actor::io_port_driver::IoTrapHost,
    ) -> SyncWriteOutcome {
        let mut calls = self.calls.lock().unwrap();
        calls.push((caller, data.to_vec()));
        match calls.len() {
            1 => SyncWriteOutcome::Partial { written: 1 },
            3 => SyncWriteOutcome::WouldBlock,
            _ => SyncWriteOutcome::Completed,
        }
    }

    fn control(&self, _: u32, _: &[u8]) -> Result<Vec<u8>, u32> {
        unreachable!()
    }
    fn call(&self, _: u32, _: &[u8]) -> Result<Vec<u8>, u32> {
        unreachable!()
    }
    fn close(&self) {}
}

#[test]
fn queued_port_command_keeps_caller_only_until_its_first_driver_call() {
    let atoms = make_port_atoms();
    let host = LocalIoTrapHost::new(1);
    let owner = RawWord::local_pid(0, 0, 1);
    let second = RawWord::local_pid(0, 0, 2);
    let table = PortTable::new(1, 64, atoms.noproc, atoms.closed);
    let driver = CallerRecordingDriver::default();
    let calls = Arc::clone(&driver.calls);
    let port = table
        .open_port(
            0,
            owner,
            PortDriverKind::Custom(Box::new(driver)),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    table
        .port_command(port, owner, Some(b"ab"), 0, 0, &host)
        .unwrap();
    table
        .port_command(port, second, Some(b"cd"), 0, 0, &host)
        .unwrap();
    assert_eq!(*calls.lock().unwrap(), [(owner, b"ab".to_vec())]);
    assert_eq!(table.on_io_writable(port, &host), Ok(1));
    assert_eq!(table.on_io_writable(port, &host), Ok(2));
    assert_eq!(
        *calls.lock().unwrap(),
        [
            (owner, b"ab".to_vec()),
            (RawWord::NIL, b"b".to_vec()),
            (second, b"cd".to_vec()),
            (RawWord::NIL, b"cd".to_vec()),
        ]
    );
}

#[test]
fn doorbell_sampled_interleavings_conserve_envelopes_in_producer_fifo() {
    // Part A: 512 producer/consumer pairs whose start delays sample a repeating 7x7 grid;
    // the OS still schedules the threads. Each consumer rechecks the inbox after a timed
    // park, so this checks that the one envelope arrives intact, not that a notification
    // woke the parker.
    let dir = PidSlotDirectory::new(2, 10, 11, 12);
    let (_, pid, slot_idx) = dir.reserve_pid_on(0);
    let slot = dir.shards[0].slot_arc(slot_idx).unwrap();

    for perm in 0..512u64 {
        let dir_p = Arc::clone(&dir);
        let dir_c = Arc::clone(&dir);
        let slot_c = Arc::clone(&slot);
        let barrier = Arc::new(Barrier::new(2));
        let b_p = Arc::clone(&barrier);
        let b_c = Arc::clone(&barrier);

        let prod_spin = (perm % 7) * 8;
        let cons_spin = ((perm / 7) % 7) * 8;

        let prod = thread::spawn(move || {
            b_p.wait();
            for _ in 0..prod_spin {
                core::hint::spin_loop();
            }
            let sent = dir_p.send_signal(
                pid,
                SignalEnvelope::Message {
                    from: RawWord::nil(),
                    payload: DetachedTerm::immediate(RawWord::small(perm as i64)),
                },
            );
            assert!(sent);
        });

        let cons = thread::spawn(move || {
            b_c.wait();
            for _ in 0..cons_spin {
                core::hint::spin_loop();
            }
            let mut drained = Vec::new_in(OriginAlloc::new());
            loop {
                slot_c.drain_into(&mut drained);
                if !drained.is_empty() {
                    break;
                }
                dir_c.shards[0]
                    .doorbell
                    .park_timeout(Duration::from_millis(50));
            }
            assert_eq!(drained.len(), 1);
            match &drained[0] {
                SignalEnvelope::Message {
                    payload: DetachedTerm::Immediate(w),
                    ..
                } => assert_eq!(w.as_small(), Some(perm as i64)),
                other => panic!("unexpected envelope: {other:?}"),
            }
        });

        prod.join().unwrap();
        cons.join().unwrap();
    }

    // Part B: 4 producers send 8,000 envelopes; the consumer sees each producer's sequence
    // in strict order and the exact total. Parks are timed and producers notify on exit,
    // so wake delivery is not what this checks.
    const PRODUCERS: usize = 4;
    const PER_PROD: usize = 2_000;
    let done_producers = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(PRODUCERS);
    for p_id in 0..PRODUCERS {
        let dir_p = Arc::clone(&dir);
        let done_c = Arc::clone(&done_producers);
        handles.push(thread::spawn(move || {
            for seq in 0..PER_PROD {
                let packed = ((p_id as i64) << 32) | (seq as i64);
                assert!(dir_p.send_signal(
                    pid,
                    SignalEnvelope::Message {
                        from: RawWord::nil(),
                        payload: DetachedTerm::immediate(RawWord::small(packed)),
                    },
                ));
                if seq % 128 == 0 {
                    thread::yield_now();
                }
            }
            done_c.fetch_add(1, Ordering::AcqRel);
            dir_p.shards[0].doorbell.notify();
        }));
    }

    let mut seen_per_prod = [0usize; PRODUCERS];
    let mut total = 0usize;
    let mut buf = Vec::new_in(OriginAlloc::new());
    let mut batch = Vec::new_in(OriginAlloc::new());
    while total < PRODUCERS * PER_PROD {
        buf.clear();
        slot.drain_into(&mut buf);
        if buf.is_empty() {
            if done_producers.load(Ordering::Acquire) == PRODUCERS && !slot.has_pending_signals() {
                break;
            }
            dir.shards[0]
                .doorbell
                .park_timeout(Duration::from_millis(5));
            continue;
        }
        core::mem::swap(&mut buf, &mut batch);
        for env in &batch {
            if let SignalEnvelope::Message {
                payload: DetachedTerm::Immediate(w),
                ..
            } = env
            {
                let v = w.as_small().unwrap();
                let p_id = (v >> 32) as usize;
                let seq = (v & 0xFFFF_FFFF) as usize;
                assert_eq!(seen_per_prod[p_id], seq, "per-producer FIFO violated");
                seen_per_prod[p_id] += 1;
                total += 1;
            }
        }
        batch.clear();
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(total, PRODUCERS * PER_PROD);
    dir.release_pid(pid);
}

#[test]
fn reuse_cycles_isolate_previous_pid_and_port_generations() {
    // 1. 17,000 reserve/release cycles on one PidSlot, past the 14-bit generation range
    //    (generation never 0). Each cycle checks that the immediately previous PID is
    //    stale; a PID retained across a full generation cycle is out of scope.
    let dir = PidSlotDirectory::new(1, 10, 11, 12);
    let mut prev_pid: Option<RawWord> = None;
    for cycle in 0..17_000u32 {
        let (_, pid, slot_idx) = dir.reserve_pid_on(0);
        let (_, generation, id) = pid.as_pid().unwrap();
        assert_ne!(generation, 0, "14-bit generation must never be 0");
        assert_eq!(id, slot_idx);
        assert!(dir.is_alive(pid));

        if let Some(old_pid) = prev_pid {
            assert!(!dir.is_alive(old_pid), "stale pid alive at cycle {cycle}");
            assert!(!dir.send_signal(
                old_pid,
                SignalEnvelope::Exit {
                    from: RawWord::nil(),
                    reason: DetachedTerm::immediate(RawWord::atom(10)),
                    linked: false,
                    direct_kill: true,
                    seq_token: None,
                },
            ));
            let slot = dir.shards[0].slot_arc(slot_idx).unwrap();
            assert!(!slot.is_killed(), "stale kill leaked onto new occupant!");
            assert!(!slot.has_pending_signals());
        }
        prev_pid = Some(pid);
        dir.release_pid(pid);
    }

    // 2. 17,000 open/close cycles on port slot 0, past the 14-bit generation range
    //    (`0x3FFF -> 0`), again against the immediately previous port only.
    // A slot's first port has generation 0, so its number is the slot number.
    let table = PortTable::new(MAX_PORTS, MAX_PORT_BUFFER_BYTES, 104, 105);
    let host = LocalIoTrapHost::new(2);
    let owner = RawWord::local_pid(0, 1, 7);
    let watcher = RawWord::local_pid(1, 1, 9);
    let mut prev_port = None;
    let mut stale_ports = Vec::new();

    for cycle in 0..17_000u32 {
        let drv = PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new()));
        let port = table
            .open_port(0, owner, drv, PortConfig::default(), &host)
            .unwrap();
        let (generation, local_id) = unpack_local_port(port).unwrap();
        assert_eq!(local_id, 0, "LIFO freelist must reuse slot 0");
        assert_eq!(
            u32::from(generation),
            cycle & 0x3FFF,
            "slot 0's port generation counts its reuses"
        );
        assert!(table.lookup_probe(port).is_alive());

        if let Some(stale) = prev_port {
            assert!(!table.lookup_probe(stale).is_alive());
            assert_eq!(
                table.port_command(stale, owner, Some(b"stale"), 0, 0, &host),
                Err(PortError::BadArg),
                "stale port command must fail at cycle {cycle}"
            );
            assert_eq!(
                table.connect_owner(stale, owner, watcher, &host),
                Err(PortError::BadArg)
            );
            assert!(!table.monitor_port(stale, watcher, u64::from(cycle) + 1, 0, &host));
        }

        prev_port = Some(port);
        stale_ports.push(port);
        table.close_port(port, ATOM_NORMAL, &host).unwrap();
    }

    // Each stale-port monitor produced exactly one `noproc` DOWN naming its own
    // watcher, reference, and port, in registration order.
    let downs: Vec<_> = host
        .take_events()
        .into_iter()
        .filter_map(|e| match e {
            LocalPortEvent::PortDown {
                watcher_pid,
                mon_ref_id,
                port_word,
                reason_atom,
                ..
            } => Some((watcher_pid, mon_ref_id, port_word, reason_atom)),
            _ => None,
        })
        .collect();
    let expected: Vec<_> = (1..17_000u32)
        .map(|cycle| {
            (
                watcher,
                u64::from(cycle) + 1,
                stale_ports[cycle as usize - 1],
                104,
            )
        })
        .collect();
    assert_eq!(downs, expected);
}

#[test]
fn io_port_driver_sync_path_wouldblock_nosuspend_force_fifo_and_home_wake_counts() {
    let dir = PidSlotDirectory::new(4, 10, 11, 12);
    let atoms = make_port_atoms();
    let host = DirectoryIoTrapHost::new(Arc::clone(&dir), atoms);

    // Owner lives on sched_home = 2; waiter lives on sched_home = 3; homes 0 and 1 are idle.
    let (_, owner_pid, owner_slot_idx) = dir.reserve_pid_on(2);
    let (_, waiter_pid, waiter_slot_idx) = dir.reserve_pid_on(3);
    let owner_slot = dir.shards[2].slot_arc(owner_slot_idx).unwrap();
    let waiter_slot = dir.shards[3].slot_arc(waiter_slot_idx).unwrap();

    let table = PortTable::new(4, 1024, atoms.noproc, atoms.closed);
    let drv = Arc::new(TcpSocketSimDriver::new());
    let cfg = PortConfig {
        high_watermark: 16,
        low_watermark: 8,
        active_mode: ActiveMode::Passive,
        packet_format: PortPacketFormat::TcpPacket,
        emit_inet_reply: true,
    };
    let port = table
        .open_port(
            2,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::clone(&drv)),
            cfg,
            &host,
        )
        .unwrap();

    // 1. Uncontended synchronous path (nothing pending, `Completed`): no trap ticket,
    //    the `open_port` link signal, then `{inet_reply, Port, ok}`.
    let res = table
        .port_command(port, owner_pid, Some(b"hello"), 0, 0, &host)
        .unwrap();
    assert_eq!(res, PortCmdResult::SyncOk);
    assert_eq!(host.active_trap_count(), 0);
    assert_eq!(drv.take_written_bytes(), b"hello");

    let mut owner_msgs = Vec::new_in(OriginAlloc::new());
    owner_slot.drain_into(&mut owner_msgs);
    assert_eq!(owner_msgs.len(), 2);
    assert!(matches!(&owner_msgs[0], SignalEnvelope::Link { from } if *from == port));
    match &owner_msgs[1] {
        SignalEnvelope::Message {
            payload: DetachedTerm::InlineWords { len: 4, words, .. },
            ..
        } => {
            assert_eq!(words[1], RawWord::atom(atoms.inet_reply));
            assert_eq!(words[2], port);
            assert_eq!(words[3], RawWord::atom(ATOM_OK));
        }
        other => panic!("expected inline {{inet_reply, Port, ok}}, got {other:?}"),
    }

    // 2. A 4-byte partial write of 10 bytes leaves 6 pending and counts 4 as output.
    drv.set_write_cap(4);
    let res2 = table
        .port_command(port, owner_pid, Some(b"0123456789"), 0, 0, &host)
        .unwrap();
    assert!(matches!(
        res2,
        PortCmdResult::QueuedAsync {
            pending_bytes: 6,
            ..
        }
    ));
    assert_eq!(host.active_trap_count(), 1);
    let info = table.port_info(port).unwrap();
    assert_eq!(info.output_bytes, 9); // 5 ("hello") + 4 ("0123")
    assert_eq!(info.pending_output_bytes, 6);
    assert!(!info.busy);

    // 3. `WouldBlock` queues 12 more bytes: pending 18 reaches `high_watermark = 16`, so busy.
    drv.set_would_block(true);
    let res3 = table
        .port_command(port, owner_pid, Some(b"ABCDEFGHIJKL"), 0, 0, &host)
        .unwrap();
    assert!(matches!(
        res3,
        PortCmdResult::QueuedAsync {
            pending_bytes: 18,
            ..
        }
    ));
    assert!(table.port_info(port).unwrap().busy);

    // 4. `PORT_CMD_FLAG_NOSUSPEND` returns `BusyFalse` without queuing the caller.
    assert_eq!(
        table
            .port_command(
                port,
                waiter_pid,
                Some(b"drop_me"),
                0,
                PORT_CMD_FLAG_NOSUSPEND,
                &host
            )
            .unwrap(),
        PortCmdResult::BusyFalse
    );
    assert_eq!(table.port_info(port).unwrap().busy_waiter_count, 0);

    // 5. Normal `port_command` on busy port suspends `waiter_pid` in FIFO `busy_waiters`.
    assert_eq!(
        table
            .port_command(port, waiter_pid, Some(b"retry_later"), 0, 0, &host)
            .unwrap(),
        PortCmdResult::BusySuspend
    );
    assert_eq!(table.port_info(port).unwrap().busy_waiter_count, 1);

    // 6. `PORT_CMD_FLAG_FORCE` bypasses busy suspension; its bytes queue behind earlier ones.
    let res_force = table
        .port_command(
            port,
            owner_pid,
            Some(b"XYZ"),
            0,
            PORT_CMD_FLAG_FORCE | PORT_CMD_FLAG_INET_REPLY,
            &host,
        )
        .unwrap();
    assert!(matches!(
        res_force,
        PortCmdResult::QueuedAsync {
            pending_bytes: 21,
            ..
        }
    ));

    // 7. `SystemLimit` from this table's configured limits (1024 buffer bytes, 4 ports),
    //    not the production `MAX_PORT_BUFFER_BYTES` / `MAX_PORTS` values.
    assert_eq!(
        table.port_command(
            port,
            owner_pid,
            Some(&[0u8; 2048]),
            0,
            PORT_CMD_FLAG_FORCE,
            &host
        ),
        Err(PortError::SystemLimit)
    );
    let mut extra_ports = Vec::new();
    for _ in 0..3 {
        let p = table
            .open_port(
                0,
                owner_pid,
                PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
                PortConfig::default(),
                &host,
            )
            .unwrap();
        extra_ports.push(p);
    }
    assert_eq!(
        table.open_port(
            0,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        ),
        Err(PortError::SystemLimit)
    );
    owner_msgs.clear();
    owner_slot.drain_into(&mut owner_msgs);
    assert_eq!(owner_msgs.len(), 3, "3 extra open_port auto-Link signals");

    // 8. Clear `would_block` and drain: exact FIFO bytes, the queued replies, the waiter's
    //    resume, and the host's per-home wake counters (homes 2 and 3 counted, 0 and 1
    //    untouched). Wake counters record notifications; no scheduler runs here.
    let home0_before = host.wake_count_for(0);
    let home1_before = host.wake_count_for(1);
    let home2_before = host.wake_count_for(2);
    let home3_before = host.wake_count_for(3);

    drv.set_would_block(false);
    drv.set_write_cap(usize::MAX);
    let flushed = table.on_io_writable(port, &host).unwrap();
    assert_eq!(flushed, 21);
    assert_eq!(host.active_trap_count(), 0);
    assert!(!table.port_info(port).unwrap().busy);
    assert_eq!(
        drv.take_written_bytes(),
        b"0123456789ABCDEFGHIJKLXYZ",
        "FIFO order across Partial + WouldBlock + FORCE must be exact!"
    );

    assert_eq!(host.wake_count_for(0), home0_before);
    assert_eq!(host.wake_count_for(1), home1_before);
    assert!(
        host.wake_count_for(2) > home2_before,
        "owner home 2 must wake"
    );
    assert!(
        host.wake_count_for(3) > home3_before,
        "waiter home 3 must wake"
    );

    // One `{inet_reply, Port, ok}` from the port per queued command, in command order
    // (the replies are identical, so their order is not distinguishable here).
    owner_msgs.clear();
    owner_slot.drain_into(&mut owner_msgs);
    assert_eq!(owner_msgs.len(), 3, "3 queued inet_reply completions");
    for msg in owner_msgs.iter() {
        match msg {
            SignalEnvelope::Message {
                from,
                payload: DetachedTerm::InlineWords { len: 4, words, .. },
            } => {
                assert_eq!(*from, port);
                assert_eq!(words[1], RawWord::atom(atoms.inet_reply));
                assert_eq!(words[2], port);
                assert_eq!(words[3], RawWord::atom(ATOM_OK));
            }
            other => panic!("expected inline {{inet_reply, Port, ok}}, got {other:?}"),
        }
    }

    let mut waiter_msgs = Vec::new_in(OriginAlloc::new());
    waiter_slot.drain_into(&mut waiter_msgs);
    assert!(
        matches!(&waiter_msgs[..], [SignalEnvelope::PollHome]),
        "busy waiter resumed by one PollHome, got {waiter_msgs:?}"
    );

    // The probe's returned fields (its 16-byte size is a compile-time check in the crate).
    let probe = table.lookup_probe(port);
    assert!(probe.is_alive());
    assert!(!probe.is_busy());
    assert_eq!(probe.pending_bytes(), 0);
    assert_eq!(probe.connected_owner, owner_pid.0);

    let fast_cmd = table
        .port_command(port, owner_pid, Some(b"fast"), 0, 0, &host)
        .unwrap();
    assert_eq!(fast_cmd, PortCmdResult::SyncOk);
    assert_eq!(table.port_info(port).unwrap().pending_output_bytes, 0);

    for p in extra_ports {
        table.close_port(p, atoms.normal, &host).unwrap();
    }
    table.close_port(port, atoms.normal, &host).unwrap();
    dir.release_pid(owner_pid);
    dir.release_pid(waiter_pid);
}

#[test]
fn io_port_driver_connect_owner_races_keep_total_owner_message_count() {
    let dir = PidSlotDirectory::new(4, 10, 11, 12);
    let atoms = make_port_atoms();
    let host = Arc::new(DirectoryIoTrapHost::new(Arc::clone(&dir), atoms));
    let table = Arc::new(PortTable::new(
        MAX_PORTS,
        MAX_PORT_BUFFER_BYTES,
        atoms.noproc,
        atoms.closed,
    ));

    let (_, pid_h0, slot_h0) = dir.reserve_pid_on(0);
    let (_, pid_h3, slot_h3) = dir.reserve_pid_on(3);
    let s0 = dir.shards[0].slot_arc(slot_h0).unwrap();
    let s3 = dir.shards[3].slot_arc(slot_h3).unwrap();

    // A packet buffered while passive reaches the new owner once it sets `ActiveMode::Once`.
    let drv = PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new()));
    let port_once = table
        .open_port(
            0,
            pid_h0,
            drv,
            PortConfig {
                active_mode: ActiveMode::Passive,
                packet_format: PortPacketFormat::TcpPacket,
                ..PortConfig::default()
            },
            host.as_ref(),
        )
        .unwrap();
    table
        .push_inbound_packet(port_once, b"buffered_pkt", host.as_ref())
        .unwrap();
    let w3_before = host.wake_count_for(3);
    table
        .connect_owner(port_once, pid_h0, pid_h3, host.as_ref())
        .unwrap();
    table
        .set_active_mode(port_once, pid_h3, ActiveMode::Once, host.as_ref())
        .unwrap();
    assert!(
        host.wake_count_for(3) > w3_before,
        "set_active_mode with buffered messages must wake Home 3!"
    );
    let mut drained_once = Vec::new_in(OriginAlloc::new());
    s3.drain_into(&mut drained_once);
    assert_eq!(drained_once.len(), 2);
    assert!(matches!(&drained_once[0], SignalEnvelope::Link { from } if *from == port_once));
    assert!(matches!(&drained_once[1], SignalEnvelope::Message { from, .. } if *from == port_once));
    table
        .close_port(port_once, atoms.normal, host.as_ref())
        .unwrap();
    drained_once.clear();
    s0.drain_into(&mut drained_once);
    drained_once.clear();
    s3.drain_into(&mut drained_once);

    // 2,000 `connect_owner` transfers between homes 0 and 3 race 2,000 active packet
    // pushes (`ActiveMode::True`). The consumers count `Message` envelopes only: the final
    // check is that the summed count equals the pushed count, which does not identify
    // individual packets or which owner received each one.
    const TOTAL_PACKETS: usize = 2_000;
    const TRANSFERS: usize = 2_000;
    let drv2 = PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new()));
    let port = table
        .open_port(
            0,
            pid_h0,
            drv2,
            PortConfig {
                active_mode: ActiveMode::True,
                packet_format: PortPacketFormat::TcpPacket,
                ..PortConfig::default()
            },
            host.as_ref(),
        )
        .unwrap();

    let stop_consumers = Arc::new(AtomicBool::new(false));
    let count_h0 = Arc::new(AtomicUsize::new(0));
    let count_h3 = Arc::new(AtomicUsize::new(0));

    let dir0 = Arc::clone(&dir);
    let s0_c = Arc::clone(&s0);
    let stop0 = Arc::clone(&stop_consumers);
    let cnt0 = Arc::clone(&count_h0);
    let c0 = thread::spawn(move || {
        let mut buf = Vec::new_in(OriginAlloc::new());
        loop {
            buf.clear();
            s0_c.drain_into(&mut buf);
            if !buf.is_empty() {
                let msg_cnt = buf
                    .iter()
                    .filter(|e| matches!(e, SignalEnvelope::Message { .. }))
                    .count();
                cnt0.fetch_add(msg_cnt, Ordering::AcqRel);
                continue;
            }
            if stop0.load(Ordering::Acquire) && !s0_c.has_pending_signals() {
                break;
            }
            dir0.shards[0]
                .doorbell
                .park_timeout(Duration::from_millis(2));
        }
    });

    let dir3 = Arc::clone(&dir);
    let s3_c = Arc::clone(&s3);
    let stop3 = Arc::clone(&stop_consumers);
    let cnt3 = Arc::clone(&count_h3);
    let c3 = thread::spawn(move || {
        let mut buf = Vec::new_in(OriginAlloc::new());
        loop {
            buf.clear();
            s3_c.drain_into(&mut buf);
            if !buf.is_empty() {
                let msg_cnt = buf
                    .iter()
                    .filter(|e| matches!(e, SignalEnvelope::Message { .. }))
                    .count();
                cnt3.fetch_add(msg_cnt, Ordering::AcqRel);
                continue;
            }
            if stop3.load(Ordering::Acquire) && !s3_c.has_pending_signals() {
                break;
            }
            dir3.shards[3]
                .doorbell
                .park_timeout(Duration::from_millis(2));
        }
    });

    let t_reader = {
        let table_r = Arc::clone(&table);
        let host_r = Arc::clone(&host);
        thread::spawn(move || {
            for seq in 0..TOTAL_PACKETS {
                let bytes = (seq as u64).to_be_bytes();
                table_r
                    .push_inbound_packet(port, &bytes, host_r.as_ref())
                    .unwrap();
                if seq % 16 == 0 {
                    thread::yield_now();
                }
            }
        })
    };

    let t_transfer = {
        let table_t = Arc::clone(&table);
        let host_t = Arc::clone(&host);
        thread::spawn(move || {
            let mut cur = pid_h0;
            for _ in 0..TRANSFERS {
                let next = if cur == pid_h0 { pid_h3 } else { pid_h0 };
                table_t
                    .connect_owner(port, cur, next, host_t.as_ref())
                    .unwrap();
                cur = next;
            }
        })
    };

    t_reader.join().unwrap();
    t_transfer.join().unwrap();

    // After the threads join, notify both homes until the consumers catch up (bounded),
    // then stop them.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while count_h0.load(Ordering::Acquire) + count_h3.load(Ordering::Acquire) < TOTAL_PACKETS
        && std::time::Instant::now() < deadline
    {
        dir.shards[0].doorbell.notify();
        dir.shards[3].doorbell.notify();
        thread::sleep(Duration::from_millis(1));
    }
    stop_consumers.store(true, Ordering::Release);
    dir.shards[0].doorbell.notify();
    dir.shards[3].doorbell.notify();
    c0.join().unwrap();
    c3.join().unwrap();

    let got = count_h0.load(Ordering::Acquire) + count_h3.load(Ordering::Acquire);
    assert_eq!(
        got, TOTAL_PACKETS,
        "owner message count {got} differs from pushed packet count {TOTAL_PACKETS}"
    );
    assert!(
        host.wake_count_for(3) >= TRANSFERS / 2,
        "Home 3 must be woken on active connect_owner transfers"
    );

    table.close_port(port, atoms.normal, host.as_ref()).unwrap();
    dir.release_pid(pid_h0);
    dir.release_pid(pid_h3);
}

#[test]
fn io_port_driver_differential_otp29_port_monitor_connect_close_nosuspend() {
    let eval_expr = "\
        Me = self(), \
        P = open_port({spawn, \"/bin/cat\"}, [binary]), \
        R1 = erlang:monitor(port, P), \
        P2 = spawn(fun() -> receive stop -> ok end end), \
        {connected, Me} = erlang:port_info(P, connected), \
        P ! {Me, {connect, P2}}, \
        receive after 20 -> ok end, \
        {connected, P2} = erlang:port_info(P, connected), \
        P ! {P2, close}, \
        DownLive = receive {'DOWN', R1, port, P, normal} -> normal after 1000 -> timeout end, \
        R2 = erlang:monitor(port, P), \
        DownDead = receive {'DOWN', R2, port, P, noproc} -> noproc after 500 -> timeout end, \
        Bad = (catch erlang:port_command(P, <<\"abc\">>, [nosuspend])), \
        P2 ! stop, \
        {ok, L} = gen_tcp:listen(0, [binary, {active, false}, {reuseaddr, true}]), \
        {ok, PortNum} = inet:port(L), \
        {ok, C} = gen_tcp:connect({127,0,0,1}, PortNum, [binary, {active, false}, {sndbuf, 1024}, {high_watermark, 1024}, {low_watermark, 512}]), \
        {ok, A} = gen_tcp:accept(L), \
        Big = binary:copy(<<$x>>, 65536), \
        Loop = fun F(N) -> case erlang:port_command(C, Big, [nosuspend]) of true when N < 500 -> F(N + 1); false -> busy_false; true -> all_sent end end, \
        BusyRes = Loop(0), \
        ok = gen_tcp:close(A), ok = gen_tcp:close(C), ok = gen_tcp:close(L), \
        io:format(\"OTP_PORT_DIFF: ~w ~w ~w ~w~n\", [DownLive, DownDead, element(1, element(2, Bad)), BusyRes]), \
        halt(0).";

    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP installation required");
    otp.require_canonical_beam()
        .expect("canonical C BEAM required");
    let erl = otp.executable("erl").expect("erl executable");
    let mut cmd = Command::new(erl);
    cmd.args([
        "-noshell",
        "-env",
        "ERL_CRASH_DUMP",
        "/dev/null",
        "-eval",
        eval_expr,
    ])
    .stdin(Stdio::null());
    let out = dreamvm_test_toolchain::output_bounded(&mut cmd, Duration::from_secs(60));
    assert!(out.status.success(), "erl failed: {out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("OTP_PORT_DIFF: "))
        .expect("missing OTP_PORT_DIFF line");
    assert_eq!(line, "normal noproc badarg busy_false");

    // The OTP leg above checks one summary of four selected outcomes on a live port; its
    // busy result depends on observed socket backpressure. The DREAM leg checks the
    // matching `PortTable` states and results with a local host stub and the simulated
    // TCP driver.
    let atoms = make_port_atoms();
    let table = PortTable::new(MAX_PORTS, MAX_PORT_BUFFER_BYTES, atoms.noproc, atoms.closed);
    let host = LocalIoTrapHost::new(2);
    let me = RawWord::local_pid(0, 1, 1);
    let p2 = RawWord::local_pid(1, 1, 2);

    let drv = Arc::new(TcpSocketSimDriver::new());
    let port = table
        .open_port(
            0,
            me,
            PortDriverKind::TcpSocketSim(Arc::clone(&drv)),
            PortConfig {
                high_watermark: 1024,
                low_watermark: 512,
                ..PortConfig::default()
            },
            &host,
        )
        .unwrap();
    let r1 = 1001_u64;
    assert!(table.monitor_port(port, me, r1, 0, &host));
    assert_eq!(table.port_info(port).unwrap().connected_owner, me);

    table
        .port_connect_msg(port, me, p2, atoms.connected, &host)
        .unwrap();
    assert_eq!(table.port_info(port).unwrap().connected_owner, p2);

    table
        .port_close_msg(port, p2, atoms.normal, atoms.closed, &host)
        .unwrap();
    let evs = host.take_events();
    assert!(evs.contains(&LocalPortEvent::PortStatus {
        target_pid: me,
        port_word: port,
        status_atom: atoms.connected,
    }));
    assert!(evs.contains(&LocalPortEvent::PortStatus {
        target_pid: p2,
        port_word: port,
        status_atom: atoms.closed,
    }));
    assert!(evs.contains(&LocalPortEvent::PortDown {
        watcher_pid: me,
        mon_ref_id: r1,
        port_word: port,
        name: 0,
        reason_atom: atoms.normal,
    }));

    let r2 = 1002_u64;
    assert!(!table.monitor_port(port, me, r2, 0, &host));
    let evs2 = host.take_events();
    assert!(evs2.contains(&LocalPortEvent::PortDown {
        watcher_pid: me,
        mon_ref_id: r2,
        port_word: port,
        name: 0,
        reason_atom: atoms.noproc,
    }));
    assert_eq!(
        table.port_command(port, p2, Some(b"abc"), 0, PORT_CMD_FLAG_NOSUSPEND, &host),
        Err(PortError::BadArg)
    );

    // A nosuspend command on a busy simulated port returns `BusyFalse`.
    let drv2 = Arc::new(TcpSocketSimDriver::new());
    drv2.set_would_block(true);
    let busy_port = table
        .open_port(
            0,
            me,
            PortDriverKind::TcpSocketSim(drv2),
            PortConfig {
                high_watermark: 1024,
                low_watermark: 512,
                ..PortConfig::default()
            },
            &host,
        )
        .unwrap();
    let _ = table
        .port_command(busy_port, me, Some(&[b'x'; 2048]), 0, 0, &host)
        .unwrap();
    assert_eq!(
        table
            .port_command(
                busy_port,
                me,
                Some(&[b'x'; 64]),
                0,
                PORT_CMD_FLAG_NOSUSPEND,
                &host
            )
            .unwrap(),
        PortCmdResult::BusyFalse
    );
    table.close_port(busy_port, atoms.normal, &host).unwrap();

    // Ensure `pack_local_port` preserves both bitfields cleanly.
    let packed = pack_local_port(12_345, 0xCAFE_BABE);
    assert_eq!(unpack_local_port(packed), Some((12_345, 0xCAFE_BABE)));
}

struct IdleBody;

impl AsyncActorBody for IdleBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::WaitRecv
    }
}

struct ReentrantControlDriver {
    table: Arc<PortTable>,
    port_cell: std::sync::Mutex<Option<RawWord>>,
}

impl PortDriver for ReentrantControlDriver {
    fn driver_name(&self) -> &'static str {
        "reentrant_custom"
    }

    fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
        SyncWriteOutcome::Completed
    }

    fn control(&self, command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        let port = self.port_cell.lock().unwrap().unwrap();
        // Re-enters `PortTable::port_info` from inside `port_control`/`port_call`.
        let info = self.table.port_info(port).expect("live port_info");
        Ok(vec![command as u8, info.links.len() as u8])
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control(command, data)
    }

    fn close(&self) {}
}

fn make_test_actor(pid: RawWord, trap_exit: bool) -> Actor {
    let mut actor = Actor::new_rust_async(pid, Box::new(IdleBody), 256, 64);
    actor.hot.trap_exit = trap_exit;
    actor
}

fn drain_and_fold_signals(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> Option<DetachedTerm> {
    let (sched, _, slot_idx) = actor.hot.pid.as_pid().unwrap();
    let slot = dir.shards[sched as usize].slot_arc(slot_idx).unwrap();
    let mut sigs = Vec::new_in(OriginAlloc::new());
    slot.drain_into(&mut sigs);
    for sig in sigs {
        if let SignalFoldResult::Terminate { reason } =
            fold_signal_into_actor(actor, sig, dir, wheel)
        {
            return Some(reason);
        }
    }
    None
}

fn read_tuple_words(actor: &Actor, tup: RawWord) -> Vec<RawWord> {
    assert_eq!(tup.tag(), TAG_TUPLE);
    actor
        .exec
        .heap
        .with_turn_read(tup, |read, _| {
            let s = read.space_slice(tup.0);
            let idx = tup.ptr_index();
            let hdr = s[idx].0;
            assert_eq!(hdr & HDR_SUBTAG_MASK, HDR_TUPLE);
            let arity = RawWord::header_payload(hdr);
            s[idx + 1..idx + 1 + arity].to_vec()
        })
        .expect("valid tuple on actor heap")
}

#[test]
fn io_port_driver_end_to_end_actor_signal_fold_down_ref_flush_links_and_exit_otp29() {
    let atoms = make_port_atoms();
    let atom_boom = 200_u32;
    let dir = PidSlotDirectory::new(2, 10, 11, atoms.noproc);
    let host = DirectoryIoTrapHost::new(Arc::clone(&dir), atoms);
    let table = Arc::new(PortTable::new(
        MAX_PORTS,
        MAX_PORT_BUFFER_BYTES,
        atoms.noproc,
        atoms.closed,
    ));
    let mut wheel = LocalTimerWheel::new(0);

    // -------------------------------------------------------------------------
    // 1. Folding a port `'DOWN'` with a boxed local reference into the watcher's
    //    mailbox, and the `open_port` link's `'EXIT'` into a trapping owner.
    // -------------------------------------------------------------------------
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let (_, watcher_pid, _) = dir.reserve_pid_on(1);
    let mut owner_actor = make_test_actor(owner_pid, true);
    let mut watcher_actor = make_test_actor(watcher_pid, true);

    let p1 = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    assert!(drain_and_fold_signals(&mut owner_actor, &dir, &mut wheel).is_none());
    assert_eq!(owner_actor.exec.links.as_slice(), &[p1]);
    assert_eq!(table.port_info(p1).unwrap().links, vec![owner_pid]);

    let mon_id_1 = alloc_kernel_ref_id();
    let ref_word_1 = alloc_local_ref_on_owner(&mut watcher_actor.exec.heap, mon_id_1);
    watcher_actor.hot.young_top = watcher_actor.exec.heap.young_used() as u32;
    assert!(
        table
            .monitor_port_ref(p1, &mut watcher_actor, ref_word_1, &host)
            .unwrap()
    );

    table.close_port(p1, atom_boom, &host).unwrap();

    // The folded `{'DOWN', Ref, port, Port, boom}` carries the monitor's own reference.
    assert!(drain_and_fold_signals(&mut watcher_actor, &dir, &mut wheel).is_none());
    let down_msg = watcher_actor
        .exec
        .mailbox
        .pop_front(
            &mut watcher_actor.hot.msg_head,
            &mut watcher_actor.hot.save_cursor,
        )
        .expect("expected port DOWN tuple");
    let down_elems = read_tuple_words(&watcher_actor, down_msg);
    assert_eq!(down_elems.len(), 5);
    assert_eq!(down_elems[0], RawWord::atom(ATOM_DOWN));
    assert_eq!(
        read_local_ref_id(&watcher_actor.exec.heap, down_elems[1]),
        Some(mon_id_1)
    );
    assert_eq!(down_elems[2], RawWord::atom(ATOM_PORT));
    assert_eq!(down_elems[3], p1);
    assert_eq!(down_elems[4], RawWord::atom(atom_boom));

    // The trapping owner drops `p1` from its links and receives `{'EXIT', p1, boom}`.
    assert!(drain_and_fold_signals(&mut owner_actor, &dir, &mut wheel).is_none());
    assert!(owner_actor.exec.links.is_empty());
    let exit_msg = owner_actor
        .exec
        .mailbox
        .pop_front(
            &mut owner_actor.hot.msg_head,
            &mut owner_actor.hot.save_cursor,
        )
        .expect("expected linked port EXIT tuple");
    assert_eq!(
        read_tuple_words(&owner_actor, exit_msg),
        vec![RawWord::atom(ATOM_EXIT_UPPER), p1, RawWord::atom(atom_boom)]
    );

    // -------------------------------------------------------------------------
    // 2. `demonitor_port_flush` removes a port `'DOWN'` already folded into the
    //    watcher's mailbox (the in-flight signal case is a separate test below).
    // -------------------------------------------------------------------------
    let p2 = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    let _ = drain_and_fold_signals(&mut owner_actor, &dir, &mut wheel);
    let mon_id_2 = alloc_kernel_ref_id();
    let ref_word_2 = alloc_local_ref_on_owner(&mut watcher_actor.exec.heap, mon_id_2);
    watcher_actor.hot.young_top = watcher_actor.exec.heap.young_used() as u32;
    assert!(
        table
            .monitor_port_ref(p2, &mut watcher_actor, ref_word_2, &host)
            .unwrap()
    );
    table.close_port(p2, atoms.normal, &host).unwrap();
    let _ = drain_and_fold_signals(&mut owner_actor, &dir, &mut wheel);
    let _ = owner_actor.exec.mailbox.pop_front(
        &mut owner_actor.hot.msg_head,
        &mut owner_actor.hot.save_cursor,
    );

    assert!(drain_and_fold_signals(&mut watcher_actor, &dir, &mut wheel).is_none());
    assert!(
        table
            .demonitor_port_flush(p2, &mut watcher_actor, ref_word_2, true)
            .unwrap(),
        "demonitor([flush]) must flush unread port DOWN tuple"
    );
    assert!(
        watcher_actor
            .exec
            .mailbox
            .pop_front(
                &mut watcher_actor.hot.msg_head,
                &mut watcher_actor.hot.save_cursor
            )
            .is_none(),
        "unread port DOWN must be gone after demonitor([flush])"
    );

    // -------------------------------------------------------------------------
    // 3. `trap_exit = false`: a normal port close keeps the actor alive, an abnormal
    //    close terminates a linked actor, and `unlink_port` cancels the link exit.
    // -------------------------------------------------------------------------
    let (_, worker_pid, _) = dir.reserve_pid_on(1);
    let mut worker_actor = make_test_actor(worker_pid, false);
    let p3 = table
        .open_port(
            1,
            worker_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    assert!(drain_and_fold_signals(&mut worker_actor, &dir, &mut wheel).is_none());
    table.close_port(p3, ATOM_NORMAL, &host).unwrap();
    assert!(
        drain_and_fold_signals(&mut worker_actor, &dir, &mut wheel).is_none(),
        "normal port exit must not terminate trap_exit=false actor"
    );

    let p4 = table
        .open_port(
            1,
            worker_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    assert!(drain_and_fold_signals(&mut worker_actor, &dir, &mut wheel).is_none());
    table.unlink_port(p4, worker_pid, &host).unwrap();
    assert!(drain_and_fold_signals(&mut worker_actor, &dir, &mut wheel).is_none());
    assert!(worker_actor.exec.links.is_empty());
    table.close_port(p4, atom_boom, &host).unwrap();
    assert!(
        drain_and_fold_signals(&mut worker_actor, &dir, &mut wheel).is_none(),
        "unlinked port abnormal exit must not terminate actor"
    );

    let p5 = table
        .open_port(
            1,
            worker_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    assert!(drain_and_fold_signals(&mut worker_actor, &dir, &mut wheel).is_none());
    table.close_port(p5, atom_boom, &host).unwrap();
    let term_reason = drain_and_fold_signals(&mut worker_actor, &dir, &mut wheel)
        .expect("linked abnormal port exit must terminate trap_exit=false actor");
    assert_eq!(term_reason.as_atom(), Some(atom_boom));

    // -------------------------------------------------------------------------
    // 4. `PortTable::link_port` on a dead port answers `NoProc` and sends no signal.
    //    Turning that into the `link/1` BIF's `noproc` error or trapped EXIT belongs to
    //    the BIF layer and is not exercised here.
    // -------------------------------------------------------------------------
    assert_eq!(
        table.link_port(p5, owner_pid, &host),
        Err(PortError::NoProc)
    );
    assert!(drain_and_fold_signals(&mut owner_actor, &dir, &mut wheel).is_none());
    assert!(
        owner_actor
            .exec
            .mailbox
            .pop_front(
                &mut owner_actor.hot.msg_head,
                &mut owner_actor.hot.save_cursor,
            )
            .is_none(),
        "a dead-port link sends no signal"
    );

    let (_, worker2_pid, _) = dir.reserve_pid_on(1);
    let mut worker2_actor = make_test_actor(worker2_pid, false);
    assert_eq!(
        table.link_port(p5, worker2_pid, &host),
        Err(PortError::NoProc)
    );
    assert!(drain_and_fold_signals(&mut worker2_actor, &dir, &mut wheel).is_none());

    // -------------------------------------------------------------------------
    // 5. `on_linked_process_exit`, called directly as the exit hook (the rules of
    //    OTP's `erts_deliver_port_exit`):
    //    - a non-owner `normal` exit keeps the port alive;
    //    - a non-owner abnormal `boom` exit closes the port with `boom`;
    //    - the linked connected owner's `normal` exit closes the port with `normal`.
    // -------------------------------------------------------------------------
    let (_, peer_norm_pid, _) = dir.reserve_pid_on(1);
    let (_, peer_boom_pid, _) = dir.reserve_pid_on(1);
    let p6 = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    let _ = drain_and_fold_signals(&mut owner_actor, &dir, &mut wheel);
    table.link_port(p6, peer_norm_pid, &host).unwrap();
    table.link_port(p6, peer_boom_pid, &host).unwrap();
    let mon_id_6 = alloc_kernel_ref_id();
    assert!(table.monitor_port(p6, watcher_pid, mon_id_6, 0, &host));

    // Non-owner `normal` exit: the port stays alive.
    assert_eq!(
        table.on_linked_process_exit(
            peer_norm_pid,
            &DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
            &host
        ),
        0
    );
    assert!(table.lookup_probe(p6).is_alive());

    // Non-owner `boom` exit: the port closes with `boom`; the owner gets the exact EXIT
    // and the watcher's DOWN carries reason `boom` (only the reason is checked here).
    assert_eq!(
        table.on_linked_process_exit(
            peer_boom_pid,
            &DetachedTerm::immediate(RawWord::atom(atom_boom)),
            &host
        ),
        1
    );
    assert!(!table.lookup_probe(p6).is_alive());
    assert!(drain_and_fold_signals(&mut owner_actor, &dir, &mut wheel).is_none());
    let p6_exit = owner_actor
        .exec
        .mailbox
        .pop_front(
            &mut owner_actor.hot.msg_head,
            &mut owner_actor.hot.save_cursor,
        )
        .unwrap();
    assert_eq!(
        read_tuple_words(&owner_actor, p6_exit),
        vec![RawWord::atom(ATOM_EXIT_UPPER), p6, RawWord::atom(atom_boom)]
    );
    assert!(drain_and_fold_signals(&mut watcher_actor, &dir, &mut wheel).is_none());
    let p6_down = watcher_actor
        .exec
        .mailbox
        .pop_front(
            &mut watcher_actor.hot.msg_head,
            &mut watcher_actor.hot.save_cursor,
        )
        .unwrap();
    assert_eq!(
        read_tuple_words(&watcher_actor, p6_down)[4],
        RawWord::atom(atom_boom)
    );

    // Linked connected owner's `normal` exit: the port closes.
    let (_, temp_owner_pid, _) = dir.reserve_pid_on(0);
    let p7 = table
        .open_port(
            0,
            temp_owner_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    assert_eq!(
        table.on_linked_process_exit(
            temp_owner_pid,
            &DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)),
            &host
        ),
        1
    );
    assert!(!table.lookup_probe(p7).is_alive());

    // -------------------------------------------------------------------------
    // 6. `low_watermark == 0` clears busy once pending output drains to zero, and the
    //    listed operations on a dead port all answer `PortError::BadArg`.
    // -------------------------------------------------------------------------
    let drv_zero = Arc::new(TcpSocketSimDriver::new());
    drv_zero.set_would_block(true);
    let p_zero = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::clone(&drv_zero)),
            PortConfig {
                high_watermark: 8,
                low_watermark: 0,
                ..PortConfig::default()
            },
            &host,
        )
        .unwrap();
    let _ = table
        .port_command(p_zero, owner_pid, Some(&[b'z'; 16]), 0, 0, &host)
        .unwrap();
    assert!(table.port_info(p_zero).unwrap().busy);
    assert_eq!(
        table
            .port_command(p_zero, watcher_pid, Some(b"w"), 0, 0, &host)
            .unwrap(),
        PortCmdResult::BusySuspend
    );
    drv_zero.set_would_block(false);
    assert_eq!(table.on_io_writable(p_zero, &host).unwrap(), 16);
    assert!(
        !table.port_info(p_zero).unwrap().busy,
        "low_watermark == 0 must unbusy when pending_output_bytes drains to 0"
    );
    table.close_port(p_zero, ATOM_NORMAL, &host).unwrap();

    // `close_port`, `connect_owner`, `set_active_mode`, `push_inbound_packet`,
    // `recv_passive`, `port_control`, and `port_call` on the dead port.
    assert_eq!(
        table.close_port(p_zero, ATOM_NORMAL, &host),
        Err(PortError::BadArg)
    );
    assert_eq!(
        table.connect_owner(p_zero, owner_pid, watcher_pid, &host),
        Err(PortError::BadArg)
    );
    assert_eq!(
        table.set_active_mode(p_zero, owner_pid, ActiveMode::True, &host),
        Err(PortError::BadArg)
    );
    assert_eq!(
        table.push_inbound_packet(p_zero, b"x", &host),
        Err(PortError::BadArg)
    );
    assert_eq!(
        table.recv_passive(p_zero, owner_pid),
        Err(PortError::BadArg)
    );
    assert_eq!(
        table.port_control(p_zero, owner_pid, 1, b"", &host),
        Err(PortError::BadArg)
    );
    assert_eq!(table.port_call(p_zero, 1, b""), Err(PortError::BadArg));

    dir.release_pid(owner_pid);
    dir.release_pid(watcher_pid);
    dir.release_pid(worker_pid);
    dir.release_pid(worker2_pid);
    dir.release_pid(peer_norm_pid);
    dir.release_pid(peer_boom_pid);
    dir.release_pid(temp_owner_pid);
}

/// A `Custom` driver's `control` and `call` may read the port through the table
/// (`PortTable::port_info`), so the table must not hold the port's slot lock across
/// those callbacks. A deadlock fails at the bound instead of hanging the test.
#[test]
fn custom_driver_control_and_call_can_reenter_port_info() {
    struct CustomForward(Arc<ReentrantControlDriver>);
    impl PortDriver for CustomForward {
        fn driver_name(&self) -> &'static str {
            self.0.driver_name()
        }
        fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
            self.0.try_write_now(data)
        }
        fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
            self.0.control(command, data)
        }
        fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
            self.0.call(command, data)
        }
        fn close(&self) {
            self.0.close();
        }
    }

    let atoms = make_port_atoms();
    let table = Arc::new(PortTable::new(
        MAX_PORTS,
        MAX_PORT_BUFFER_BYTES,
        atoms.noproc,
        atoms.closed,
    ));
    let host = LocalIoTrapHost::new(1);
    let owner_pid = RawWord::local_pid(0, 1, 1);
    let custom_drv = Arc::new(ReentrantControlDriver {
        table: Arc::clone(&table),
        port_cell: std::sync::Mutex::new(None),
    });
    let p_custom = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::Custom(Box::new(CustomForward(Arc::clone(&custom_drv)))),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    *custom_drv.port_cell.lock().unwrap() = Some(p_custom);

    let (tx, rx) = std::sync::mpsc::channel();
    let table_c = Arc::clone(&table);
    thread::spawn(move || {
        let host = LocalIoTrapHost::new(1);
        let control = table_c.port_control(p_custom, owner_pid, 42, b"ok", &host);
        let call = table_c.port_call(p_custom, 7, b"ok");
        let _ = tx.send((control, call));
    });
    let (control, call) = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("control/call re-entering port_info deadlocked");
    // Each reply is the command token and the port's link count (the owner's link).
    assert_eq!(control.unwrap(), vec![42, 1]);
    assert_eq!(call.unwrap(), vec![7, 1]);
    table.close_port(p_custom, ATOM_NORMAL, &host).unwrap();
}

// ---------------------------------------------------------------------------
// A driver the table calls while it holds the port traces its sends from the
// captured session snapshot. Reading the sessions back through the table
// (`PortTable::tracing`) re-enters the held slot mutex and deadlocks.
// ---------------------------------------------------------------------------

/// Models the inet adapter's inline reply: the send it reports during a command.
struct ReplyTraceDriver {
    table: Arc<PortTable>,
    port_cell: std::sync::Mutex<Option<RawWord>>,
    to: RawWord,
    host: Arc<LocalIoTrapHost>,
}

impl ReplyTraceDriver {
    fn port(&self) -> RawWord {
        self.port_cell.lock().unwrap().expect("port word known")
    }

    fn trace_send(&self, tracers: &[dreamvm_core_actor::port_trace::PortTracer]) {
        self.table
            .trace_send_snapshot(self.port(), self.to, tracers, self.host.as_ref(), || {
                dreamvm_core_actor::port_trace::word(RawWord::small(7))
            });
    }
}

impl PortDriver for ReplyTraceDriver {
    fn driver_name(&self) -> &'static str {
        "reply_trace_drv"
    }

    fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
        SyncWriteOutcome::Completed
    }

    fn command_from(
        &self,
        _caller: RawWord,
        _data: &[u8],
        tracers: &[dreamvm_core_actor::port_trace::PortTracer],
        _: &dyn dreamvm_core_actor::io_port_driver::IoTrapHost,
    ) -> SyncWriteOutcome {
        self.trace_send(tracers);
        SyncWriteOutcome::Completed
    }

    fn control(&self, command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Ok(command.to_be_bytes().to_vec())
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control(command, data)
    }

    fn close(&self) {}
}

#[test]
fn a_traced_port_command_reports_its_reply_send_without_reentering_the_held_port() {
    use std::sync::mpsc;

    let atoms = make_port_atoms();
    let dir = PidSlotDirectory::new(2, 10, 11, atoms.noproc);
    let host = Arc::new(LocalIoTrapHost::new(2));
    let table = Arc::new(PortTable::new(
        MAX_PORTS,
        MAX_PORT_BUFFER_BYTES,
        atoms.noproc,
        atoms.closed,
    ));
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let (_, to_pid, _) = dir.reserve_pid_on(1);
    let drv = Arc::new(ReplyTraceDriver {
        table: Arc::clone(&table),
        port_cell: std::sync::Mutex::new(None),
        to: to_pid,
        host: Arc::clone(&host),
    });
    let port = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::Custom(Box::new(ReplyTraceHandle(Arc::clone(&drv)))),
            PortConfig::default(),
            host.as_ref(),
        )
        .unwrap();
    *drv.port_cell.lock().unwrap() = Some(port);
    table
        .set_tracing(
            port,
            None,
            true,
            dreamvm_core_actor::port_trace::flags::SEND,
            to_pid,
            |_| true,
        )
        .expect("trace the port")
        .expect("session free");

    // A command on a traced port whose driver reports a send mid-command must
    // finish; tracing through the held port instead would deadlock.
    let (tx, rx) = mpsc::channel();
    {
        let table = Arc::clone(&table);
        let host = Arc::clone(&host);
        thread::spawn(move || {
            let res = table.port_command(port, owner_pid, Some(b"x"), 0, 0, host.as_ref());
            tx.send(res).expect("report command result");
        });
    }
    let outcome = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("port_command must not deadlock in the reply trace");
    assert_eq!(outcome, Ok(PortCmdResult::SyncOk));

    // The send reached the traced port's tracer.
    let traces: Vec<_> = host
        .take_events()
        .into_iter()
        .filter_map(|e| match e {
            LocalPortEvent::PortTrace { port_word, what } => Some((port_word, what)),
            _ => None,
        })
        .collect();
    assert_eq!(
        traces,
        vec![(port, dreamvm_core_actor::port_trace::ATOM_SEND)],
        "the command's reply send is traced once"
    );

    table.close_port(port, ATOM_NORMAL, host.as_ref()).unwrap();
    dir.release_pid(owner_pid);
    dir.release_pid(to_pid);
}

/// Forwards to [`ReplyTraceDriver`]; a second `Arc` wrapper so the driver and the
/// table's boxed driver can share it across the test threads.
struct ReplyTraceHandle(Arc<ReplyTraceDriver>);

impl PortDriver for ReplyTraceHandle {
    fn driver_name(&self) -> &'static str {
        self.0.driver_name()
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        self.0.try_write_now(data)
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.control(command, data)
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.call(command, data)
    }

    fn command_from(
        &self,
        caller: RawWord,
        data: &[u8],
        tracers: &[dreamvm_core_actor::port_trace::PortTracer],
        host: &dyn dreamvm_core_actor::io_port_driver::IoTrapHost,
    ) -> SyncWriteOutcome {
        self.0.command_from(caller, data, tracers, host)
    }

    fn close(&self) {
        self.0.close();
    }
}

// ---------------------------------------------------------------------------
// A writable drain that ends in a driver close still delivers the completions
// it staged and resumes the waiters its low-watermark transition took.
// ---------------------------------------------------------------------------

/// Completes each write until the drain's second one, which fails the port.
struct DrainCloseSim {
    block: AtomicBool,
    completed: AtomicUsize,
}

impl PortDriver for DrainCloseSim {
    fn driver_name(&self) -> &'static str {
        "drain_close_sim"
    }

    fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
        if self.block.load(Ordering::Acquire) {
            return SyncWriteOutcome::WouldBlock;
        }
        if self.completed.fetch_add(1, Ordering::AcqRel) >= 1 {
            SyncWriteOutcome::Closed(0)
        } else {
            SyncWriteOutcome::Completed
        }
    }

    fn control(&self, command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Ok(command.to_be_bytes().to_vec())
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control(command, data)
    }

    fn close(&self) {}
}

#[test]
fn a_writable_drain_that_fails_the_port_delivers_staged_replies_and_resumes_waiters() {
    let atoms = make_port_atoms();
    let dir = PidSlotDirectory::new(2, 10, 11, atoms.noproc);
    let host = LocalIoTrapHost::new(2);
    let table = Arc::new(PortTable::new(
        MAX_PORTS,
        MAX_PORT_BUFFER_BYTES,
        atoms.noproc,
        atoms.closed,
    ));
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let (_, watcher_pid, _) = dir.reserve_pid_on(1);
    let sim = Arc::new(DrainCloseSim {
        block: AtomicBool::new(true),
        completed: AtomicUsize::new(0),
    });
    // A port whose first drain write completes and whose second fails the port.
    // `low_watermark` clears the busy state once the first chunk completes, so
    // the drain's own waiter transition runs before the close.
    let port = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::Custom(Box::new(DrainCloseSimHandle(Arc::clone(&sim)))),
            PortConfig {
                high_watermark: 8,
                low_watermark: 16,
                emit_inet_reply: true,
                ..PortConfig::default()
            },
            &host,
        )
        .unwrap();

    // Two queued chunks (the first WouldBlocks) and a busy waiter.
    assert_eq!(
        table
            .port_command(port, owner_pid, Some(&[b'a'; 16]), 0, 0, &host)
            .unwrap(),
        PortCmdResult::QueuedAsync {
            ticket_id: 1,
            pending_bytes: 16
        }
    );
    assert_eq!(
        table
            .port_command(
                port,
                watcher_pid,
                Some(&[b'b'; 4]),
                0,
                PORT_CMD_FLAG_FORCE,
                &host
            )
            .unwrap(),
        PortCmdResult::QueuedAsync {
            ticket_id: 1,
            pending_bytes: 20
        }
    );
    assert_eq!(
        table
            .port_command(port, watcher_pid, Some(&[b'c'; 2]), 0, 0, &host)
            .unwrap(),
        PortCmdResult::BusySuspend,
        "a plain command while busy suspends its caller"
    );

    // The drain completes the first chunk, fails on the second, and must still
    // deliver the staged `{inet_reply, Port, ok}` and resume the waiter before
    // the close.
    sim.block.store(false, Ordering::Release);
    assert!(matches!(
        table.on_io_writable(port, &host),
        Err(PortError::Closed)
    ));

    let events = host.take_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            LocalPortEvent::InetReply {
                target_pid,
                port_word,
                ok: true,
                ..
            } if *target_pid == owner_pid && *port_word == port
        )),
        "the completed chunk's reply survives the drain's close: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            LocalPortEvent::BusyResume {
                waiter_pid,
                port_word,
            } if *waiter_pid == watcher_pid && *port_word == port
        )),
        "the low-watermark waiter release survives the drain's close: {events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            LocalPortEvent::PortExit {
                linked_pid,
                port_word,
                reason_atom,
            } if *linked_pid == owner_pid && *port_word == port && *reason_atom == atoms.closed
        )),
        "the close still signals the linked owner: {events:?}"
    );
    assert!(!table.lookup_probe(port).is_alive());

    dir.release_pid(owner_pid);
    dir.release_pid(watcher_pid);
}

/// Forwards to [`DrainCloseSim`] so the test and the table's boxed driver share it.
struct DrainCloseSimHandle(Arc<DrainCloseSim>);

impl PortDriver for DrainCloseSimHandle {
    fn driver_name(&self) -> &'static str {
        self.0.driver_name()
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        self.0.try_write_now(data)
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.control(command, data)
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.call(command, data)
    }

    fn close(&self) {
        self.0.close();
    }
}

// ---------------------------------------------------------------------------
// `Port ! {Owner, close}` keeps a driver with eligible queued output installed
// until its queue empties (`finish_close`), as the ordinary close does, instead
// of stopping it at once and dropping the output.
// ---------------------------------------------------------------------------

/// Always flushing: its close reports when it was actually stopped.
struct FlushingSim {
    closed: AtomicBool,
}

impl PortDriver for FlushingSim {
    fn driver_name(&self) -> &'static str {
        "flushing_sim"
    }

    fn try_write_now(&self, _data: &[u8]) -> SyncWriteOutcome {
        SyncWriteOutcome::Completed
    }

    fn flush(&self) -> bool {
        true
    }

    fn control(&self, command: u32, _data: &[u8]) -> Result<Vec<u8>, u32> {
        Ok(command.to_be_bytes().to_vec())
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.control(command, data)
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

/// Forwards to [`FlushingSim`].
struct FlushingSimHandle(Arc<FlushingSim>);

impl PortDriver for FlushingSimHandle {
    fn driver_name(&self) -> &'static str {
        self.0.driver_name()
    }

    fn try_write_now(&self, data: &[u8]) -> SyncWriteOutcome {
        self.0.try_write_now(data)
    }

    fn control(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.control(command, data)
    }

    fn call(&self, command: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.0.call(command, data)
    }

    fn flush(&self) -> bool {
        self.0.flush()
    }

    fn close(&self) {
        self.0.close();
    }
}

#[test]
fn an_owner_message_close_keeps_a_flushing_driver_until_its_queue_empties() {
    let atoms = make_port_atoms();
    let dir = PidSlotDirectory::new(1, 10, 11, atoms.noproc);
    let host = LocalIoTrapHost::new(1);
    let table = Arc::new(PortTable::new(
        MAX_PORTS,
        MAX_PORT_BUFFER_BYTES,
        atoms.noproc,
        atoms.closed,
    ));
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let sim = Arc::new(FlushingSim {
        closed: AtomicBool::new(false),
    });
    let port = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::Custom(Box::new(FlushingSimHandle(Arc::clone(&sim)))),
            PortConfig::default(),
            &host,
        )
        .unwrap();

    table
        .port_close_msg(port, owner_pid, ATOM_NORMAL, atoms.closed, &host)
        .expect("owner closes its port");

    // The port stops taking work but stays listed while its driver writes out;
    // the driver itself is not stopped yet and `{Port, closed}` waits until
    // `finish_close` retires this generation (`io.c:3528-3538`).
    let info = table
        .port_info(port)
        .expect("a closing port answers port_info");
    assert!(!table.lookup_probe(port).is_alive());
    assert_eq!(info.connected_owner, owner_pid);
    assert!(!sim.closed.load(Ordering::Acquire), "driver still flushing");

    let events_while_flushing = host.take_events();
    assert!(
        !events_while_flushing.iter().any(|e| matches!(
            e,
            LocalPortEvent::PortStatus {
                target_pid,
                port_word,
                status_atom,
            } if *target_pid == owner_pid && *port_word == port && *status_atom == atoms.closed
        )),
        "closed status must wait until pending output finishes draining: {events_while_flushing:?}"
    );

    // The driver's queue empties: the port stops, the slot is freed, and now
    // `{Port, closed}` is delivered to the owner.
    table.finish_close(port, &host);
    assert!(sim.closed.load(Ordering::Acquire), "driver stopped");
    assert!(table.port_info(port).is_none());

    let events_after_finish = host.take_events();
    assert!(
        events_after_finish.iter().any(|e| matches!(
            e,
            LocalPortEvent::PortStatus {
                target_pid,
                port_word,
                status_atom,
            } if *target_pid == owner_pid && *port_word == port && *status_atom == atoms.closed
        )),
        "the owner must receive the closed status once finish_close retires the port: {events_after_finish:?}"
    );

    dir.release_pid(owner_pid);
}

#[cfg(feature = "beam")]
#[test]
fn beam_watcher_receives_port_down_via_monitor_port_ref_and_retires_on_demonitor() {
    let atoms = make_port_atoms();
    let atom_boom = 200_u32;
    let dir = PidSlotDirectory::new(2, 10, 11, atoms.noproc);
    let host = DirectoryIoTrapHost::new(Arc::clone(&dir), atoms);
    let table = Arc::new(PortTable::new(
        MAX_PORTS,
        MAX_PORT_BUFFER_BYTES,
        atoms.noproc,
        atoms.closed,
    ));
    let mut wheel = LocalTimerWheel::new(0);

    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let (_, watcher_pid, _) = dir.reserve_pid_on(1);
    let code = Arc::new(dreamvm_core_code::CodeModule::new(1, &[], [], &[], 0));
    let mut watcher_actor = Actor::new_beam(watcher_pid, code, 256, 64);

    // 1. Live port monitored by a BEAM watcher via `monitor_port_ref` must deliver `DOWN`.
    let p_live = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    let mon_live = alloc_kernel_ref_id();
    let ref_live = alloc_local_ref_on_owner(&mut watcher_actor.exec.heap, mon_live);
    watcher_actor.hot.young_top = watcher_actor.exec.heap.young_used() as u32;
    assert!(
        table
            .monitor_port_ref(p_live, &mut watcher_actor, ref_live, &host)
            .unwrap()
    );
    table.close_port(p_live, atom_boom, &host).unwrap();

    assert!(drain_and_fold_signals(&mut watcher_actor, &dir, &mut wheel).is_none());
    let down_live = watcher_actor
        .exec
        .mailbox
        .pop_front(
            &mut watcher_actor.hot.msg_head,
            &mut watcher_actor.hot.save_cursor,
        )
        .expect("BEAM watcher must receive port DOWN tuple");
    let elems = read_tuple_words(&watcher_actor, down_live);
    assert_eq!(elems.len(), 5);
    assert_eq!(elems[0], RawWord::atom(ATOM_DOWN));
    assert_eq!(
        read_local_ref_id(&watcher_actor.exec.heap, elems[1]),
        Some(mon_live)
    );
    assert_eq!(elems[2], RawWord::atom(ATOM_PORT));
    assert_eq!(elems[3], p_live);
    assert_eq!(elems[4], RawWord::atom(atom_boom));

    // 2. Monitoring an already-closed port via `monitor_port_ref` must deliver `noproc` DOWN.
    let mon_closed = alloc_kernel_ref_id();
    let ref_closed = alloc_local_ref_on_owner(&mut watcher_actor.exec.heap, mon_closed);
    watcher_actor.hot.young_top = watcher_actor.exec.heap.young_used() as u32;
    assert!(
        !table
            .monitor_port_ref(p_live, &mut watcher_actor, ref_closed, &host)
            .unwrap()
    );
    assert!(drain_and_fold_signals(&mut watcher_actor, &dir, &mut wheel).is_none());
    let down_closed = watcher_actor
        .exec
        .mailbox
        .pop_front(
            &mut watcher_actor.hot.msg_head,
            &mut watcher_actor.hot.save_cursor,
        )
        .expect("BEAM watcher must receive immediate noproc port DOWN tuple");
    let elems = read_tuple_words(&watcher_actor, down_closed);
    assert_eq!(elems[0], RawWord::atom(ATOM_DOWN));
    assert_eq!(
        read_local_ref_id(&watcher_actor.exec.heap, elems[1]),
        Some(mon_closed)
    );
    assert_eq!(elems[2], RawWord::atom(ATOM_PORT));
    assert_eq!(elems[3], p_live);
    assert_eq!(elems[4], RawWord::atom(atoms.noproc));

    // 3. `demonitor_port_flush` retires `outbound_monitors` so an in-flight DOWN is dropped.
    let p_dem = table
        .open_port(
            0,
            owner_pid,
            PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new())),
            PortConfig::default(),
            &host,
        )
        .unwrap();
    let mon_dem = alloc_kernel_ref_id();
    let ref_dem = alloc_local_ref_on_owner(&mut watcher_actor.exec.heap, mon_dem);
    watcher_actor.hot.young_top = watcher_actor.exec.heap.young_used() as u32;
    assert!(
        table
            .monitor_port_ref(p_dem, &mut watcher_actor, ref_dem, &host)
            .unwrap()
    );
    table.close_port(p_dem, ATOM_NORMAL, &host).unwrap();
    // Demonitor BEFORE folding the queued DOWN signal: origin entry is retired.
    let _ = table
        .demonitor_port_flush(p_dem, &mut watcher_actor, ref_dem, false)
        .unwrap();
    assert!(drain_and_fold_signals(&mut watcher_actor, &dir, &mut wheel).is_none());
    assert!(
        watcher_actor
            .exec
            .mailbox
            .pop_front(
                &mut watcher_actor.hot.msg_head,
                &mut watcher_actor.hot.save_cursor,
            )
            .is_none(),
        "retired port monitor must suppress queued DOWN for BEAM watcher"
    );
}
