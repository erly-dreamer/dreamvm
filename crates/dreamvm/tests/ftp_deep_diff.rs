//! Deep differential probe: OTP's `ftp` client across its full command surface,
//! driven against a controlled RFC 959 passive-mode responder in the same VM,
//! over `gen_tcp` -- byte-identical to OTP 29.0.1.
//!
//! ## What this proves (beyond `ftp_transfer_diff.rs`)
//!
//! The baseline probe walks one happy-path STOR/RETR. This one exercises the
//! *rest* of the client surface that real consumers lean on, every result
//! collapsed into one `~p` rendering and asserted against the OTP reference:
//!
//! - directory ops: `cd/2` (250), `pwd/1` (257 quoted-path parse), `mkdir/2`
//!   (257), `rmdir/2` (250), `rename/2` (RNFR 350 -> RNTO 250), `delete/2`
//!   (250).
//! - listing over the PASV data connection: `ls/2` (LIST) and `nlist/2` (NLST)
//!   -- the data socket carries the directory text, the client returns it as a
//!   string.
//! - `type/2` ascii and binary (200).
//! - chunk streaming both ways: `send_chunk_start` / `send_chunk` x3 /
//!   `send_chunk_end` (STOR over the data conn in pieces), and
//!   `recv_chunk_start` / `recv_chunk` loop (RETR streamed back).
//! - `append_bin/3` (APPE).
//! - `quote/2` raw command returning a *multi-line* `211-...` reply parsed into
//!   a list of lines (`ftp_response:parse_lines/3`).
//! - reply-code -> error-atom mapping: a `550` on CWD surfaces `{error,epath}`
//!   and a `530` on DELE surfaces `{error,elogin}`
//!   (`ftp_response:interpret_status/3`).
//!
//! A match proves DREAM runs the full ftp client bytecode -- the command
//! pipeline, the line-framed control channel, the second (data) connection, and
//! the reply parser -- byte-for-byte like C BEAM.
//!
//! ## OTP source (pinned 29.0.1)
//!
//! - `lib/ftp/src/ftp.erl` -- `cd/2`, `pwd/1`, `mkdir/2`, `rmdir/2`,
//!   `rename/3`, `delete/2`, `ls/2`, `nlist/2`, `type/2`, `append_bin/3`,
//!   `send_chunk_start/2`, `send_chunk/2`, `send_chunk_end/1`,
//!   `recv_chunk_start/2`, `recv_chunk/1`, `quote/2`.
//! - `lib/ftp/src/ftp_response.erl:40-135` -- `parse_lines/3` (the multi-line
//!   `211-` continuation parser).
//! - `lib/ftp/src/ftp_response.erl:184-205` -- `interpret_status/3`
//!   (`550 -> epath`, `530 -> elogin`).
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.1 (which ships the ftp app). Without it
//! the test prints a "skip" line and exits clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_code_server::{ApplyEntry, BootInstruction, BootScript, KernelProcessEntry};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::ExitReason;
use dreamvm_sched::{
    BootExecutor, EntryPoint, RunResult, Scheduler, SpawnOpts, kernel_app_keys_from_code_path,
    pack_app_descriptor_etf,
};
use dreamvm_term::{ReprView, Term};
use erly_etf::Term as EtfTerm;
use erly_symbols::Atom;

/// Serialize the socket-bearing probes (same rationale as the baseline ftp
/// probe): DREAM's inet layer keeps process-global socket-delivery state, so two
/// socket tests on parallel cargo threads can drain each other's in-flight
/// completions.
fn socket_test_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

const DRIVER_SRC: &str = r#"-module(ftp_deep_probe).
-export([run/0]).
-compile(nowarn_deprecated_catch).
-compile(nowarn_deprecated_function).

run() ->
    {ok, _} = application:ensure_all_started(ftp),
    Parent = self(),
    Srv = spawn_link(fun() -> server(Parent) end),
    receive
        {Srv, {listening, Port}} ->
            R = (catch client(Port)),
            Srv ! {self(), stop},
            iolist_to_binary(io_lib:format("~p", [R]))
    after 10000 ->
        iolist_to_binary(io_lib:format("~p", [{error, server_never_listened}]))
    end.

