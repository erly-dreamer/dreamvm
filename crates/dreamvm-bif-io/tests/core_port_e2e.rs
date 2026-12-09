//! End-to-end OS subprocess (`{spawn_executable, ...}`, `packet: 2`, `exit_status`),
//! `nouse_stdio`, `stderr_to_stdout`, `line`, `eof`, `closed`, and the pinned OTP differential suite
//! for `dreamvm_bif_io::core_port_host`.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_bif_io::core_port_host::{
    CorePortErr, CorePortFraming, CorePortHost, CorePortOpenName, CorePortOpenOpts,
    core_port_packet_header_probe,
};
use dreamvm_core_actor::io_port_driver::PortCmdResult;
use dreamvm_core_actor::kernel::{PidSlotDirectory, fold_signal_into_actor};
use dreamvm_core_actor::{Actor, AsyncActorBody, AsyncPoll, AsyncTurnCtx, LocalTimerWheel};
use dreamvm_core_heap::etf_wire::DetachedEtfSlab;
use dreamvm_core_heap::origin_alloc::OriginAlloc;
use dreamvm_core_word::{AtomTable, RawWord, SPACE_DETACHED, TAG_BOXED, TAG_CONS, TAG_TUPLE};
use dreamvm_test_toolchain::OtpInstallation;

struct NoopBody;
impl AsyncActorBody for NoopBody {
    fn poll_turn(&mut self, _ctx: &mut AsyncTurnCtx<'_>) -> AsyncPoll {
        AsyncPoll::Yield
    }
}

/// A code server of its own for each host, which no other VM shares.
fn fresh_code_server() -> dreamvm_bif_io::CodeServerSource {
    let code = Arc::new(dreamvm_core_code::CodeServer::new());
    Arc::new(move || Arc::clone(&code))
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
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(
        Arc::clone(&dir),
        &atoms,
        fresh_code_server(),
        1024,
        1024 * 1024,
    );

    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    owner.hot.trap_exit = true;
    let mut wheel = LocalTimerWheel::new(1);

    // Spawn `{spawn_executable, "/bin/sh"}` running `head -c 30; head -c 1; exit 7`:
    // the child echoes both framed packets (2 x 15 bytes), then exits 7 once a
    // third command arrives,
    // `packet: 2`, `binary: true`, `exit_status: true`.
    let port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::SpawnExecutable("/bin/sh".into()),
            CorePortOpenOpts {
                args: vec![
                    "-c".into(),
                    "head -c 30; head -c 1 >/dev/null; exit 7".into(),
                ],
                framing: CorePortFraming::Packet(2),
                binary_mode: true,
                exit_status: true,
                ..Default::default()
            },
        )
        .expect("spawn /bin/sh packet:2 port");

    assert!(host.lookup_probe(port).is_alive());
    let (_, os_pid) = host.port_name_and_os_pid(port).expect("port_info");
    assert!(os_pid.is_some_and(|pid| pid > 0));
    // OTP's spawn driver has no control callback.
    assert!(matches!(
        host.port_control(port, owner_pid, 1, &[], &mut Vec::new()),
        Err(CorePortErr::BadArg)
    ));

    // Send two packets synchronously via `port_command` (`packet: 2` frames outbound!).
    let res1 = host
        .port_command(port, owner_pid, Some(b"hello_packet2"), 0, &mut Vec::new())
        .expect("port_command 1");
    assert_eq!(res1, PortCmdResult::SyncOk);
    let res2 = host
        .port_command(port, owner_pid, Some(b"second_frame!"), 0, &mut Vec::new())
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

    // The third command lets the child exit.
    host.port_command(port, owner_pid, Some(b"x"), 0, &mut Vec::new())
        .expect("port_command 3");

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
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(
        Arc::clone(&dir),
        &atoms,
        fresh_code_server(),
        1024,
        1024 * 1024,
    );

    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    let mut wheel = LocalTimerWheel::new(1);

    // 1. `{spawn, ...}` with `line`, `stderr_to_stdout`, `eof`, `binary: true`, `env`, `cd`.
    let port = host
        .open_port(
            0,
            owner_pid,
            // As in OTP, `spawn` execs its command line, so a command list needs
            // its own shell.
            CorePortOpenName::Spawn(
                "/bin/sh -c 'echo out1; echo err2 1>&2; echo $CORE_PORT_VAR'".into(),
            ),
            CorePortOpenOpts {
                framing: CorePortFraming::Line(256),
                binary_mode: true,
                stderr_to_stdout: true,
                eof: true,
                env: vec![(b"CORE_PORT_VAR".to_vec(), Some(b"env_ok".to_vec()))],
                cd: Some("/tmp".into()),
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
    host.port_close_msg(port, owner_pid, &mut Vec::new())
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
                CorePortOpenName::Spawn("cat <&3 >&4".into()),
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
            host.port_command(port_34, owner_pid, Some(b"fd34"), 0, &mut Vec::new())
                .unwrap(),
            PortCmdResult::SyncOk
        );
        let fd34_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 1, Duration::from_secs(2));
        assert_eq!(fd34_msgs.len(), 1);
        host.close_port(port_34, host.atoms.normal).unwrap();
    }

    let probe = core_port_packet_header_probe(&[0x00, 0x03, b'a', b'b', b'c'], 2);
    assert_eq!(probe.lo, 3);
    assert_eq!(probe.hi, 2);
}

