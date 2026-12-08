//! An embedded VM's `init` answers OTP's init protocol from `VmConfig`.

use std::time::{Duration, Instant};

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

fn boot(config: VmConfig) -> Vm {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    Vm::start_blocking(config.library_dir(otp.root().join("lib"))).expect("VM boots")
}

fn init<R: for<'a> dreamvm_nif::core_codec::BeamDecode<'a>>(
    vm: &Vm,
    function: &str,
    args: &[OwnedTerm],
) -> R {
    vm.node()
        .eval_blocking("init", function, args, TIMEOUT)
        .unwrap_or_else(|e| panic!("init:{function} answers: {e}"))
}

fn text(charlist: &[i64]) -> String {
    charlist
        .iter()
        .map(|&c| char::from_u32(u32::try_from(c).expect("codepoint")).expect("char"))
        .collect()
}

#[test]
fn init_answers_from_the_configured_arguments() {
    let vm = boot(
        VmConfig::new()
            .argument(atom("sname"), ["alpha"])
            .argument(atom("pa"), ["/x", "/y"])
            .argument(atom("pa"), ["/z"])
            .argument(atom("detached"), Vec::<String>::new())
            .plain_arguments(["one", "two"]),
    );

    // Values come back as charlists, every occurrence in order.
    let (tag, pa): (Atom, Vec<Vec<Vec<i64>>>) =
        init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("pa"))]);
    assert_eq!(tag, atom("ok"));
    let pa: Vec<Vec<String>> = pa
        .iter()
        .map(|values| values.iter().map(|v| text(v)).collect())
        .collect();
    assert_eq!(pa, [vec!["/x", "/y"], vec!["/z"]]);
    let missing: Atom = init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("nope"))]);
    assert_eq!(missing, atom("error"));
    // User flags follow the system flags erlexec would pass.
    let all: Vec<(Atom, Vec<Vec<i64>>)> = init(&vm, "get_arguments", &[]);
    let user: Vec<&Atom> = all[all.len() - 4..].iter().map(|(flag, _)| flag).collect();
    assert_eq!(
        user,
        [&atom("sname"), &atom("pa"), &atom("pa"), &atom("detached")]
    );
    assert_eq!(all[all.len() - 1], (atom("detached"), Vec::new()));
    let plain: Vec<Vec<i64>> = init(&vm, "get_plain_arguments", &[]);
    assert_eq!(
        plain.iter().map(|a| text(a)).collect::<Vec<_>>(),
        ["one", "two"]
    );

    // No boot script ran, so the system counts as started.
    let status: (Atom, Atom) = init(&vm, "get_status", &[]);
    assert_eq!(status, (atom("started"), atom("started")));

    // OTP library code that consults init runs: the scanner asks erl_features.
    let src: Vec<i64> = "ok.".chars().map(|c| i64::from(u32::from(c))).collect();
    let scanned: (Atom, OwnedTerm, OwnedTerm) = vm
        .node()
        .eval_blocking("erl_scan", "string", &[src], TIMEOUT)
        .expect("erl_scan runs");
    assert_eq!(scanned.0, atom("ok"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn init_stop_halts_the_vm_with_its_status() {
    let vm = boot(VmConfig::new());
    // The halt may stop the VM before the eval's own `ok` reply arrives.
    let reply: Result<Atom, _> =
        vm.node()
            .eval_blocking("init", "stop", &[OwnedTerm::from_i64(3)], TIMEOUT);
    assert!(
        matches!(&reply, Ok(ok) if ok == &atom("ok"))
            || matches!(reply, Err(dreamvm_host_runtime::EvalError::VmStopped)),
        "{reply:?}"
    );
    let node = vm.node().clone();
    let deadline = Instant::now() + TIMEOUT;
    while node.make_ref().is_ok() {
        assert!(Instant::now() < deadline, "init:stop stops the VM");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Halted { status: 3 });
}

#[test]
fn an_unconfigured_vm_answers_like_erl_with_no_arguments() {
    let vm = boot(VmConfig::new());
    // erlexec passes -root, -bindir, -progname, and -home (when HOME is set);
    // with no terminal the VM selects DREAM's I/O server as `user`.
    let all: Vec<(Atom, Vec<Vec<i64>>)> = init(&vm, "get_arguments", &[]);
    let flags: Vec<&str> = all.iter().map(|(flag, _)| flag.as_str()).collect();
    let expected: Vec<&str> = if std::env::var_os("HOME").is_some() {
        vec!["root", "bindir", "progname", "home", "user"]
    } else {
        vec!["root", "bindir", "progname", "user"]
    };
    assert_eq!(flags, expected);
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let (tag, root): (Atom, Vec<Vec<Vec<i64>>>) =
        init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("root"))]);
    assert_eq!(tag, atom("ok"));
    assert_eq!(
        std::path::Path::new(&text(&root[0][0])).canonicalize().ok(),
        otp.root().canonicalize().ok()
    );
    let missing: Atom = init(&vm, "get_argument", &[OwnedTerm::from_atom(atom("sname"))]);
    assert_eq!(missing, atom("error"));
    let plain: Vec<OwnedTerm> = init(&vm, "get_plain_arguments", &[]);
    assert!(plain.is_empty());
    // The default `erl` boot script names itself after the release.
    let (name, release): (Vec<i64>, Vec<i64>) = init(&vm, "script_id", &[]);
    let otp_release: Vec<i64> = vm
        .node()
        .eval_blocking(
            "erlang",
            "system_info",
            &[OwnedTerm::from_atom(atom("otp_release"))],
            TIMEOUT,
        )
        .expect("otp_release");
    assert_eq!(
        (text(&name), text(&release)),
        ("Erlang/OTP".to_owned(), text(&otp_release))
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn trapping_bif_autoloads_target_module_and_asn1_nifs_run_in_embedded_vm() {
    let vm = boot(VmConfig::new());

    // Calling `re:run/3` with `global` traps to `re:grun/3` while `re.beam` is
    // still unloaded; autoloading must enter `re:grun/3` rather than re-running
    // `re:run/3` with the trap's state tuple. Also exercise `asn1rt_nif` to
    // keep OTP TLS/certificate NIF support covered on embedded VMs.
    vm.node()
        .compile_and_load_blocking(
            r#"-module(host_trap_and_asn1_probe).
-export([run/0]).
run() ->
    {ok, MP} = re:compile("(?<head>)\\$[a-z]+(?<tail>)"),
    {match, Matches} = re:run(
        <<"$time $level">>,
        MP,
        [global, {capture, [head, tail], binary}]
    ),
    Encoded = iolist_to_binary(asn1rt_nif:encode_ber_tlv({4, <<"ok">>})),
    {{4, <<"ok">>}, <<>>} = asn1rt_nif:decode_ber_tlv(Encoded),
    length(Matches).
"#,
            TIMEOUT,
        )
        .expect("compile probe");
    let loaded_before: bool = vm
        .node()
        .eval_blocking("erlang", "module_loaded", &[atom("re")], TIMEOUT)
        .expect("erlang:module_loaded(re)");
    assert!(!loaded_before);
    let match_count: i64 = vm
        .node()
        .eval_blocking::<i64>("host_trap_and_asn1_probe", "run", (), TIMEOUT)
        .expect("run probe");
    assert_eq!(match_count, 2);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn stalled_booted_application_shutdown_reports_timed_out() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .drain_timeout(Duration::from_millis(150))
            .start_application("stdlib"),
    )
    .expect("boot stdlib");
    vm.node()
        .compile_and_load_blocking(
            r#"-module(stalled_stop_app).
-behaviour(application).
-export([install_and_start/0, start/2, prep_stop/1, stop/1]).

install_and_start() ->
    Spec = {application, stalled_stop_app, [
        {description, "stalled stop probe"},
        {vsn, "0.1.0"},
        {modules, [stalled_stop_app]},
        {registered, []},
        {applications, [kernel, stdlib]},
        {mod, {stalled_stop_app, []}}
    ]},
    ok = application:load(Spec),
    ok = application:start(stalled_stop_app).

start(_Type, _Args) ->
    Pid = spawn_link(fun() -> receive stop -> ok end end),
    {ok, Pid}.

prep_stop(State) ->
    timer:sleep(2000),
    State.

stop(_State) ->
    ok.
"#,
            TIMEOUT,
        )
        .expect("compile stalled_stop_app");
    let started: Atom = vm
        .node()
        .eval_blocking::<Atom>("stalled_stop_app", "install_and_start", (), TIMEOUT)
        .expect("start stalled_stop_app");
    assert_eq!(started, atom("ok"));

    let stop_started = Instant::now();
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::TimedOut);
    assert!(
        stop_started.elapsed() < Duration::from_secs(2),
        "shutdown should bound at drain_timeout rather than waiting for prep_stop"
    );
}

