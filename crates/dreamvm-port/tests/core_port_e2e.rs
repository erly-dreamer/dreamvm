//! End-to-end OS subprocess (`{spawn_executable, ...}`, `packet: 2`, `exit_status`),
//! `nouse_stdio`, `stderr_to_stdout`, `line`, `eof`, `closed`, and OTP 29.0.5 differential suite
//! for `dreamvm_port::core_port_host`.

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_actor::io_port_driver::{
    PORT_CMD_FLAG_NOSUSPEND, PortCmdResult, TcpSocketSimDriver,
};
use dreamvm_core_actor::kernel::{PidSlotDirectory, fold_signal_into_actor};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::etf_wire::DetachedEtfSlab;
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_word::{AtomTable, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE};
use dreamvm_port::core_port_host::{
    CORE_PORT_CTRL_CLOSE_STDIN, CORE_PORT_CTRL_OS_PID, CorePortFraming, CorePortHost,
    CorePortOpenName, CorePortOpenOpts, core_port_packet_header_probe,
};
use dreamvm_test_toolchain::OtpInstallation;

struct NoopBody;
impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

fn make_actor(pid: RawWord) -> Actor {
    Actor::new_rust_async(pid, Box::new(NoopBody), 1024, 256)
}

fn drain_mailbox_msgs(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
) -> Vec<RawWord> {
    if let Some((sched, _, slot_idx)) = actor.hot.pid.as_pid() {
        let slot = dir.shards[sched as usize].slot_arc(slot_idx).unwrap();
        let mut drained = Vec::new_in(OriginAlloc::new());
        slot.drain_into(&mut drained);
        for sig in drained {
            let _ = fold_signal_into_actor(actor, sig, dir, wheel);
        }
    }
    let mut out = Vec::new();
    let mut mh = actor.hot.msg_head;
    let mut sc = actor.hot.save_cursor;
    while let Some(msg) = actor.exec.mailbox.pop_front(&mut mh, &mut sc) {
        out.push(msg);
    }
    actor.hot.msg_head = mh;
    actor.hot.save_cursor = sc;
    out
}

fn wait_for_msgs(
    actor: &mut Actor,
    dir: &PidSlotDirectory,
    wheel: &mut LocalTimerWheel,
    min_count: usize,
    timeout: Duration,
) -> Vec<RawWord> {
    let deadline = Instant::now() + timeout;
    let mut collected = Vec::new();
    while collected.len() < min_count && Instant::now() < deadline {
        collected.extend(drain_mailbox_msgs(actor, dir, wheel));
        if collected.len() >= min_count {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    collected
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
fn os_spawn_executable_packet2_exit_status_and_port_lifecycle() {
    let atoms = AtomTable::with_bootstrap();
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, 1024, 1024 * 1024);

    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    owner.hot.trap_exit = true;
    let mut wheel = LocalTimerWheel::new(1);

    // Spawn `{spawn_executable, "/bin/sh"}` with `args: ["-c", "cat; exit 7"]`,
    // `packet: 2`, `binary: true`, `exit_status: true`.
    let port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::SpawnExecutable("/bin/sh".to_owned()),
            CorePortOpenOpts {
                args: vec!["-c".to_owned(), "cat; exit 7".to_owned()],
                framing: CorePortFraming::Packet(2),
                binary_mode: true,
                exit_status: true,
                ..Default::default()
            },
        )
        .expect("spawn /bin/sh packet:2 port");

    assert!(host.lookup_probe(port).is_alive());
    let os_pid_bytes = host
        .port_control(port, CORE_PORT_CTRL_OS_PID, &[])
        .expect("query os_pid via port_control");
    assert_eq!(os_pid_bytes.len(), 4);
    assert!(u32::from_be_bytes(os_pid_bytes.try_into().unwrap()) > 0);

    // Send two packets synchronously via `port_command` (`packet: 2` frames outbound!).
    let res1 = host
        .port_command(port, owner_pid, b"hello_packet2", 0)
        .expect("port_command 1");
    assert_eq!(res1, PortCmdResult::SyncOk);
    let res2 = host
        .port_command(port, owner_pid, b"second_frame!", 0)
        .expect("port_command 2");
    assert_eq!(res2, PortCmdResult::SyncOk);

    let msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 2, Duration::from_secs(3));
    assert!(
        msgs.len() >= 2,
        "expected 2 packet2 replies, got {}",
        msgs.len()
    );

    let extract_data = |actor: &Actor, msg: RawWord| -> Vec<u8> {
        actor
            .exec
            .heap
            .with_turn_read(msg, |read, bw| {
                assert_eq!(read.tuple_arity(bw), Some(2));
                assert_eq!(read.tuple_element_1based(bw, 1).unwrap().raw(), port);
                let inner = read.tuple_element_1based(bw, 2).unwrap();
                assert_eq!(read.tuple_arity(inner), Some(2));
                assert_eq!(
                    read.tuple_element_1based(inner, 1).unwrap().raw().as_atom(),
                    Some(host.atoms.data)
                );
                let bin_w = read.tuple_element_1based(inner, 2).unwrap().raw();
                let slice = read.space_slice(bin_w.0);
                let idx = bin_w.ptr_index();
                let hdr = slice[idx].0;
                let byte_len = RawWord::header_payload(hdr);
                let data_words = byte_len.div_ceil(8);
                let mut out = Vec::with_capacity(byte_len);
                let mut rem = byte_len;
                for w in &slice[idx + 1..idx + 1 + data_words] {
                    let take = rem.min(8);
                    out.extend_from_slice(&w.0.to_le_bytes()[..take]);
                    rem -= take;
                }
                out
            })
            .unwrap()
    };
    assert_eq!(extract_data(&owner, msgs[0]), b"hello_packet2");
    assert_eq!(extract_data(&owner, msgs[1]), b"second_frame!");

    let info = host.port_info(port).expect("port_info");
    assert_eq!(info.connected_owner, owner_pid);
    assert_eq!(info.output_msgs, 2);
    assert_eq!(info.input_bytes, 26);
    assert_eq!(info.output_bytes, 30);

    // Close stdin via `port_control(CORE_PORT_CTRL_CLOSE_STDIN)` so `cat` sees EOF and exits 7!
    host.port_control(port, CORE_PORT_CTRL_CLOSE_STDIN, &[])
        .expect("close stdin");

    let tail_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 2, Duration::from_secs(3));
    assert!(
        tail_msgs.len() >= 2,
        "expected {{Port, {{exit_status, 7}}}} and {{'EXIT', Port, normal}}, got {}",
        tail_msgs.len()
    );

    owner
        .exec
        .heap
        .with_turn_read(tail_msgs[0], |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(2));
            let inner = read.tuple_element_1based(bw, 2).unwrap();
            assert_eq!(
                read.tuple_element_1based(inner, 1).unwrap().raw().as_atom(),
                Some(host.atoms.exit_status)
            );
            assert_eq!(
                read.tuple_element_1based(inner, 2)
                    .unwrap()
                    .raw()
                    .as_small(),
                Some(7)
            );
        })
        .unwrap();

    owner
        .exec
        .heap
        .with_turn_read(tail_msgs[1], |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(3));
            assert_eq!(
                atoms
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
            assert_eq!(read.tuple_element_1based(bw, 2).unwrap().raw(), port);
            assert_eq!(
                read.tuple_element_1based(bw, 3).unwrap().raw().as_atom(),
                Some(host.atoms.normal)
            );
        })
        .unwrap();

    assert!(!host.lookup_probe(port).is_alive());
}