/// A command argument that is a byte-length sub-binary starting three bits into
/// its root binary, as a bit-syntax window gives, opens the port.
#[test]
fn open_port_raw_accepts_an_argument_that_starts_between_bytes() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, fresh_code_server(), 64, 65536);
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    let mut wheel = LocalTimerWheel::new(1);

    // `<<5:3, "bitoff"/binary, 0:5>>` shifted into whole bytes, and the window
    // over it that skips the first three bits.
    let text = b"bitoff";
    let mut root = vec![0u8; text.len() + 1];
    for (i, byte) in text.iter().enumerate() {
        root[i] |= byte >> 3;
        root[i + 1] |= byte << 5;
    }
    let mut slab = DetachedEtfSlab::new();
    let mut alloc_bin = |b: &[u8]| {
        let idx = slab.words.len();
        slab.words.push(RawWord::heap_bin_header(b.len()));
        dreamvm_core_heap::region::pack_bytes_le_into_proc_vec(&mut slab.words, b);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    };
    let exe_bin = alloc_bin(b"/bin/echo");
    let root_bin = alloc_bin(&root);
    let arg_bin = {
        let idx = slab.words.len();
        slab.words.push(RawWord::sub_bin_header(0, 3));
        slab.words.push(root_bin);
        slab.words.push(RawWord(0));
        slab.words.push(RawWord(text.len() as u64));
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    };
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

    host.open_port_raw(
        0,
        owner_pid,
        &slab.as_turn_read(),
        name_tup,
        opts_list,
        &atoms,
        &mut Vec::new(),
    )
    .expect("a window that starts between bytes is a valid argument");
    let msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 2, Duration::from_secs(2));
    assert!(msgs.len() >= 2);
}

