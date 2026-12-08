//! A file read, or a network-namespace open, that waits on its source runs
//! off the scheduler, as OTP runs `prim_file` reads and `nif_getifaddrs` on
//! its dirty I/O schedulers: on a VM with a single scheduler, another process
//! keeps running while the call waits, and a reader killed mid-read leaves no
//! descriptor behind. A sendfile whose caller dies before its job runs leaves
//! the socket usable, and repeated calls from one warmed call site leave no
//! job behind.
//!
//! The slow source is a FIFO whose writer holds back its data or its open.

#![cfg(all(unix, feature = "fs"))]

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dreamvm_bif_macro::bif;
#[cfg(feature = "jit")]
use dreamvm_host_runtime::core_vm::{CoreJitBackend, VmIsolate};
use dreamvm_host_runtime::{Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_test_toolchain::OtpInstallation;
use erly_symbols::Atom;
#[cfg(feature = "jit")]
#[path = "support/selected_value.rs"]
mod selected_value;

const TIMEOUT: Duration = Duration::from_secs(20);
/// How long the writer holds its data back.
const WRITER_DELAY: Duration = Duration::from_millis(1500);

const PROBE_ERL: &str = r#"-module(dirty_io_probe).
-export([read_while_beating/2, getifaddrs_while_beating/1, kill_blocked_reader/2,
         read_file_repeatedly/2, sendfile_after_abandoned/3]).

%% Reads Size bytes from the FIFO at Path. Answers {Data, LongestGapMs}.
read_while_beating(Path, Size) ->
    while_beating(fun() ->
        {ok, Fd} = file:open(Path, [read, raw, binary]),
        {ok, Data} = file:read(Fd, Size),
        Data
    end).

%% Lists interfaces in the namespace named by the file at Path. Answers
%% {Result, LongestGapMs}.
getifaddrs_while_beating(Path) ->
    while_beating(fun() -> prim_net:getifaddrs(#{netns => binary_to_list(Path)}) end).

%% Runs Fun in a process of its own while a beater process wakes every 5 ms.
%% Answers {Result, LongestGapMs}.
while_beating(Fun) ->
    Self = self(),
    Beater = spawn(fun() -> Self ! beating, beat(erlang:monotonic_time(millisecond), 0) end),
    receive beating -> ok end,
    spawn(fun() -> Self ! {done, Fun()} end),
    receive {done, Result} -> ok end,
    Beater ! {stop, Self},
    receive {gap, Gap} -> {Result, Gap} end.

beat(Last, Gap) ->
    receive
        {stop, From} ->
            From ! {gap, max(Gap, erlang:monotonic_time(millisecond) - Last)}
    after 5 ->
        Now = erlang:monotonic_time(millisecond),
        beat(Now, max(Gap, Now - Last))
    end.

%% Reads the file at Path N times from one call site, answering the most
%% dirty jobs left in flight after any one call.
read_file_repeatedly(Path, N) -> read_file_repeatedly(Path, N, 0).

read_file_repeatedly(_, 0, Most) -> Most;
read_file_repeatedly(Path, N, Most) ->
    {ok, _} = prim_file:read_file(Path),
    Left = dirty_io_native:dirty_jobs_in_flight(),
    read_file_repeatedly(Path, N - 1, max(Most, Left)).

%% Queues a sendfile of File behind Blockers waiting FIFO opens (enough to
%% occupy every dirty I/O worker), kills its caller before the job runs, and
%% then sends File again from this process once the workers are free.
%% Answers {SecondResult, BytesReceived}.
sendfile_after_abandoned(Fifo, File, Blockers) ->
    {ok, L} = socket:open(inet, stream, tcp),
    ok = socket:bind(L, #{family => inet, addr => loopback, port => 0}),
    ok = socket:listen(L),
    {ok, #{port := Port}} = socket:sockname(L),
    {ok, C} = socket:open(inet, stream, tcp),
    ok = socket:connect(C, #{family => inet, addr => loopback, port => Port}),
    {ok, A} = socket:accept(L),
    %% A raw file serves only the process that opened it, so each sender
    %% opens its own, before the workers are taken.
    {ok, Fd} = file:open(File, [read, raw, binary]),
    Self = self(),
    {Sender, Mon} = spawn_monitor(fun() ->
        {ok, SenderFd} = file:open(File, [read, raw, binary]),
        Self ! opened,
        receive go -> ok end,
        socket:sendfile(C, SenderFd, 0, 0, infinity)
    end),
    receive opened -> ok end,
    [spawn(fun() -> file:open(Fifo, [read, raw, binary]) end)
     || _ <- lists:seq(1, Blockers)],
    timer:sleep(200),
    Sender ! go,
    timer:sleep(200),
    {status, waiting} = erlang:process_info(Sender, status),
    exit(Sender, kill),
    receive {'DOWN', Mon, process, Sender, killed} -> ok end,
    case send_again(C, Fd, erlang:monotonic_time(millisecond) + 5000) of
        {ok, Sent} = Result ->
            {ok, Got} = socket:recv(A, Sent, 5000),
            {Result, byte_size(Got)};
        Failed ->
            {Failed, 0}
    end.

%% Once the abandoned job is dropped the socket takes a new sendfile.
send_again(C, Fd, Deadline) ->
    case socket:sendfile(C, Fd, 0, 0, 5000) of
        {error, {invalid, state}} = Busy ->
            case erlang:monotonic_time(millisecond) < Deadline of
                true -> timer:sleep(50), send_again(C, Fd, Deadline);
                false -> Busy
            end;
        Other -> Other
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

/// How many dirty I/O jobs are in flight for this VM's processes.
#[bif(module = "dirty_io_native", typed)]
pub fn dirty_jobs_in_flight(env: &mut dreamvm_core_bif::CoreBifEnv<'_, '_, '_>) -> u64 {
    dreamvm_nif::typed_bif::in_flight_dirty_bif_count(env.resources.table_id()) as u64
}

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
        .load_beam_bytes_blocking(&compile_erl(otp, "dirty_io_probe", PROBE_ERL))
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

/// Opens the FIFO for writing once a reader has it open (giving up after
/// [`TIMEOUT`], so a failed run cannot leave it waiting), which lets the
/// reader's waiting open return. Answers whether it opened.
fn open_writer(path: &Path) -> Option<std::fs::File> {
    let give_up = Instant::now() + TIMEOUT;
    loop {
        // A non-blocking open fails until a reader has the FIFO open.
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc_nonblock())
            .open(path)
        {
            Ok(fifo) => return Some(fifo),
            Err(_) if Instant::now() < give_up => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return None,
        }
    }
}

fn libc_nonblock() -> i32 {
    rustix::fs::OFlags::NONBLOCK.bits() as i32
}

/// Opens the FIFO for writing once its reader has, writes `hello` after
/// `delay`, and closes it. Answers whether it wrote.
fn delayed_writer(path: PathBuf, delay: Duration) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        let Some(mut fifo) = open_writer(&path) else {
            return false;
        };
        std::thread::sleep(delay);
        fifo.write_all(b"hello").is_ok()
    })
}

/// After `delay`, opens the FIFO for writing once a reader has it open,
/// which lets every waiting reader's open return, and closes it. Answers
/// whether it opened.
#[cfg(feature = "net")]
fn late_writer(path: PathBuf, delay: Duration) -> std::thread::JoinHandle<bool> {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        open_writer(&path).is_some()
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
    assert!(
        writer.join().expect("writer thread"),
        "the probe never opened the FIFO"
    );

    assert_eq!(data, "hello");
    assert!(waited >= WRITER_DELAY, "the read returned before its data");
    // Inline, the read holds the only scheduler for the whole writer delay.
    assert!(
        gap < 500,
        "a process on the same scheduler waited {gap} ms while a file read waited"
    );
}

#[cfg(all(target_os = "linux", feature = "net"))]
#[test]
fn a_waiting_network_namespace_open_leaves_the_scheduler_to_other_processes() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = single_scheduler_vm(&otp);
    let dir = tempfile::tempdir().expect("temp dir");
    let fifo = make_fifo(dir.path());
    let writer = late_writer(fifo.clone(), WRITER_DELAY);

    let path = OwnedTerm::encode(&fifo.to_string_lossy().into_owned()).expect("path");
    let started = Instant::now();
    let (listed, gap): ((Atom, Atom), i64) = vm
        .node()
        .eval_blocking(
            "dirty_io_probe",
            "getifaddrs_while_beating",
            &[path],
            TIMEOUT,
        )
        .expect("probe answers");
    let waited = started.elapsed();
    assert!(
        writer.join().expect("writer thread"),
        "the probe never opened the FIFO"
    );

    // A FIFO is no network namespace, which `setns(2)` refuses once its open
    // returns.
    assert_eq!((listed.0.as_str(), listed.1.as_str()), ("error", "einval"));
    assert!(
        waited >= WRITER_DELAY,
        "the open returned before its writer"
    );
    assert!(
        gap < 500,
        "a process on the same scheduler waited {gap} ms while a namespace open waited"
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
    assert!(
        writer.join().expect("writer thread"),
        "the probe never opened the FIFO"
    );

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
        .eval_blocking("erlang", "abs", [-3_i64], TIMEOUT)
        .expect("VM still answers");
    assert_eq!(alive, 3);
}

/// Runs the cluster through a shared Cranelift engine, as the product's JIT
/// does, so a hot call site reaches its native function through the JIT.
#[cfg(feature = "jit")]
struct TestJitBackend {
    engine: dreamvm_core_jit::SharedJitEngine,
}

#[cfg(feature = "jit")]
impl CoreJitBackend for TestJitBackend {
    fn run_cluster_until_quiescent(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, String> {
        self.engine
            .run_sim_cluster_tiered_until_quiescent(cluster, reduction_budget, max_turns)
            .map_err(|e| e.to_string())
    }

    fn park_cluster_until_halt_or_stop(
        &mut self,
        cluster: &mut dreamvm_core_exec::SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Result<Option<i32>, String> {
        Ok(self
            .engine
            .park_sim_cluster_until_halt_or_stop(cluster, reduction_budget, stop_flag))
    }

    fn multi_pool_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> Option<dreamvm_core_exec::cluster::CustomBeamFactory> {
        Some(self.engine.custom_beam_factory(reduction_budget))
    }
}

#[cfg(feature = "jit")]
#[test]
fn repeated_file_reads_from_one_warmed_call_site_leave_no_job_behind() {
    let otp = OtpInstallation::discover().expect("pinned OTP");
    // Without OTP's `prim_file` on the code path, `prim_file:read_file/1` is
    // the native function, which a warmed call site reaches through the JIT.
    let mut vm = VmIsolate::new();
    let engine = dreamvm_core_jit::SharedJitEngine::new(false).expect("JIT engine");
    vm.set_jit_backend(Some(Box::new(TestJitBackend {
        engine: engine.clone(),
    })));
    // In real time a file read parks its caller on a dirty job.
    vm.enable_real_time_clock();
    vm.load_bytes(
        &compile_erl(&otp, "dirty_io_probe", PROBE_ERL),
        "dirty_io_probe",
    )
    .expect("probe loads");
    let dir = tempfile::tempdir().expect("temp dir");
    let file = dir.path().join("small.txt");
    std::fs::write(&file, b"cached").expect("write file");

    let path = erly_etf::Term::Binary(file.to_string_lossy().into_owned().into_bytes());
    let most_left = selected_value::run_etf(
        &mut vm,
        "dirty_io_probe",
        "read_file_repeatedly",
        &[path, erly_etf::Term::Integer(20_000)],
    )
    .expect("probe answers");
    assert!(
        engine.compiled_module_count() > 0,
        "the probe must run compiled"
    );
    assert_eq!(
        selected_value::etf_int(&most_left),
        Some(0),
        "a call left a dirty job in flight"
    );
}

#[cfg(feature = "net")]
#[test]
fn a_sendfile_abandoned_before_its_job_runs_leaves_the_socket_usable() {
    // Every dirty I/O worker waits in a FIFO open while the sendfile queues.
    const BLOCKERS: i64 = 16;
    let otp = OtpInstallation::discover().expect("pinned OTP");
    let vm = single_scheduler_vm(&otp);
    let dir = tempfile::tempdir().expect("temp dir");
    let fifo = make_fifo(dir.path());
    let file = dir.path().join("payload.bin");
    std::fs::write(&file, vec![7_u8; 4096]).expect("write payload");
    let writer = late_writer(fifo.clone(), Duration::from_millis(800));

    let fifo_term = OwnedTerm::encode(&fifo.to_string_lossy().into_owned()).expect("fifo");
    let file_term = OwnedTerm::encode(&file.to_string_lossy().into_owned()).expect("file");
    let blockers = OwnedTerm::encode(&BLOCKERS).expect("blockers");
    let (result, received): (OwnedTerm, i64) = vm
        .node()
        .eval_blocking(
            "dirty_io_probe",
            "sendfile_after_abandoned",
            &[fifo_term, file_term, blockers],
            TIMEOUT,
        )
        .expect("probe answers");
    assert!(
        writer.join().expect("writer thread"),
        "the blockers never opened the FIFO"
    );

    let (ok, sent): (Atom, i64) = result
        .decode()
        .unwrap_or_else(|e| panic!("the second sendfile failed: {result:?} ({e:?})"));
    assert_eq!((ok.as_str(), sent, received), ("ok", 4096, 4096));
}