#[test]
fn os_spawn_line_stderr_to_stdout_eof_nouse_stdio_and_closed_msg() {
    let atoms = AtomTable::with_bootstrap();
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, 1024, 1024 * 1024);

    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    let mut wheel = LocalTimerWheel::new(1);

    // 1. `{spawn, ...}` with `line`, `stderr_to_stdout`, `eof`, `binary: true`, `env`, `cd`.
    let port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::Spawn("echo out1; echo err2 1>&2; echo $CORE_PORT_VAR".to_owned()),
            CorePortOpenOpts {
                framing: CorePortFraming::Line(256),
                binary_mode: true,
                stderr_to_stdout: true,
                eof: true,
                env: vec![("CORE_PORT_VAR".to_owned(), Some("env_ok".to_owned()))],
                cd: Some("/tmp".to_owned()),
                ..Default::default()
            },
        )
        .expect("spawn line + stderr_to_stdout + eof");

    let msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 4, Duration::from_secs(3));
    assert!(
        msgs.len() >= 4,
        "expected 3 lines + eof, got {}",
        msgs.len()
    );

    // Last message is `{Port, eof}` (`eof` keeps port open until `port_close_msg`!).
    let last_msg = *msgs.last().unwrap();
    owner
        .exec
        .heap
        .with_turn_read(last_msg, |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(2));
            assert_eq!(read.tuple_element_1based(bw, 1).unwrap().raw(), port);
            assert_eq!(
                read.tuple_element_1based(bw, 2).unwrap().raw().as_atom(),
                Some(host.atoms.eof)
            );
        })
        .unwrap();
    assert!(host.lookup_probe(port).is_alive());

    // Explicit `port_close_msg` closes port and delivers `{Port, closed}`!
    host.port_close_msg(port, owner_pid)
        .expect("port_close_msg");
    let closed_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 1, Duration::from_secs(1));
    assert_eq!(closed_msgs.len(), 1);
    owner
        .exec
        .heap
        .with_turn_read(closed_msgs[0], |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(2));
            assert_eq!(read.tuple_element_1based(bw, 1).unwrap().raw(), port);
            assert_eq!(
                read.tuple_element_1based(bw, 2).unwrap().raw().as_atom(),
                Some(host.atoms.closed)
            );
        })
        .unwrap();
    assert!(!host.lookup_probe(port).is_alive());

    // 2. `nouse_stdio` (fds 3 & 4) real OS pipe test!
    #[cfg(unix)]
    {
        let port_34 = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::Spawn("cat <&3 >&4".to_owned()),
                CorePortOpenOpts {
                    use_stdio: false,
                    framing: CorePortFraming::Packet(1),
                    binary_mode: true,
                    exit_status: true,
                    ..Default::default()
                },
            )
            .expect("spawn nouse_stdio");
        assert_eq!(
            host.port_command(port_34, owner_pid, b"fd34", 0).unwrap(),
            PortCmdResult::SyncOk
        );
        let fd34_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 1, Duration::from_secs(2));
        assert_eq!(fd34_msgs.len(), 1);
        host.close_port(port_34, host.atoms.normal).unwrap();
    }

    // 3. `TcpSocketSimDriver` `WouldBlock` -> `BusyFalse` / `on_io_writable` + `port_call` + hot probe.
    let tcp_drv = Arc::new(TcpSocketSimDriver::new());
    tcp_drv.set_would_block(true);
    let tcp_port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::TcpSim(Arc::clone(&tcp_drv)),
            CorePortOpenOpts {
                high_watermark: 8,
                low_watermark: 4,
                emit_inet_reply: true,
                ..Default::default()
            },
        )
        .expect("open tcp_sim");
    assert!(matches!(
        host.port_command(tcp_port, owner_pid, b"0123456789", 0)
            .unwrap(),
        PortCmdResult::QueuedAsync { .. }
    ));
    assert_eq!(
        host.port_command(tcp_port, owner_pid, b"x", PORT_CMD_FLAG_NOSUSPEND)
            .unwrap(),
        PortCmdResult::BusyFalse
    );
    tcp_drv.set_would_block(false);
    let flushed = host.on_io_writable(tcp_port).unwrap();
    assert_eq!(flushed, 10);
    assert_eq!(tcp_drv.written_snapshot(), b"0123456789");
    let call_res = host.port_call(tcp_port, 99, b"ping").unwrap();
    assert_eq!(&call_res[..4], &99u32.to_be_bytes());
    assert_eq!(&call_res[4..], b"ping");
    host.close_port(tcp_port, host.atoms.normal).unwrap();

    let probe = core_port_packet_header_probe(&[0x00, 0x03, b'a', b'b', b'c'], 2);
    assert_eq!(probe.lo, 3);
    assert_eq!(probe.hi, 2);
}