client(Port) ->
    {ok, Pid} = ftp:open("127.0.0.1", [{port, Port}, {mode, passive}]),
    Login = ftp:user(Pid, "anonymous", "test@test"),
    Cd    = ftp:cd(Pid, "subdir"),
    Pwd   = ftp:pwd(Pid),
    Mkdir = ftp:mkdir(Pid, "newdir"),
    TypeA = ftp:type(Pid, ascii),
    Ls    = ftp:ls(Pid, "."),
    Nlist = ftp:nlist(Pid, "."),
    TypeB = ftp:type(Pid, binary),
    ChunkSend = chunk_send(Pid),
    ChunkRecv = chunk_recv(Pid),
    Append = ftp:append_bin(Pid, <<"appended">>, "data.bin"),
    Rename = ftp:rename(Pid, "old.txt", "new.txt"),
    Delete = ftp:delete(Pid, "gone.txt"),
    Rmdir  = ftp:rmdir(Pid, "olddir"),
    Quote  = ftp:quote(Pid, "STAT"),
    BadCd  = ftp:cd(Pid, "missing"),
    NoLogin = ftp:delete(Pid, "locked.txt"),
    catch ftp:close(Pid),
    [{login, Login}, {cd, Cd}, {pwd, Pwd}, {mkdir, Mkdir},
     {type_ascii, TypeA}, {ls, Ls}, {nlist, Nlist}, {type_bin, TypeB},
     {chunk_send, ChunkSend}, {chunk_recv, ChunkRecv},
     {append, Append}, {rename, Rename}, {delete, Delete}, {rmdir, Rmdir},
     {quote, Quote}, {bad_cd, BadCd}, {no_login, NoLogin}].

chunk_send(Pid) ->
    case ftp:send_chunk_start(Pid, "chunk.bin") of
        ok ->
            ok = ftp:send_chunk(Pid, <<"part1-">>),
            ok = ftp:send_chunk(Pid, <<"part2-">>),
            ok = ftp:send_chunk(Pid, <<"part3">>),
            ftp:send_chunk_end(Pid);
        Err -> Err
    end.

chunk_recv(Pid) ->
    case ftp:recv_chunk_start(Pid, "chunk.bin") of
        ok -> recv_loop(Pid, []);
        Err -> Err
    end.

recv_loop(Pid, Acc) ->
    case ftp:recv_chunk(Pid) of
        ok -> {ok, iolist_to_binary(lists:reverse(Acc))};
        {ok, Bin} -> recv_loop(Pid, [Bin | Acc]);
        Err -> Err
    end.

