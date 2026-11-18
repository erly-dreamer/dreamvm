#![forbid(unsafe_code)]

//! **CR-5 (`mpsc_doorbell_and_pid_epoch_stress`) + Wave 4.1 `IoTrapHost` & `PortTable` Proofs**
//!
//! 1. Deterministic schedule-permutation & multi-threaded MPSC `PidSlot` + `SchedulerDoorbell`
//!    conservation proofs (0 lost wakeups, 100% envelope delivery, strict per-producer FIFO).
//! 2. Rapid `spawn -> exit -> reuse slot` stale `Pid` and `Port` generation isolation (including
//!    14-bit wraparound across `0x3FFF -> 1`, never `0`).
//! 3. Synchronous nonblocking `port_command` fast path (`{inet_reply, Port, ok}`), `Partial`/
//!    `WouldBlock` accounting (zero double-counting), `NOSUSPEND`, `FORCE` FIFO ordering,
//!    hysteresis watermark `busy_waiters` resumption, `MAX_PORTS`/`MAX_PORT_BUFFER_BYTES` caps,
//!    and single-home `SchedulerDoorbell` wakeups.
//! 4. Active `connect_owner` Home 0 -> Home 3 concurrent race proof (2,000 transfers, 0 stranded
//!    packets) + cross-scheduler `set_active_mode` wakeup guarantee.
//! 5. Differential oracle verification against `OTP 29.0.5` (`mise exec -- erl`).

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use dreamvm_core_actor::io_port_driver::{
    ActiveMode, DirectoryIoTrapHost, LocalIoTrapHost, LocalPortEvent, MAX_PORT_BUFFER_BYTES,
    MAX_PORTS, PORT_CMD_FLAG_FORCE, PORT_CMD_FLAG_INET_REPLY, PORT_CMD_FLAG_NOSUSPEND, PortAtomIds,
    PortCmdResult, PortConfig, PortDriverKind, PortError, PortPacketFormat, PortTable,
    TcpSocketSimDriver, pack_local_port, unpack_local_port,
};
use dreamvm_core_actor::{DetachedTerm, PidSlotDirectory, SignalEnvelope};
use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_word::{ATOM_NORMAL, ATOM_OK, RawWord};

fn make_port_atoms() -> PortAtomIds {
    PortAtomIds {
        inet_reply: 100,
        tcp: 101,
        data: 102,
        port: 103,
        down: 5,
        noproc: 104,
        normal: ATOM_NORMAL,
        closed: 105,
        busy_resume: 106,
    }
}

#[test]
fn cr5_mpsc_doorbell_schedule_permutation_and_envelope_conservation() {
    // Part A: Deterministic schedule-permutation interleaving across 512 producer/consumer
    // race windows (producer enqueue+notify vs consumer drain+park) — 0 lost wakeups.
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

    // Part B: 4-producer MPSC contention -> 8,000 envelopes conserved in strict per-producer FIFO!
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
fn cr5_rapid_spawn_exit_reuse_isolates_stale_pid_and_port_generations() {
    // 1. PidSlot generation isolation across >16,384 wraparound cycles (`0x3FFF -> 1`).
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
                },
            ));
            let slot = dir.shards[0].slot_arc(slot_idx).unwrap();
            assert!(!slot.is_killed(), "stale kill leaked onto new occupant!");
            assert!(!slot.has_pending_signals());
        }
        prev_pid = Some(pid);
        dir.release_pid(pid);
    }

    // 2. PortTable generation isolation across >16,384 wraparound cycles (`0x3FFF -> 1`).
    let table = PortTable::new(MAX_PORTS, MAX_PORT_BUFFER_BYTES, 104, 105);
    let host = LocalIoTrapHost::new(2);
    let owner = RawWord::local_pid(0, 1, 7);
    let watcher = RawWord::local_pid(1, 1, 9);
    let mut prev_port = None;

    for cycle in 0..17_000u32 {
        let drv = PortDriverKind::TcpSocketSim(Arc::new(TcpSocketSimDriver::new()));
        let port = table
            .open_port(0, owner, drv, PortConfig::default())
            .unwrap();
        let (home, generation, local_id) = unpack_local_port(port).unwrap();
        assert_eq!(home, 0);
        assert_eq!(local_id, 0, "LIFO freelist must reuse slot 0");
        assert_ne!(generation, 0, "14-bit port generation must never be 0");
        assert!(table.lookup_probe(port).is_alive());

        if let Some(stale) = prev_port {
            assert!(!table.lookup_probe(stale).is_alive());
            assert_eq!(
                table.port_command(stale, owner, b"stale", 0, &host),
                Err(PortError::BadArg),
                "stale port command must fail at cycle {cycle}"
            );
            assert_eq!(
                table.connect_owner(stale, owner, watcher, &host),
                Err(PortError::Closed)
            );
            assert!(!table.monitor_port(stale, watcher, RawWord::small(cycle as i64), &host));
        }

        prev_port = Some(port);
        table.close_port(port, ATOM_NORMAL, &host).unwrap();
    }

    // Confirm dead-port monitors immediately produced `noproc` DOWNs!
    let evs = host.take_events();
    assert!(evs.iter().any(|e| matches!(
        e,
        LocalPortEvent::PortDown {
            reason_atom: 104,
            ..
        }
    )));
}