#[test]
fn parse_open_port_raw_terms_and_otp_differential() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, fresh_code_server(), 64, 65536);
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
            &mut Vec::new(),
        )
        .expect("open_port_raw");
    let msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 2, Duration::from_secs(2));
    assert!(msgs.len() >= 2);

    // The pinned OTP differential oracle check for `{spawn_executable, "/bin/echo"}` with `exit_status`.
    if let Some(otp) = discover_otp() {
        let erl = otp.executable("erl").unwrap();
        let out = Command::new(erl)
            .stdin(Stdio::null())
            .env("ERL_CRASH_DUMP", "/dev/null")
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

#[test]
fn otp_differential_line_bare_cr_crlf_eof_and_list_vs_binary_and_env_false() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, fresh_code_server(), 64, 65536);
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    let mut wheel = LocalTimerWheel::new(1);

    // 1. `{line, 5}` + `binary` + `eof` on `"ab\rcd\nef\r\ngh\r"`:
    // Bare `\r` is content (`<<"ab\rcd">>` fits `cap = 5` and terminates at `\n`),
    // `\r\n` strips `\r\n` (`<<"ef">>`), and trailing `\r` at EOF flushes as `{noeol, <<"gh\r">>}`!
    let line_port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::Spawn("printf 'ab\\rcd\\nef\\r\\ngh\\r'".into()),
            CorePortOpenOpts {
                framing: CorePortFraming::Line(5),
                binary_mode: true,
                eof: true,
                ..Default::default()
            },
        )
        .expect("spawn line:5 port");

    let msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 4, Duration::from_secs(3));
    assert_eq!(msgs.len(), 4);

    let decode_line_msg = |actor: &Actor, msg: RawWord| -> (u32, Vec<u8>) {
        actor
            .exec
            .heap
            .with_turn_read(msg, |read, bw| {
                let data_tup = read.tuple_element_1based(bw, 2).unwrap();
                let line_tup = read.tuple_element_1based(data_tup, 2).unwrap();
                let tag = read
                    .tuple_element_1based(line_tup, 1)
                    .unwrap()
                    .raw()
                    .as_atom()
                    .unwrap();
                let bin_w = read.tuple_element_1based(line_tup, 2).unwrap().raw();
                let slice = read.space_slice(bin_w.0);
                let idx = bin_w.ptr_index();
                let len = RawWord::header_payload(slice[idx].0);
                let mut out = Vec::with_capacity(len);
                let mut rem = len;
                for w in &slice[idx + 1..idx + 1 + len.div_ceil(8)] {
                    let take = rem.min(8);
                    out.extend_from_slice(&w.0.to_le_bytes()[..take]);
                    rem -= take;
                }
                (tag, out)
            })
            .unwrap()
    };

    assert_eq!(
        decode_line_msg(&owner, msgs[0]),
        (host.atoms.eol, b"ab\rcd".to_vec())
    );
    assert_eq!(
        decode_line_msg(&owner, msgs[1]),
        (host.atoms.eol, b"ef".to_vec())
    );
    assert_eq!(
        decode_line_msg(&owner, msgs[2]),
        (host.atoms.noeol, b"gh\r".to_vec())
    );

    // Verify `port_info` tracks `input_bytes` and `input_msgs` in `line` mode too!
    let info = host.port_info(line_port).expect("line port_info");
    assert_eq!(info.input_msgs, 3);
    assert_eq!(info.input_bytes, 10);
    host.close_port(line_port, host.atoms.normal).unwrap();

    // Verify directly against the live pinned OTP `erl`!
    if let Some(otp) = discover_otp() {
        let erl = otp.executable("erl").unwrap();
        let out = Command::new(erl)
            .stdin(Stdio::null())
            .env("ERL_CRASH_DUMP", "/dev/null")
            .args([
                "-noshell",
                "-eval",
                "P = open_port({spawn, \"printf 'ab\\\\rcd\\\\nef\\\\r\\\\ngh\\\\r'\"}, [{line, 5}, binary, eof]), \
                 Collect = fun F(Acc) -> receive {P, {data, X}} -> F([X | Acc]); {P, eof} -> lists:reverse([eof | Acc]) end end, \
                 [{eol, <<\"ab\\rcd\">>}, {eol, <<\"ef\">>}, {noeol, <<\"gh\\r\">>}, eof] = Collect([]), \
                 io:format(\"line_oracle_ok~n\"), halt().",
            ])
            .output()
            .expect("run erl line oracle");
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("line_oracle_ok"));
    }

    // 2. `list` mode (`binary_mode: false`) + `env` `{Key, false}` removing inherited `HOME`!
    let list_port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::Spawn("printf '%s' \"${HOME:-UNSET_OK}\"".into()),
            CorePortOpenOpts {
                binary_mode: false,
                eof: true,
                // Remove inherited `HOME` using `None` (`{Key, false}` in OTP `open_port/2`)!
                env: vec![(b"HOME".to_vec(), None)],
                ..Default::default()
            },
        )
        .expect("spawn list + env remove port");

    let list_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 2, Duration::from_secs(3));
    assert_eq!(list_msgs.len(), 2);
    let chars: Vec<u8> = owner
        .exec
        .heap
        .with_turn_read(list_msgs[0], |read, bw| {
            let data_tup = read.tuple_element_1based(bw, 2).unwrap();
            let mut cur = read.tuple_element_1based(data_tup, 2).unwrap();
            let mut bytes = Vec::new();
            while let Some((h, t)) = read.as_cons(cur) {
                bytes.push(h.raw().as_small().unwrap() as u8);
                cur = t;
            }
            bytes
        })
        .unwrap();
    assert_eq!(chars, b"UNSET_OK");
    let list_info = host.port_info(list_port).expect("list port_info");
    assert_eq!(list_info.input_bytes, 8);
    assert_eq!(list_info.input_msgs, 1);
    host.close_port(list_port, host.atoms.normal).unwrap();
}