const HOST_INIT_PROBE: &str = r#"-module(host_init_probe).
-export([second_start/0, malformed_boot/0, overlapping_boot/0, killed_boot/0,
         kill_self/0, stubborn_shutdown/1, stub/2, asking_shutdown/0, asker/2,
         flooded_shutdown/1]).

second_start() ->
    Init = whereis(init),
    Result = try dreamvm_host_init:start([], []) catch Class:Reason -> {Class, Reason} end,
    {Result, whereis(init) =:= Init}.

malformed_boot() ->
    case dreamvm_host_init:boot([not_a_directive]) of
        {error, {error, function_clause, _Stack}} -> function_clause;
        Other -> Other
    end.

overlapping_boot() ->
    Self = self(),
    spawn(fun() -> Self ! {first, dreamvm_host_init:boot([{apply, {timer, sleep, [300]}}])} end),
    timer:sleep(50),
    Second = dreamvm_host_init:boot([]),
    First = receive {first, R} -> R after 5000 -> no_reply end,
    {First, Second}.

%% A boot whose process is killed mid-script answers, and the next boot runs.
killed_boot() ->
    First = dreamvm_host_init:boot([{apply, {host_init_probe, kill_self, []}}]),
    {First, dreamvm_host_init:boot([])}.

kill_self() ->
    exit(self(), kill).