#[test]
fn io_port_driver_sync_fast_path_wouldblock_nosuspend_force_fifo_and_single_home_wake() {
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
        )
        .unwrap();

    // 1. Uncontended sync fast path (`PENDING_OUTPUT == 0`, `Completed`) -> 0 trap tickets + `{inet_reply, Port, ok}`!
    let res = table
        .port_command(port, owner_pid, b"hello", 0, &host)
        .unwrap();
    assert_eq!(res, PortCmdResult::SyncOk);
    assert_eq!(host.active_trap_count(), 0);
    assert_eq!(drv.take_written_bytes(), b"hello");

    let mut owner_msgs = Vec::new_in(OriginAlloc::new());
    owner_slot.drain_into(&mut owner_msgs);
    assert_eq!(owner_msgs.len(), 1);
    match &owner_msgs[0] {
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

    // 2. Partial write -> `Partial { written: 4 }` on 10 bytes => `pending_output_bytes == 6` (zero double-counting!)
    drv.set_write_cap(4);
    let res2 = table
        .port_command(port, owner_pid, b"0123456789", 0, &host)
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

    // 3. Push past `high_watermark = 16` via `WouldBlock` (12 more bytes -> pending = 18 >= 16 -> busy!)
    drv.set_would_block(true);
    let res3 = table
        .port_command(port, owner_pid, b"ABCDEFGHIJKL", 0, &host)
        .unwrap();
    assert!(matches!(
        res3,
        PortCmdResult::QueuedAsync {
            pending_bytes: 18,
            ..
        }
    ));
    assert!(table.port_info(port).unwrap().busy);

    // 4. `PORT_CMD_FLAG_NOSUSPEND` returns `BusyFalse` immediately without suspending caller!
    assert_eq!(
        table
            .port_command(port, waiter_pid, b"drop_me", PORT_CMD_FLAG_NOSUSPEND, &host)
            .unwrap(),
        PortCmdResult::BusyFalse
    );
    assert_eq!(table.port_info(port).unwrap().busy_waiter_count, 0);

    // 5. Normal `port_command` on busy port suspends `waiter_pid` in FIFO `busy_waiters`.
    assert_eq!(
        table
            .port_command(port, waiter_pid, b"retry_later", 0, &host)
            .unwrap(),
        PortCmdResult::BusySuspend
    );
    assert_eq!(table.port_info(port).unwrap().busy_waiter_count, 1);

    // 6. `PORT_CMD_FLAG_FORCE` bypasses busy suspension while preserving strict FIFO wire order!
    let res_force = table
        .port_command(
            port,
            owner_pid,
            b"XYZ",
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

    // 7. SystemLimit on buffer bytes (> 1024) & SystemLimit on MAX_PORTS (> 4)
    assert_eq!(
        table.port_command(port, owner_pid, &[0u8; 2048], PORT_CMD_FLAG_FORCE, &host),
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
        ),
        Err(PortError::SystemLimit)
    );

    // 8. Clear `would_block`, drain writable -> verifies FIFO order, `{inet_reply, Port, ok}`,
    //    `busy_waiters` resume, and ONLY owner home (2) + waiter home (3) woken (homes 0 & 1 == 0)!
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

    owner_msgs.clear();
    owner_slot.drain_into(&mut owner_msgs);
    assert_eq!(owner_msgs.len(), 3, "3 queued inet_reply completions");

    let mut waiter_msgs = Vec::new_in(OriginAlloc::new());
    waiter_slot.drain_into(&mut waiter_msgs);
    assert_eq!(waiter_msgs.len(), 1, "busy waiter resumed");

    // Probe check (16-byte register return)
    let probe = table.lookup_probe(port);
    assert!(probe.is_alive());
    assert!(!probe.is_busy());
    assert_eq!(probe.pending_bytes(), 0);
    assert_eq!(probe.connected_owner, owner_pid.0);

    let sync_probe = table.port_command_sync_probe(port, b"fast", 0);
    assert_eq!(sync_probe.code(), 0);
    assert_eq!(sync_probe.written(), 4);

    for p in extra_ports {
        table.close_port(p, atoms.normal, &host).unwrap();
    }
    table.close_port(port, atoms.normal, &host).unwrap();
    dir.release_pid(owner_pid);
    dir.release_pid(waiter_pid);
}