#[test]
fn packet_4_split_coalesced_reads_and_oversize_packet_cap() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    // Small `max_buffer_bytes = 4096` so any `{packet, 4}` header > 4096 bytes trips immediately!
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, fresh_code_server(), 64, 4096);
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    owner.hot.trap_exit = true;
    let mut wheel = LocalTimerWheel::new(1);

    // 1. Split + coalesced `{packet, 4}` reads across multiple pipe writes!
    let pkt_port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::Spawn(
                "/bin/sh -c \"printf '\\000\\000\\000\\005hel'; sleep 0.02; printf 'lo\\000\\000\\000\\003abc'\""
                    .into(),
            ),
            CorePortOpenOpts {
                framing: CorePortFraming::Packet(4),
                binary_mode: true,
                ..Default::default()
            },
        )
        .expect("spawn packet:4 split/coalesced port");
    let msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 3, Duration::from_secs(3));
    assert_eq!(msgs.len(), 3); // 2 data frames + {'EXIT', Port, normal}

    // 2. Malicious `{packet, 4}` header declaring `0x1000_0000` (`256 MiB` > `4096` cap)
    // must immediately abort and close the port with `{'EXIT', Port, enomem}`, as OTP does when it cannot buffer a packet.
    let bomb_port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::Spawn(
                // The child outlives its port; keep it off the test's stderr.
                "/bin/sh -c \"printf '\\020\\000\\000\\000'; exec sleep 30\" 2>/dev/null".into(),
            ),
            CorePortOpenOpts {
                framing: CorePortFraming::Packet(4),
                binary_mode: true,
                ..Default::default()
            },
        )
        .expect("spawn oversize packet:4 port");
    let bomb_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 1, Duration::from_secs(3));
    assert_eq!(bomb_msgs.len(), 1);
    owner
        .exec
        .heap
        .with_turn_read(bomb_msgs[0], |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(3));
            assert_eq!(read.tuple_element_1based(bw, 2).unwrap().raw(), bomb_port);
            assert_eq!(
                read.tuple_element_1based(bw, 3).unwrap().raw().as_atom(),
                Some(host.atoms.enomem)
            );
        })
        .unwrap();
    assert!(!host.lookup_probe(pkt_port).is_alive());
    assert!(!host.lookup_probe(bomb_port).is_alive());
}