stubborn_shutdown(Timeout) ->
    ok = dreamvm_host_init:boot([{kernel_process, stubborn, {host_init_probe, stub, [stubborn, never]}},
                                 {kernel_process, slow, {host_init_probe, stub, [slow, 600]}}]),
    Start = erlang:monotonic_time(millisecond),
    Result = dreamvm_host_init:shutdown(Timeout),
    {Result, erlang:monotonic_time(millisecond) - Start}.

%% A kernel process that never stops while another process keeps asking init
%% for its status.
flooded_shutdown(Timeout) ->
    ok = dreamvm_host_init:boot([{kernel_process, stubborn, {host_init_probe, stub, [stubborn, never]}}]),
    spawn(fun Flood() -> init ! {self(), get_status}, Flood() end),
    Start = erlang:monotonic_time(millisecond),
    Result = dreamvm_host_init:shutdown(Timeout),
    {Result, erlang:monotonic_time(millisecond) - Start}.

%% A kernel process that asks init for its status and an argument on its way out.
asking_shutdown() ->
    Self = self(),
    ok = dreamvm_host_init:boot([{kernel_process, asker, {host_init_probe, asker, [asker, Self]}}]),
    Result = dreamvm_host_init:shutdown(5000),
    Asked = receive {asked, Status, Arg} -> {Status, Arg} after 0 -> not_asked end,
    {Result, Asked}.

asker(Name, Collector) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        register(Name, self()),
                        Parent ! {Name, up},
                        receive {'EXIT', _, shutdown} ->
                            Collector ! {asked, init:get_status(), init:get_argument(no_such_flag)}
                        end
                end),
    receive {Name, up} -> Pid end.

%% A kernel process that stops `Delay` ms after init's shutdown request, or never.
stub(Name, Delay) ->
    Parent = self(),
    Pid = spawn(fun() ->
                        register(Name, self()),
                        Parent ! {Name, up},
                        receive {'EXIT', _, shutdown} when Delay =/= never -> timer:sleep(Delay) end
                end),
    receive {Name, up} -> Pid end.
"#;

/// A VM whose kernel is already booted, so the probes' boots start nothing new.
fn probe_vm() -> Vm {
    let vm = boot(VmConfig::new().start_application("kernel"));
    vm.node()
        .compile_and_load_blocking(HOST_INIT_PROBE, TIMEOUT)
        .expect("compile host_init_probe");
    vm
}

