//! A file read that waits on its source runs off the scheduler, as OTP runs
//! `prim_file` reads on its dirty I/O schedulers: on a VM with a single
//! scheduler, another process keeps running while the read waits, and a
//! reader killed mid-read leaves no descriptor behind.
//!
//! The slow source is a FIFO whose writer holds its data back.

#![cfg(all(unix, feature = "fs"))]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_host_runtime::{Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_test::toolchain::OtpInstallation;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(20);
/// How long the writer holds its data back.
const WRITER_DELAY: Duration = Duration::from_millis(1500);

const PROBE_ERL: &str = r#"-module(dirty_io_probe).
-export([read_while_beating/2, kill_blocked_reader/2]).

%% A reader process reads Size bytes from the FIFO at Path while a beater
%% process wakes every 5 ms. Answers {Data, LongestGapMs}.
read_while_beating(Path, Size) ->
    Self = self(),
    Beater = spawn(fun() -> beat(erlang:monotonic_time(millisecond), 0) end),
    spawn(fun() ->
        {ok, Fd} = file:open(Path, [read, raw, binary]),
        Self ! {read, file:read(Fd, Size)}
    end),
    receive {read, Result} -> ok end,
    Beater ! {stop, Self},
    {ok, Data} = Result,
    receive {gap, Gap} -> {Data, Gap} end.

beat(Last, Gap) ->
    receive
        {stop, From} -> From ! {gap, Gap}
    after 5 ->
        Now = erlang:monotonic_time(millisecond),
        beat(Now, max(Gap, Now - Last))
    end.

%% A reader blocks reading the FIFO at Path and is killed after AfterMs.
kill_blocked_reader(Path, AfterMs) ->
    Self = self(),
    {Reader, Mon} = spawn_monitor(fun() ->
        {ok, Fd} = file:open(Path, [read, raw, binary]),
        Self ! opened,
        file:read(Fd, 5)
    end),
    receive opened -> ok end,
    timer:sleep(AfterMs),
    exit(Reader, kill),
    receive {'DOWN', Mon, process, Reader, Reason} -> Reason end.
"#;

fn compile_erl(otp: &OtpInstallation, name: &str, src: &str) -> Vec<u8> {
    let tmp = tempfile::tempdir().expect("tempdir");
    let erl_path = tmp.path().join(format!("{name}.erl"));
    std::fs::write(&erl_path, src).expect("write .erl");
    let st = Command::new(otp.executable("erlc").expect("erlc"))
        .arg("-o")
        .arg(tmp.path())
        .arg(&erl_path)
        .stdin(Stdio::null())
        .status()
        .expect("erlc");
    assert!(st.success(), "erlc failed for {name}");
    std::fs::read(tmp.path().join(format!("{name}.beam"))).expect("read .beam")
}

fn single_scheduler_vm(otp: &OtpInstallation) -> Vm {
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .schedulers(1)
            .start_application("kernel"),
    )
    .expect("VM boots kernel");
    vm.node()
        .load_beam_bytes(&compile_erl(otp, "dirty_io_probe", PROBE_ERL))
        .expect("probe loads");
    vm
}

fn make_fifo(dir: &Path) -> PathBuf {
    let path = dir.join("slow.fifo");
    let st = Command::new("mkfifo")
        .arg(&path)
        .stdin(Stdio::null())
        .status()
        .expect("mkfifo");
    assert!(st.success(), "mkfifo failed");
    path
}

/// Opens the FIFO for writing (which waits for the reader to open it),
/// writes `hello` after `delay`, and closes it.
fn delayed_writer(path: PathBuf, delay: Duration) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut fifo = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open FIFO for writing");
        std::thread::sleep(delay);
        fifo.write_all(b"hello").expect("write FIFO");
    })
}

fn open_descriptors() -> usize {
    std::fs::read_dir("/proc/self/fd").map_or(0, Iterator::count)
}

#[test]
fn a_waiting_file_read_leaves_the_scheduler_to_other_processes() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = single_scheduler_vm(&otp);
    let dir = tempfile::tempdir().expect("temp dir");
    let fifo = make_fifo(dir.path());
    let writer = delayed_writer(fifo.clone(), WRITER_DELAY);

    let path = OwnedTerm::encode(&fifo.to_string_lossy().into_owned()).expect("path");
    let size = OwnedTerm::encode(&5_i64).expect("size");
    let started = Instant::now();
    let (data, gap): (String, i64) = vm
        .node()
        .eval_blocking(
            "dirty_io_probe",
            "read_while_beating",
            &[path, size],
            TIMEOUT,
        )
        .expect("probe answers");
    let waited = started.elapsed();
    writer.join().expect("writer finishes");

    assert_eq!(data, "hello");
    assert!(waited >= WRITER_DELAY, "the read returned before its data");
    // Inline, the read holds the only scheduler for the whole writer delay.
    assert!(
        gap < 500,
        "a process on the same scheduler waited {gap} ms while a file read waited"
    );
}

#[test]
fn a_reader_killed_while_its_read_waits_leaves_no_descriptor() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = single_scheduler_vm(&otp);
    let dir = tempfile::tempdir().expect("temp dir");
    let fifo = make_fifo(dir.path());
    let baseline = open_descriptors();
    let writer = delayed_writer(fifo.clone(), Duration::from_millis(800));

    let path = OwnedTerm::encode(&fifo.to_string_lossy().into_owned()).expect("path");
    let after = OwnedTerm::encode(&100_i64).expect("delay");
    let reason: Atom = vm
        .node()
        .eval_blocking(
            "dirty_io_probe",
            "kill_blocked_reader",
            &[path, after],
            TIMEOUT,
        )
        .expect("probe answers");
    assert_eq!(reason.as_str(), "killed");
    writer.join().expect("writer finishes");

    // The abandoned read ends once the writer has written; its duplicate of
    // the descriptor closes with it, as does the dead owner's file.
    let deadline = Instant::now() + Duration::from_secs(5);
    while open_descriptors() > baseline && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        open_descriptors(),
        baseline,
        "a descriptor outlived its reader"
    );
    let alive: i64 = vm
        .node()
        .eval_blocking("erlang", "abs", &[-3_i64], TIMEOUT)
        .expect("VM still answers");
    assert_eq!(alive, 3);
}