#[test]
fn in_only_ebadf_out_only_stay_open_and_closed_children_reaped() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, fresh_code_server(), 64, 65536);
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    owner.hot.trap_exit = true;
    let mut wheel = LocalTimerWheel::new(1);

    // 1. `[in]`-only port (`write: false`): `port_command` closes port with `{'EXIT', Port, ebadf}`!
    let in_port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::Spawn("sleep 30 2>/dev/null".into()),
            CorePortOpenOpts {
                read: true,
                write: false,
                ..Default::default()
            },
        )
        .expect("open [in]-only port");
    // The command was delivered before the driver failed the port: OTP answers `true`.
    assert!(matches!(
        host.port_command(in_port, owner_pid, Some(b"disallowed"), 0, &mut Vec::new()),
        Ok(PortCmdResult::SyncOk)
    ));
    let in_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 1, Duration::from_secs(2));
    assert_eq!(in_msgs.len(), 1);
    owner
        .exec
        .heap
        .with_turn_read(in_msgs[0], |read, bw| {
            assert_eq!(read.tuple_arity(bw), Some(3));
            assert_eq!(read.tuple_element_1based(bw, 2).unwrap().raw(), in_port);
            assert_eq!(
                read.tuple_element_1based(bw, 3).unwrap().raw().as_atom(),
                Some(host.atoms.ebadf)
            );
        })
        .unwrap();

    // 2. `[out]`-only port (`read: false, write: true`): stays alive on spawn, accepts `port_command`,
    // and delivers `{Port, {exit_status, 0}}` once `head` has read the payload and exits!
    let out_port = host
        .open_port(
            0,
            owner_pid,
            CorePortOpenName::Spawn("head -c 12 >/dev/null".into()),
            CorePortOpenOpts {
                read: false,
                write: true,
                exit_status: true,
                ..Default::default()
            },
        )
        .expect("open [out]-only port");
    assert!(
        host.lookup_probe(out_port).is_alive(),
        "[out]-only port must stay open while child runs"
    );
    assert_eq!(
        host.port_command(
            out_port,
            owner_pid,
            Some(b"sink_payload"),
            0,
            &mut Vec::new()
        )
        .unwrap(),
        PortCmdResult::SyncOk
    );
    let out_msgs = wait_for_msgs(&mut owner, &dir, &mut wheel, 2, Duration::from_secs(2));
    assert_eq!(out_msgs.len(), 2); // {Port, {exit_status, 0}} + {'EXIT', Port, normal}

    // 3. `close_port` and `on_linked_process_exit` close the pipes and leave a
    // long-lived child (`sleep 60`) running, as OTP's spawn driver `stop` does
    // (`sys_drivers.c`). Once the child exits it is reaped: no zombie remains.
    for via_owner_exit in [false, true] {
        let sleep_port = host
            .open_port(
                0,
                owner_pid,
                CorePortOpenName::SpawnExecutable("/bin/sleep".into()),
                CorePortOpenOpts {
                    args: vec!["60".into()],
                    ..Default::default()
                },
            )
            .expect("spawn /bin/sleep 60");
        #[cfg(target_os = "linux")]
        let os_pid = host
            .port_name_and_os_pid(sleep_port)
            .and_then(|(_, pid)| pid)
            .expect("spawned child's os_pid");
        #[cfg(target_os = "linux")]
        assert!(
            std::path::Path::new(&format!("/proc/{os_pid}")).exists(),
            "child /bin/sleep must be running before close"
        );

        if via_owner_exit {
            assert_eq!(
                host.on_linked_process_exit(
                    owner_pid,
                    &dreamvm_core_actor::kernel::DetachedTerm::immediate(RawWord::atom(
                        host.atoms.normal
                    ))
                ),
                1
            );
        } else {
            host.close_port(sleep_port, host.atoms.normal).unwrap();
            let _ = drain_mailbox_msgs(&mut owner, &dir, &mut wheel);
        }

        #[cfg(target_os = "linux")]
        {
            let proc_path = format!("/proc/{os_pid}");
            let stat = || std::fs::read_to_string(format!("{proc_path}/stat")).ok();
            std::thread::sleep(Duration::from_millis(200));
            let state = stat().and_then(|s| s.rsplit(") ").next()?.chars().next());
            assert!(
                matches!(state, Some('S' | 'R')),
                "child pid {os_pid} outlives its closed port, as in OTP (state {state:?})"
            );
            let killed = std::process::Command::new("kill")
                .arg(os_pid.to_string())
                .status()
                .expect("run kill");
            assert!(killed.success());
            let deadline = Instant::now() + Duration::from_secs(2);
            while std::path::Path::new(&proc_path).exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                !std::path::Path::new(&proc_path).exists(),
                "child pid {os_pid} is reaped once it exits (no zombie)"
            );
        }
    }
}