server(Parent) ->
    {ok, LSock} = gen_tcp:listen(0, [binary, {packet, line}, {active, false},
                                     {reuseaddr, true}, {ip, {127,0,0,1}}]),
    {ok, Port} = inet:port(LSock),
    Parent ! {self(), {listening, Port}},
    {ok, Ctrl} = gen_tcp:accept(LSock, 5000),
    ok = gen_tcp:send(Ctrl, "220 hello\r\n"),
    loop(Ctrl, LSock, #{store => #{}}),
    catch gen_tcp:close(LSock),
    receive {Parent, stop} -> ok after 0 -> ok end.

loop(Ctrl, LSock, St) ->
    case gen_tcp:recv(Ctrl, 0, 8000) of
        {ok, Line} ->
            {Cmd, Arg} = parse(Line),
            St2 = handle(Cmd, Arg, Ctrl, LSock, St),
            case Cmd of
                "QUIT" -> ok;
                _ -> loop(Ctrl, LSock, St2)
            end;
        {error, _} -> ok
    end.

parse(Line) ->
    S = strip(binary_to_list(Line)),
    case string:split(S, " ") of
        [C] -> {string:uppercase(C), ""};
        [C, A] -> {string:uppercase(C), A}
    end.

strip(L) -> lists:reverse(strip_lead(lists:reverse(L))).
strip_lead([$\n | T]) -> strip_lead(T);
strip_lead([$\r | T]) -> strip_lead(T);
strip_lead(L) -> L.

open_pasv(Ctrl, St) ->
    {ok, DLSock} = gen_tcp:listen(0, [binary, {packet, raw}, {active, false},
                                      {reuseaddr, true}, {ip, {127,0,0,1}}]),
    {ok, DPort} = inet:port(DLSock),
    P1 = DPort div 256, P2 = DPort rem 256,
    Msg = lists:flatten(io_lib:format("227 Entering Passive Mode (127,0,0,1,~p,~p)\r\n", [P1, P2])),
    gen_tcp:send(Ctrl, Msg),
    St#{dlsock => DLSock}.

handle("USER", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "331 need pass\r\n"), St;
handle("PASS", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "230 logged in\r\n"), St;
handle("TYPE", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "200 type set\r\n"), St;
handle("PWD",  _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "257 \"/subdir\" is cwd\r\n"), St;
handle("CWD",  "subdir", Ctrl, _, St) -> gen_tcp:send(Ctrl, "250 cwd ok\r\n"), St;
handle("CWD",  "missing", Ctrl, _, St) -> gen_tcp:send(Ctrl, "550 No such directory\r\n"), St;
handle("CWD",  _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "250 cwd ok\r\n"), St;
handle("MKD",  _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "257 \"newdir\" created\r\n"), St;
handle("RMD",  _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "250 rmdir ok\r\n"), St;
handle("DELE", "locked.txt", Ctrl, _, St) -> gen_tcp:send(Ctrl, "530 Not logged in\r\n"), St;
handle("DELE", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "250 delete ok\r\n"), St;
handle("RNFR", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "350 ready for dest\r\n"), St;
handle("RNTO", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "250 rename ok\r\n"), St;
handle("FEAT", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "500 no feat\r\n"), St;
handle("STAT", _, Ctrl, _, St) ->
    gen_tcp:send(Ctrl, "211-status follows\r\nServer ready\r\n2 files\r\n211 end of status\r\n"), St;
handle("PASV", _, Ctrl, _, St) -> open_pasv(Ctrl, St);
handle("LIST", _, Ctrl, _, #{dlsock := DLSock} = St) ->
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    {ok, DSock} = gen_tcp:accept(DLSock, 5000),
    gen_tcp:send(DSock, "-rw-r--r-- 1 u g 10 Jan 1 a.txt\r\n-rw-r--r-- 1 u g 20 Jan 1 b.txt\r\n"),
    catch gen_tcp:close(DSock),
    catch gen_tcp:close(DLSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    St#{dlsock => undefined};
handle("NLST", _, Ctrl, _, #{dlsock := DLSock} = St) ->
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    {ok, DSock} = gen_tcp:accept(DLSock, 5000),
    gen_tcp:send(DSock, "a.txt\r\nb.txt\r\n"),
    catch gen_tcp:close(DSock),
    catch gen_tcp:close(DLSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    St#{dlsock => undefined};
handle("STOR", File, Ctrl, _, #{dlsock := DLSock, store := Store} = St) ->
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    {ok, DSock} = gen_tcp:accept(DLSock, 5000),
    Data = recv_all(DSock, []),
    catch gen_tcp:close(DSock),
    catch gen_tcp:close(DLSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    St#{store => Store#{File => Data}, dlsock => undefined};
handle("APPE", File, Ctrl, _, #{dlsock := DLSock, store := Store} = St) ->
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    {ok, DSock} = gen_tcp:accept(DLSock, 5000),
    Data = recv_all(DSock, []),
    catch gen_tcp:close(DSock),
    catch gen_tcp:close(DLSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    Prev = maps:get(File, Store, <<>>),
    St#{store => Store#{File => <<Prev/binary, Data/binary>>}, dlsock => undefined};
handle("RETR", File, Ctrl, _, #{dlsock := DLSock, store := Store} = St) ->
    Data = maps:get(File, Store, <<"part1-part2-part3">>),
    gen_tcp:send(Ctrl, "150 opening data\r\n"),
    {ok, DSock} = gen_tcp:accept(DLSock, 5000),
    gen_tcp:send(DSock, Data),
    catch gen_tcp:close(DSock),
    catch gen_tcp:close(DLSock),
    gen_tcp:send(Ctrl, "226 transfer complete\r\n"),
    St#{dlsock => undefined};
handle("QUIT", _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "221 bye\r\n"), St;
handle(_, _, Ctrl, _, St) -> gen_tcp:send(Ctrl, "502 not implemented\r\n"), St.

recv_all(Sock, Acc) ->
    case gen_tcp:recv(Sock, 0, 5000) of
        {ok, Bin} -> recv_all(Sock, [Bin | Acc]);
        {error, _} -> list_to_binary(lists:reverse(Acc))
    end.
"#;

// OTP 29.0.1 reference: the `~p` rendering of `ftp_deep_probe:run/0`. Captured
// by running the identical driver under `mise exec -- erl`. The `~p`
// pretty-printer breaks the outer list across lines at the same columns C BEAM
// does, so the golden string carries the exact wrapped bytes.
const REFERENCE: &str = "[{login,ok},\n \
{cd,ok},\n \
{pwd,{ok,\"/subdir\"}},\n \
{mkdir,ok},\n \
{type_ascii,ok},\n \
{ls,{ok,\"-rw-r--r-- 1 u g 10 Jan 1 a.txt\\r\\n-rw-r--r-- 1 u g 20 Jan 1 b.txt\\r\\n\"}},\n \
{nlist,{ok,\"a.txt\\r\\nb.txt\\r\\n\"}},\n \
{type_bin,ok},\n \
{chunk_send,ok},\n \
{chunk_recv,{ok,<<\"part1-part2-part3\">>}},\n \
{append,ok},\n \
{rename,ok},\n \
{delete,ok},\n \
{rmdir,ok},\n \
{quote,[\"211-status follows\",\"Server ready\",\"2 files\",\"211 end of status\"]},\n \
{bad_cd,{error,epath}},\n \
{no_login,{error,elogin}}]";

// ---------------------------------------------------------------------------
// Harness helpers (same shape as ftp_transfer_diff.rs).
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn erlc_path(otp_root: &Path) -> PathBuf {
    otp_root.join("bin/erlc")
}

fn otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

fn make_kernel_boot_script(packed_kernel: EtfTerm) -> BootScript {
    BootScript {
        name: "ftp_deep_probe_kernel_boot".into(),
        version: "1.0".into(),
        instructions: vec![
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("application_controller"),
                module: atom("application_controller"),
                function: atom("start"),
                args: vec![packed_kernel],
            }),
            BootInstruction::KernelProcess(KernelProcessEntry {
                name: atom("logger"),
                module: atom("logger_server"),
                function: atom("start_link"),
                args: vec![],
            }),
            BootInstruction::Apply(ApplyEntry {
                module: atom("application"),
                function: atom("ensure_all_started"),
                args: vec![EtfTerm::Atom(atom("kernel"))],
            }),
        ],
    }
}

/// Drive the scheduler until `entry` exits. Polls on a tight cadence so async
/// TCP completions land promptly; generous wall-clock bound so a genuine hang
/// surfaces as a failure.
fn drive_to_exit_timed(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("probe exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("probe raised: {exc:?}"));
            }
            RunResult::Drained => std::thread::sleep(Duration::from_millis(1)),
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err("ftp deep probe did not exit within 60s".into());
        }
    }
}

/// `ftp` drives the full directory + listing + chunk-stream + raw-quote +
/// error-code command surface against a controlled responder over `gen_tcp`,
/// byte-identical to OTP 29.0.1.
#[test]
fn ftp_deep_command_surface_byte_identical_to_otp() {
    let _guard = socket_test_guard();
    let Some(otp_root) = mise_otp_root() else {
        eprintln!("SKIP: mise OTP 29.0.1 not installed");
        return;
    };
    let erlc = erlc_path(&otp_root);
    if !erlc.is_file() {
        eprintln!("SKIP: erlc not found at {}", erlc.display());
        return;
    }
    let ebins = otp_ebin_dirs(&otp_root);
    if ebins.is_empty() {
        eprintln!("SKIP: mise OTP 29.0.1 lib dir not found");
        return;
    }

    let dir = unique_tmpdir("ftp-deep");
    compile(&erlc, &dir, "ftp_deep_probe", DRIVER_SRC);

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    sched.code_path_mut().add_pathz(dir.clone());

    // A live tokio reactor so the gen_tcp listen/accept/connect/recv completions
    // are pumped.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _rt_guard = runtime.handle().enter();

    let atoms = sched.arc_atom_table();
    let kernel_keys = kernel_app_keys_from_code_path(&sched.code_path(), &atoms)
        .expect("kernel.app must be on code path");
    let packed_kernel = pack_app_descriptor_etf("kernel", &kernel_keys, &atoms);
    drop(atoms);
    let script = make_kernel_boot_script(packed_kernel);
    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("kernel boot must succeed before ftp deep probe");

    let probe_bytes =
        std::fs::read(dir.join("ftp_deep_probe.beam")).expect("read ftp driver .beam");
    let repr = dreamvm_loader::parse_beam(&probe_bytes).expect("parse ftp driver .beam");
    let module: DreamModule = lower(
        &repr,
        &TableLowerer(sched.atom_table()),
        &dreamvm::build_bif_table(),
    )
    .expect("lower ftp driver module");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module.clone(),
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit_timed(&mut sched, &entry).expect("ftp deep probe must complete");
    let rendered = match result.view() {
        ReprView::Binary(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        other => panic!("ftp_deep_probe:run/0 must return a binary; got {other:?}"),
    };

    assert_eq!(
        rendered, REFERENCE,
        "ftp deep command surface over gen_tcp diverged from OTP 29.0.1"
    );
}