#[test]
fn io_port_driver_active_connect_owner_home0_to_home3_zero_stranded_packets_2000_races() {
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

    // First test synchronous pre-buffered packet handoff under `ActiveMode::Once` and `Passive -> True`!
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
    assert_eq!(drained_once.len(), 1);
    table
        .close_port(port_once, atoms.normal, host.as_ref())
        .unwrap();

    // Now run 2,000 concurrent `connect_owner` transfers Home 0 <-> Home 3 racing against
    // active packet pushes (`ActiveMode::True`)!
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
                cnt0.fetch_add(buf.len(), Ordering::AcqRel);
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
                cnt3.fetch_add(buf.len(), Ordering::AcqRel);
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

    // Allow consumers to drain any final signals after threads join.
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
        "stranded packets detected! got={got}, expected={TOTAL_PACKETS}"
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

    let out = Command::new("mise")
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-env",
            "ERL_CRASH_DUMP",
            "/dev/null",
            "-eval",
            eval_expr,
        ])
        .stdin(Stdio::null())
        .output()
        .expect("run mise exec erl");
    assert!(out.status.success(), "erl failed: {out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let line = stdout
        .lines()
        .find_map(|l| l.strip_prefix("OTP_PORT_DIFF: "))
        .expect("missing OTP_PORT_DIFF line");
    assert_eq!(line, "normal noproc badarg busy_false");

    // Verify exact parity in PortTable!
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
        )
        .unwrap();
    let r1 = RawWord::small(1001);
    assert!(table.monitor_port(port, me, r1, &host));
    assert_eq!(table.port_info(port).unwrap().connected_owner, me);

    table.connect_owner(port, me, p2, &host).unwrap();
    assert_eq!(table.port_info(port).unwrap().connected_owner, p2);

    table.close_port(port, atoms.normal, &host).unwrap();
    let evs = host.take_events();
    assert!(evs.contains(&LocalPortEvent::PortDown {
        watcher_pid: me,
        ref_raw: r1,
        port_word: port,
        reason_atom: atoms.normal,
    }));

    let r2 = RawWord::small(1002);
    assert!(!table.monitor_port(port, me, r2, &host));
    let evs2 = host.take_events();
    assert!(evs2.contains(&LocalPortEvent::PortDown {
        watcher_pid: me,
        ref_raw: r2,
        port_word: port,
        reason_atom: atoms.noproc,
    }));
    assert_eq!(
        table.port_command(port, p2, b"abc", PORT_CMD_FLAG_NOSUSPEND, &host),
        Err(PortError::BadArg)
    );

    // Busy nosuspend check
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
        )
        .unwrap();
    let _ = table
        .port_command(busy_port, me, &[b'x'; 2048], 0, &host)
        .unwrap();
    assert_eq!(
        table
            .port_command(busy_port, me, &[b'x'; 64], PORT_CMD_FLAG_NOSUSPEND, &host)
            .unwrap(),
        PortCmdResult::BusyFalse
    );
    table.close_port(busy_port, atoms.normal, &host).unwrap();

    // Ensure `pack_local_port` preserves all 3 bitfields cleanly.
    let packed = pack_local_port(513, 12_345, 0xCAFE_BABE);
    assert_eq!(unpack_local_port(packed), Some((513, 12_345, 0xCAFE_BABE)));
}