/// `open_port({fd, In, Out}, Opts)` opens the `fd` driver over the VM's own
/// descriptors (`peer`'s `standard_io` control channel is `{fd, 0, 1}`): a port
/// named `"In/Out"` with no OS process. Only the standard streams can be taken
/// without `unsafe`, so another descriptor is refused rather than served.
#[test]
fn fd_port_opens_over_the_standard_streams_only() {
    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        1,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, fresh_code_server(), 64, 65536);
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let _owner = make_actor(owner_pid);

    let mut slab = DetachedEtfSlab::new();
    let mut fd_name = |input: i64, output: i64| {
        let idx = slab.words.len();
        slab.words.push(RawWord::tuple_header(3));
        slab.words.push(RawWord::atom(host.atoms.fd));
        slab.words.push(RawWord::small(input));
        slab.words.push(RawWord::small(output));
        RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx)
    };
    let standard = fd_name(0, 1);
    let other = fd_name(7, 9);
    // `[out]`: the port only writes, so it does not read the test's stdin.
    let opts = {
        let idx = slab.words.len();
        slab.words.push(RawWord::atom(atoms.intern("out")));
        slab.words.push(RawWord::NIL);
        RawWord::direct(TAG_CONS, SPACE_DETACHED, idx)
    };

    let port = host
        .open_port_raw(
            0,
            owner_pid,
            &slab.as_turn_read(),
            standard,
            opts,
            &atoms,
            &mut Vec::new(),
        )
        .expect("open_port({fd, 0, 1}, [out])");
    assert_eq!(
        host.port_name_and_os_pid(port),
        Some((b"0/1".to_vec(), None))
    );
    assert!(
        host.open_port_raw(
            0,
            owner_pid,
            &slab.as_turn_read(),
            other,
            opts,
            &atoms,
            &mut Vec::new()
        )
        .is_err()
    );
}

/// The `inet_drv.c` request numbers below, and what they are offset by.
#[cfg(unix)]
mod inet_req {
    pub const MAGIC: u32 = 0x03f1_a300;
    pub const OPEN: u32 = 1;
    pub const BIND: u32 = 6;
    pub const SETOPTS: u32 = 7;
    pub const GETOPTS: u32 = 8;
}

/// The `port_control` replies of a fresh `driver` port in the pinned OTP, one
/// line of space-separated bytes each. `then` runs with the port bound to `P`.
#[cfg(unix)]
fn otp_inet_replies(
    otp: &OtpInstallation,
    driver: &str,
    requests: &[(u32, Vec<u8>)],
    then: &str,
) -> Vec<String> {
    let requests: Vec<String> = requests
        .iter()
        .map(|(req, data)| format!("{{{},{data:?}}}", inet_req::MAGIC + req))
        .collect();
    let expr = format!(
        "P = open_port({{spawn_driver, \"{driver}\"}}, [binary]), \
         Show = fun(R) -> io:format(\"~w~n\", [binary_to_list(iolist_to_binary(R))]) end, \
         [Show(port_control(P, C, D)) || {{C, D}} <- [{}]], {then} halt().",
        requests.join(",")
    );
    let out = Command::new(otp.executable("erl").expect("erl executable"))
        .stdin(Stdio::null())
        .env("ERL_CRASH_DUMP", "/dev/null")
        .args(["-noshell", "-eval", &expr])
        .output()
        .expect("run erl inet oracle");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "erl failed on {expr}: {stdout}");
    stdout.lines().map(|l| l.replace(',', ", ")).collect()
}