#[test]
fn init_start_and_boot_report_failures_and_refuse_overlap() {
    let vm = probe_vm();

    // A second init cannot register: the start fails at once and the first init stays.
    let (result, same_init): ((Atom, Atom), bool) = vm
        .node()
        .eval_blocking::<_>(
            "host_init_probe",
            "second_start",
            (),
            Duration::from_secs(3),
        )
        .expect("a second start returns");
    assert_eq!(result, (atom("error"), atom("badarg")));
    assert!(same_init);

    // A boot process that fails outside the boot driver's own reports still answers.
    let malformed: Atom = vm
        .node()
        .eval_blocking::<_>(
            "host_init_probe",
            "malformed_boot",
            (),
            Duration::from_secs(3),
        )
        .expect("a malformed boot returns");
    assert_eq!(malformed, atom("function_clause"));

    // A boot request while another boot runs is refused; the running boot still answers.
    let (first, second): (Atom, (Atom, Atom)) = vm
        .node()
        .eval_blocking::<_>("host_init_probe", "overlapping_boot", (), TIMEOUT)
        .expect("overlapping boots return");
    assert_eq!(first, atom("ok"));
    assert_eq!(second, (atom("error"), atom("already_booting")));

    // A boot process killed before it reports answers its caller and frees the next boot.
    let (killed, next): ((Atom, (Atom, Atom)), Atom) = vm
        .node()
        .eval_blocking::<_>("host_init_probe", "killed_boot", (), Duration::from_secs(3))
        .expect("a killed boot returns");
    assert_eq!(
        killed,
        (atom("error"), (atom("boot_process_exit"), atom("killed")))
    );
    assert_eq!(next, atom("ok"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn init_shutdown_timeout_bounds_the_whole_kernel_walk() {
    let vm = probe_vm();
    // The slow process is asked first and stops after 600 ms; the stubborn one never
    // does. One 1000 ms budget covers both, as init's single shutdown timer does.
    let (result, elapsed_ms): (Atom, i64) = vm
        .node()
        .eval_blocking(
            "host_init_probe",
            "stubborn_shutdown",
            &[OwnedTerm::from_i64(1000)],
            TIMEOUT,
        )
        .expect("shutdown returns");
    assert_eq!(result, atom("timeout"));
    assert!(
        (1000..1400).contains(&elapsed_ms),
        "the kernel walk took {elapsed_ms} ms"
    );
    // The shutdown killed every other process, so the VM's own stop has nothing to drain.
    let _ = vm.stop_blocking();
}

/// A kernel process that asks init something while init shuts it down gets its answer, as
/// OTP's init answers requests while it waits for each kernel process to stop.
#[test]
fn init_answers_requests_while_it_shuts_the_kernel_down() {
    let vm = probe_vm();
    let (result, (status, argument)): (Atom, ((Atom, Atom), Atom)) = vm
        .node()
        .eval_blocking::<_>("host_init_probe", "asking_shutdown", (), TIMEOUT)
        .expect("shutdown returns with the kernel process's answers");
    assert_eq!(result, atom("ok"));
    assert_eq!(status, (atom("stopping"), atom("started")));
    assert_eq!(argument, atom("error"));
    let _ = vm.stop_blocking();
}

/// Requests that keep arriving while init waits for a kernel process do not hold the
/// shutdown past its deadline.
#[test]
fn init_shutdown_deadline_holds_under_continuous_requests() {
    let vm = probe_vm();
    let (result, elapsed_ms): (Atom, i64) = vm
        .node()
        .eval_blocking(
            "host_init_probe",
            "flooded_shutdown",
            &[OwnedTerm::from_i64(300)],
            TIMEOUT,
        )
        .expect("shutdown returns at its deadline");
    assert_eq!(result, atom("timeout"));
    assert!(
        elapsed_ms >= 300,
        "the shutdown ended early, after {elapsed_ms} ms"
    );
    let _ = vm.stop_blocking();
}

#[test]
fn init_fetch_loaded_does_not_disable_headless_autoload() {
    let vm = boot(VmConfig::new());
    let modules: Vec<OwnedTerm> = init(&vm, "fetch_loaded", &[]);
    assert!(modules.is_empty());
    let loaded: (Atom, Atom) = vm
        .node()
        .eval_blocking("code", "ensure_loaded", &[atom("ordsets")], TIMEOUT)
        .expect("headless VM still loads code");
    assert_eq!(loaded, (atom("module"), atom("ordsets")));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn code_get_mode_is_interactive_without_otp_code_server() {
    let vm = boot(
        VmConfig::new()
            .schedulers(2)
            .argument(atom("mode"), ["embedded"]),
    );
    let mode: Atom = vm
        .node()
        .eval_blocking("code", "get_mode", (), TIMEOUT)
        .expect("code:get_mode/0 answers");
    assert_eq!(mode, atom("interactive"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn code_server_preloaded_delete_purge_and_reload_matches_otp() {
    use std::process::Command;

    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    otp.require_canonical_beam().expect("canonical OTP");
    let scratch = tempfile::tempdir().expect("test directory");
    let source = scratch.path().join("preloaded_code_probe.erl");
    std::fs::write(
        &source,
        r#"
-module(preloaded_code_probe).
-export([run/0]).
run() ->
    M = prim_zip,
    [] = init:fetch_loaded(),
    {true, true, {file, preloaded}} = status(M),
    true = code:unstick_mod(M),
    true = code:delete(M),
    {false, true, false} = status(M),
    true = code:soft_purge(M),
    {false, false, false} = status(M),
    {'EXIT', {badarg, _}} = (catch erlang:get_module_info(M, module)),
    {'EXIT', {badarg, _}} = (catch code:get_debug_info(M)),
    {'EXIT', {badarg, _}} = (catch code:get_coverage_mode(M)),
    true = lists:member(M, erlang:pre_loaded()),
    Path = code:which(M),
    "prim_zip.beam" = filename:basename(Path),
    {ok, Beam} = file:read_file(Path),
    {module, M} = code:load_binary(M, "/custom/prim_zip.beam", Beam),
    {true, true, {file, "/custom/prim_zip.beam"}} = status(M),
    ok.
status(M) ->
    {erlang:module_loaded(M), lists:member(M, erlang:loaded()), code:is_loaded(M)}.
"#,
    )
    .expect("write code probe");
    let compiled = dreamvm_test_toolchain::output_bounded(
        Command::new(otp.executable("erlc").expect("erlc"))
            .arg("-o")
            .arg(scratch.path())
            .arg(source),
        Duration::from_secs(5),
    );
    assert!(compiled.status.success(), "OTP compile: {:?}", compiled);
    let oracle = dreamvm_test_toolchain::output_bounded(
        Command::new(otp.executable("erl").expect("erl"))
            .args(["+S", "2:2", "-noshell", "-pa"])
            .arg(scratch.path())
            .args(["-eval", "ok = preloaded_code_probe:run(), halt()."]),
        Duration::from_secs(5),
    );
    assert!(oracle.status.success(), "OTP oracle: {:?}", oracle);

    let beam = std::fs::read(scratch.path().join("preloaded_code_probe.beam")).expect("probe");
    let vm = boot(
        VmConfig::new()
            .schedulers(2)
            .with_beam_bytes(beam)
            .start_application("kernel"),
    );
    let code_loc: (Atom, Vec<i64>) = vm
        .node()
        .eval_blocking(
            "code",
            "is_loaded",
            &[atom("preloaded_code_probe")],
            TIMEOUT,
        )
        .expect("pre-boot installation appears in code_server");
    assert_eq!(code_loc.0, atom("file"));
    let result: Atom = vm
        .node()
        .eval_blocking("preloaded_code_probe", "run", (), TIMEOUT)
        .expect("DREAM code server probe");
    assert_eq!(result, atom("ok"));

    let node = vm.node();
    let beam = dreamvm_test_support::fixtures::fixture_bytes("bundle_calc");
    assert_eq!(
        node.load_beam_bytes_blocking(beam).expect("install image"),
        atom("bundle_calc")
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let async_beam = dreamvm_test_support::fixtures::fixture_bytes("iso_probe_a");
    assert_eq!(
        runtime
            .block_on(node.load_beam_bytes(async_beam))
            .expect("install image"),
        atom("iso_probe")
    );
    for name in [atom("bundle_calc"), atom("iso_probe")] {
        let vm_loaded: bool = node
            .eval_blocking(
                "erlang",
                "module_loaded",
                std::slice::from_ref(&name),
                TIMEOUT,
            )
            .unwrap();
        let otp_loaded: bool = node
            .eval_blocking("code", "is_loaded", &[name], TIMEOUT)
            .unwrap();
        assert!(vm_loaded);
        assert!(!otp_loaded);
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