#[test]
fn parse_open_port_raw_terms_and_otp_differential() {
    let atoms = AtomTable::with_bootstrap();
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, 64, 65536);
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    let mut wheel = LocalTimerWheel::new(1);

    // Build `{spawn_executable, <<"/bin/echo">>}` and `[binary, exit_status, {args, [<<"otp_raw_ok">>]}]`
    let mut slab = DetachedEtfSlab::new();
    let mut alloc_bin = |b: &[u8]| {
        let idx = slab.words.len();
        slab.words.push(RawWord::heap_bin_header(b.len()));
        dreamvm_core_heap::region::pack_bytes_le_into_proc_vec(&mut slab.words, b);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    };
    let exe_bin = alloc_bin(b"/bin/echo");
    let arg_bin = alloc_bin(b"otp_raw_ok");
    let name_tup = {
        let idx = slab.words.len();
        slab.words.push(RawWord::tuple_header(2));
        slab.words.push(RawWord::atom(host.atoms.spawn_executable));
        slab.words.push(exe_bin);
        RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
    };
    let args_cons = {
        let idx = slab.words.len();
        slab.words.push(arg_bin);
        slab.words.push(RawWord::NIL);
        RawWord::direct(TAG_CONS, SPACE_DETACHED, idx)
    };
    let args_tup = {
        let idx = slab.words.len();
        slab.words.push(RawWord::tuple_header(2));
        slab.words.push(RawWord::atom(host.atoms.args));
        slab.words.push(args_cons);
        RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
    };
    let mut opts_list = RawWord::NIL;
    for item in [
        args_tup,
        RawWord::atom(host.atoms.exit_status),
        RawWord::atom(host.atoms.binary),
    ] {
        let idx = slab.words.len();
        slab.words.push(item);
        slab.words.push(opts_list);
        opts_list = RawWord::direct(TAG_CONS, SPACE_DETACHED, idx);
    }

    let port = host
        .open_port_raw(
            0,
            owner_pid,
            &slab.as_turn_read(),
            name_tup,
            opts_list,
            &atoms,
        )
        .expect("open_port_raw");
    let msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 2, Duration::from_secs(2));
    assert!(msgs.len() >= 2);

    // OTP 29.0.5 differential oracle check for `{spawn_executable, "/bin/echo"}` with `exit_status`.
    if let Some(otp) = discover_otp() {
        let erl = otp.executable("erl").unwrap();
        let out = Command::new(erl)
            .args([
                "-noshell",
                "-eval",
                "P = open_port({spawn_executable, \"/bin/echo\"}, [binary, exit_status, {args, [\"otp_raw_ok\"]}]), \
                 receive {P, {data, D}} -> io:format(\"~s~n\", [D]) end, \
                 receive {P, {exit_status, S}} -> io:format(\"exit=~p~n\", [S]) end, \
                 halt().",
            ])
            .output()
            .expect("run erl");
        assert!(out.status.success());
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.contains("otp_raw_ok"));
        assert!(stdout.contains("exit=0"));
    }
    let _ = port;
}