/// DREAM's `tcp_inet` and `udp_inet` answer option requests as the pinned
/// drivers do, where `inet`'s own calls do not reach them in the same order.
#[cfg(unix)]
#[test]
fn inet_option_replies_match_the_pinned_drivers() {
    use dreamvm_bif_io::InetProto;
    use inet_req::{BIND, GETOPTS, MAGIC, OPEN, SETOPTS};

    #[cfg(target_os = "linux")]
    const MULTICAST_IF: u8 = 11;
    const ACTIVE: u8 = 22;
    #[cfg(target_os = "linux")]
    const MODE: u8 = 24;
    const UNKNOWN: u8 = 200;
    let rec = |code: u8, value: i32| [&[code][..], &value.to_be_bytes()].concat();
    #[cfg(target_os = "linux")]
    let raw = |level: i32, name: i32| {
        let header = [34];
        let len = 4i32.to_be_bytes();
        [
            &header[..],
            &level.to_be_bytes(),
            &name.to_be_bytes(),
            &[0],
            &len,
        ]
        .concat()
    };

    let atoms = Arc::new(AtomTable::with_bootstrap());
    let dir = PidSlotDirectory::new(
        2,
        atoms.intern("kill"),
        atoms.intern("killed"),
        atoms.intern("noproc"),
    );
    let host = CorePortHost::new(Arc::clone(&dir), &atoms, fresh_code_server(), 64, 65_536);
    let (_, owner_pid, _) = dir.reserve_pid_on(0);
    let mut owner = make_actor(owner_pid);
    let mut wheel = LocalTimerWheel::new(1);
    let control = |port: RawWord, req: u32, data: &[u8]| {
        host.port_control(port, owner_pid, MAGIC + req, data, &mut Vec::new())
            .expect("port_control")
    };
    let open = |proto: InetProto| {
        let name = CorePortOpenName::Inet(proto, b"inet".to_vec());
        let opts = CorePortOpenOpts {
            binary_mode: true,
            ..Default::default()
        };
        host.open_port(0, owner_pid, name, opts).expect("open port")
    };
    let replies = |port: RawWord, requests: &[(u32, Vec<u8>)]| -> Vec<String> {
        requests
            .iter()
            .map(|(req, data)| format!("{:?}", control(port, *req, data)))
            .collect()
    };
    let otp = discover_otp();

    // Before OPEN the driver has no socket type, so it ignores the options of
    // one: high_watermark, low_watermark, send_timeout, delay_send,
    // send_timeout_close, and UDP's read_packets.
    let stream = vec![27, 28, 30, 31, 35];
    let stream_set: Vec<u8> = stream.iter().flat_map(|&code| rec(code, 1)).collect();
    let tcp_requests = [
        (SETOPTS, stream_set.clone()),
        (GETOPTS, stream.clone()),
        (OPEN, vec![1, 1, 1]),
        (GETOPTS, stream.clone()),
        (SETOPTS, stream_set),
        (GETOPTS, stream),
    ];
    let udp_requests = [
        (SETOPTS, rec(33, 0)),
        (GETOPTS, vec![33]),
        (OPEN, vec![1, 2, 2]),
        (GETOPTS, vec![33]),
        (SETOPTS, rec(33, 0)),
    ];
    let tcp = replies(open(InetProto::Tcp), &tcp_requests);
    let udp = replies(open(InetProto::Udp), &udp_requests);
    assert_eq!(tcp[1], "[1]");
    assert_eq!(udp[1], "[1]");
    if let Some(otp) = &otp {
        assert_eq!(tcp, otp_inet_replies(otp, "tcp_inet", &tcp_requests, ""));
        assert_eq!(udp, otp_inet_replies(otp, "udp_inet", &udp_requests, ""));
    }

    // The kernel gets a multicast interface in network order, as `raw` reads it
    // back. OTP's own `multicast_if` reply has the family where the value ends
    // and leaves the value's bytes unset; DREAM puts the interface there.
    #[cfg(target_os = "linux")]
    for (family, value, raw_get, interface) in [
        (
            1,
            i32::from_be_bytes([127, 0, 0, 1]),
            raw(libc::IPPROTO_IP, libc::IP_MULTICAST_IF),
            [127, 0, 0, 1],
        ),
        (
            2,
            1i32.to_be(),
            raw(libc::IPPROTO_IPV6, libc::IPV6_MULTICAST_IF),
            [0, 0, 0, 1],
        ),
    ] {
        let requests = [
            (OPEN, vec![family, 2, 2]),
            (SETOPTS, rec(MULTICAST_IF, value)),
            (GETOPTS, raw_get),
            (GETOPTS, vec![MULTICAST_IF, MODE]),
        ];
        let port = open(InetProto::Udp);
        if control(port, OPEN, &[family, 2, 2]) != [1] {
            continue; // No IPv6 on this host.
        }
        let port = open(InetProto::Udp);
        let ours = replies(port, &requests);
        let reply = |value: [u8; 4]| {
            let tail = [&[0, 0, 0, family][..], &rec(MODE, 0)].concat();
            [&[1, MULTICAST_IF][..], &value, &tail].concat()
        };
        assert_eq!(ours[3], format!("{:?}", reply(interface)));
        let Some(otp) = &otp else { continue };
        // `inet:getopts/2` decodes those unset bytes, whatever they are.
        let wrapper = "{ok, [{multicast_if, _}, {mode, list}]} = \
                       inet:getopts(P, [multicast_if, mode]),";
        let theirs = otp_inet_replies(otp, "udp_inet", &requests, wrapper);
        assert_eq!(ours[..3], theirs[..3]);
        let around_value = |line: &str| -> Vec<String> {
            let bytes: Vec<String> = line
                .trim_matches(['[', ']'])
                .split(", ")
                .map(str::to_owned)
                .collect();
            [&bytes[..2], &bytes[6..]].concat()
        };
        assert_eq!(around_value(&ours[3]), around_value(&theirs[3]));
    }

    // A SETOPTS that fails after `{active, true}` leaves the socket active but
    // unread, until a later one changes the mode again.
    let failing = [
        (OPEN, vec![1, 2, 2]),
        (SETOPTS, [rec(ACTIVE, 1), rec(UNKNOWN, 1)].concat()),
        (GETOPTS, vec![ACTIVE]),
    ];
    let port = open(InetProto::Udp);
    let mut ours = replies(port, &failing);
    let [1, hi, lo] = control(port, BIND, &[1, 0, 0, 127, 0, 0, 1])[..] else {
        panic!("bind");
    };
    let sender = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind sender");
    let to = ("127.0.0.1", u16::from_be_bytes([hi, lo]));
    sender.send_to(b"x", to).expect("send");
    let quiet = Duration::from_millis(200);
    for (modes, wait) in [
        (&[][..], quiet),
        (&[1][..], quiet),
        (&[0, 1][..], Duration::from_secs(5)),
    ] {
        for &mode in modes {
            assert_eq!(control(port, SETOPTS, &rec(ACTIVE, mode)), [1]);
        }
        let count = wait_for_msgs(&mut owner, &dir, &mut wheel, 1, wait).len();
        ours.push(format!("[{count}]"));
    }
    assert_eq!(
        ours[1..],
        [
            "[0, 101, 105, 110, 118, 97, 108]",
            "[1, 22, 0, 0, 0, 1]",
            "[0]",
            "[0]",
            "[1]"
        ]
    );
    if let Some(otp) = &otp {
        let then = format!(
            "<<1, To:16>> = iolist_to_binary(port_control(P, {}, [1,0,0,127,0,0,1])), \
             {{ok, S}} = gen_udp:open(0, []), ok = gen_udp:send(S, {{127,0,0,1}}, To, \"x\"), \
             Count = fun(Ms) -> \
                 [port_control(P, {}, [22,0,0,0,M]) || M <- Ms], \
                 Show([receive {{udp, P, _, _, _}} -> 1 after 500 -> 0 end]) end, \
             Count([]), Count([1]), Count([0,1]),",
            MAGIC + BIND,
            MAGIC + SETOPTS
        );
        assert_eq!(ours, otp_inet_replies(otp, "udp_inet", &failing, &then));
    }
}
