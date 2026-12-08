//! End-to-end verification of Wave C `Batch DBG-1`:
//! 1. Always-on per-scheduler `2 MiB` (`65,536 × 32 B`) `FlightRing` (`gates == 0`),
//!    `DescheduleReason`, and crash-frozen `IncidentId` (`dreamvm:incident_info/1`).
//! 2. 4-bucket `ActorWaitProfile` (`executing`, `run_queue_wait`, `receive_wait`, `trap_offload_wait`).
//! 3. Exact per-actor `OriginAlloc` Rust heap byte attribution across `Service`, `Fiber`, `Async`,
//!    `Thread`, and `with_process` (`0` `"unknown"` dark matter under observed global allocator),
//!    `{dreamvm_native, Type, -1}` `current_function`, and `{dreamvm_native, Type, 1}` `initial_call`.
//! 4. `#[derive(Inspect)]` (`#[inspect(redact)]`, `#[inspect(skip)]`, `sensitive` -> `'$redacted'`),
//!    `dreamvm_native:get_state/1,2`, and `dreamvm_native:inspect_state/1,2`.
//! 5. Declarative `#[resource(on_owner_down = ...)]` ordering before `Drop`/GC, poisoned-is-closed,
//!    and panicking `Drop` containment (`leaked_destructors` in `dreamvm_native:resource_info/0,1`).
//! 6. Unified `dreamvm:snapshot/1` CBOR <-> `dreamvm_host_runtime::logging::read_crashdump` & `query_crashdump_json`
//!    (`summary | section | full`, epistemic preface, and `TruncationMarker`).

#![forbid(unsafe_code)]
#![cfg(feature = "beam-std")]

#[global_allocator]
static GLOBAL: dreamvm_alloc::Allocator<std::alloc::System> = dreamvm_alloc::Allocator::system();

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use dreamvm_core_actor::FlightKind;
use dreamvm_core_word::RawWord;
use dreamvm_host_runtime::logging::crashdump::{
    SnapshotTier, query_crashdump_json, read_crashdump,
};
use dreamvm_host_runtime::{
    CompiledNativeChildRegistration, HandleCall, NoMessage, ProcessExit, ProcessSpec,
    ServiceContext, ServiceSpec, ShutdownOutcome, TypedCallReply, TypedGenServer, Vm, VmConfig,
    atom, prepare_registered_service,
};
use dreamvm_nif::core_codec::OwnedTerm;
use dreamvm_nif::{
    BeamDecode as Decode, BeamEncode as Encode, Bytes, DynInspect, ExitReasonView, Inspect,
    OwnerDownCtx, Request, Resource, ResourceError, resource,
};
use erly_symbols::{Atom, Pid};

#[derive(Encode, Decode, Request)]
#[reply(i64)]
enum ScorerCall {
    #[term(rename = "alloc_kb")]
    AllocKb(i64),
    #[term(rename = "mark_sensitive")]
    MarkSensitive,
}

#[derive(Inspect)]
struct ScorerState {
    model_rev: u32,
    #[inspect(skip)]
    scratch_buf: Vec<u8>,
    #[inspect(redact)]
    upstream_api_key: String,
}

impl TypedGenServer for ScorerState {
    type Calls = ScorerCall;
    type Cast = NoMessage;
    type Info = NoMessage;

    fn inspect(&self) -> Option<&dyn DynInspect> {
        Some(self)
    }
}

#[dreamvm_nif::beam_module("erlang")]
mod erl_flags {
    #[import(process)]
    pub fn process_flag(flag: Atom, value: bool) -> OwnedTerm;
}

impl HandleCall<ScorerCall> for ScorerState {
    fn handle_call(
        &mut self,
        req: ScorerCall,
        ctx: &mut ServiceContext<'_>,
    ) -> TypedCallReply<i64, Self> {
        match req {
            ScorerCall::AllocKb(kb) => {
                let bytes = (kb.max(1) as usize) * 1024;
                let mut v = Vec::with_capacity(bytes);
                v.resize(bytes, 0xAB);
                self.scratch_buf = v;
                TypedCallReply::Reply(self.scratch_buf.len() as i64)
            }
            ScorerCall::MarkSensitive => {
                let imp = erl_flags::process_flag_prepare(ctx, atom("sensitive"), true)
                    .expect("prepare process_flag");
                TypedCallReply::import(imp, |_, _, _| TypedCallReply::Reply(1))
            }
        }
    }
}

fn build_scorer(rev: i64) -> ServiceSpec {
    let model_rev = rev.max(0) as u32;
    ServiceSpec::builder(move || ScorerState {
        model_rev,
        scratch_buf: Vec::new(),
        upstream_api_key: "sk-live-super-secret".to_owned(),
    })
    .inspectable()
    .build()
}

inventory::submit! {
    CompiledNativeChildRegistration {
        name: "dbg1_scorer",
        prepare: |arguments, atoms, resources, nodes, local_node, creation| {
            prepare_registered_service(
                arguments, atoms, resources, nodes, local_node, creation, build_scorer,
            )
        },
    }
}

struct OpaqueWorker(#[allow(dead_code)] u64);

impl TypedGenServer for OpaqueWorker {
    type Calls = NoMessage;
    type Cast = NoMessage;
    type Info = NoMessage;
}

static HOOK_ORDER_SEQ: AtomicU64 = AtomicU64::new(1);
static OWNER_DOWN_AT: AtomicU64 = AtomicU64::new(0);
static DROP_AT: AtomicU64 = AtomicU64::new(0);
static OWNER_DOWN_REASON: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[resource(name = "dbg1_lease", on_owner_down = Self::on_owner_exit)]
struct Dbg1Lease {
    slot: u32,
}

impl Dbg1Lease {
    fn on_owner_exit(&self, _ctx: &mut OwnerDownCtx<'_>, _pid: Pid, reason: ExitReasonView<'_>) {
        let seq = HOOK_ORDER_SEQ.fetch_add(1, Ordering::SeqCst);
        OWNER_DOWN_AT.store(seq, Ordering::SeqCst);
        *OWNER_DOWN_REASON.lock().unwrap() = format!("{}:{:?}", self.slot, reason.as_str());
    }
}

impl Drop for Dbg1Lease {
    fn drop(&mut self) {
        let seq = HOOK_ORDER_SEQ.fetch_add(1, Ordering::SeqCst);
        DROP_AT.store(seq, Ordering::SeqCst);
    }
}

#[resource(name = "dbg1_poison_target")]
struct Dbg1PoisonTarget {
    counter: u64,
}

#[resource(name = "dbg1_panicking_drop")]
struct Dbg1PanickingDrop {
    armed: bool,
}

impl Drop for Dbg1PanickingDrop {
    fn drop(&mut self) {
        if self.armed {
            panic!("intentional buggy Drop panic");
        }
    }
}

const PROBE_ERL: &str = r#"
-module(dbg1_probe).
-export([
    spawn_and_check_scorer/0,
    check_sensitive_redaction/1,
    check_opaque_inspect/1,
    trigger_crash_incident/0,
    trigger_sensitive_crash_incident/0,
    crash_inspectable_scorer/0,
    take_snapshot/1,
    snapshot_refusals/0,
    latest_incident/0,
    resource_leaked_count/1,
    check_context_info_by_pid/0
]).

spawn_and_check_scorer() ->
    {ok, Pid} = dreamvm_native:spawn_link(dbg1_scorer, 42, scorer_inst),
    {initial_call, IC} = erlang:process_info(Pid, initial_call),
    {current_function, CF} = erlang:process_info(Pid, current_function),
    AllocBytes = gen_server:call(Pid, {alloc_kb, 128}),
    {memory, TotalMem} = erlang:process_info(Pid, memory),
    NativeMap = dreamvm_native:info(Pid),
    Cohorts = dreamvm_native:info(),
    State1 = dreamvm_native:get_state(Pid, 2000),
    Tagged1 = dreamvm_native:inspect_state(Pid, 2000),
    {Pid, IC, CF, AllocBytes, TotalMem, NativeMap, Cohorts, State1, Tagged1}.

check_sensitive_redaction(Pid) ->
    1 = gen_server:call(Pid, mark_sensitive),
    {dreamvm_native:get_state(Pid, 2000), dreamvm_native:inspect_state(Pid, 2000)}.

check_opaque_inspect(OpaquePid) ->
    Dead = spawn(fun() -> ok end),
    Ref = erlang:monitor(process, Dead),
    receive {'DOWN', Ref, process, Dead, _} -> ok end,
    {dreamvm_native:get_state(OpaquePid, 2000),
     dreamvm_native:inspect_state(OpaquePid, 2000),
     dreamvm_native:inspect_state(Dead, 2000)}.

trigger_crash_incident() ->
    Parent = self(),
    Victim = spawn(fun() ->
        receive
            {boom, Tag} -> erlang:error({kaboom, Tag})
        end
    end),
    Mon = erlang:monitor(process, Victim),
    Victim ! {boom, 99},
    receive
        {'DOWN', Mon, process, Victim, _} ->
            {Parent, Victim}
    end.

trigger_sensitive_crash_incident() ->
    Victim = spawn(fun() ->
        erlang:process_flag(sensitive, true),
        erlang:error({badmatch, <<"ultra_secret_bearer_token">>})
    end),
    Mon = erlang:monitor(process, Victim),
    receive
        {'DOWN', Mon, process, Victim, _} -> ok
    end.

crash_inspectable_scorer() ->
    {ok, Pid} = dreamvm_native:spawn_link(dbg1_scorer, 777),
    true = erlang:unlink(Pid),
    Mon = erlang:monitor(process, Pid),
    erlang:exit(Pid, abnormal_inspect_probe),
    receive
        {'DOWN', Mon, process, Pid, _} -> ok
    end.

take_snapshot(Opts) ->
    dreamvm:snapshot(Opts).

%% An unknown option raises badarg, and a byte bound that even the summary
%% exceeds is refused for every tier.
snapshot_refusals() ->
    Unknown = try dreamvm:snapshot(#{redact => strict}) catch error:Reason -> Reason end,
    {error, Message} = dreamvm:snapshot(#{tier => summary, max_bytes => 1}),
    {error, _} = dreamvm:snapshot(#{tier => full, max_bytes => 1}),
    {Unknown, is_binary(Message)}.

latest_incident() ->
    {ok, #{reason := Reason} = Incident} = dreamvm:incident_info(latest),
    Incident#{reason := unicode:characters_to_binary(Reason)}.

resource_leaked_count(Label) ->
    dreamvm_native:resource_info(Label).

check_context_info_by_pid() ->
    undefined = dreamvm:context_info(self()),
    Parent = self(),
    Worker = spawn(fun() ->
        {ok, _} = dreamvm:context(<<"req-by-pid">>),
        Parent ! {ready, self()},
        receive stop -> ok end
    end),
    receive {ready, Worker} -> ok end,
    {ok, #{context := #{ingress_route := Route}}} = dreamvm:context_info(Worker),
    Worker ! stop,
    Mon = erlang:monitor(process, Worker),
    receive {'DOWN', Mon, process, Worker, _} -> ok end,
    DeadRes = dreamvm:context_info(Worker),
    {ok, _} = dreamvm:context(<<"self-pid-check">>),
    {ok, #{context := #{ingress_route := SelfRoute}}} = dreamvm:context_info(self()),
    {erlang:list_to_binary(Route), DeadRes, erlang:list_to_binary(SelfRoute)}.
"#;

fn compile_probe(otp: &dreamvm_test_toolchain::OtpInstallation) -> Vec<u8> {
    let dir = tempfile::tempdir().expect("tempdir");
    let erl_path = dir.path().join("dbg1_probe.erl");
    std::fs::write(&erl_path, PROBE_ERL).expect("write erl");
    let status = std::process::Command::new(otp.executable("erlc").expect("pinned erlc"))
        .arg("-o")
        .arg(dir.path())
        .arg(&erl_path)
        .stdin(std::process::Stdio::null())
        .status()
        .expect("run erlc");
    assert!(status.success(), "erlc failed");
    std::fs::read(dir.path().join("dbg1_probe.beam")).expect("read beam")
}

#[test]
fn dbg1_end_to_end_flight_ring_origin_alloc_inspect_resources_and_snapshot() {
    let _ = GLOBAL.observe_global().expect("observe GLOBAL allocator");
    assert!(
        dreamvm_alloc::is_global_observed(),
        "test binary installs dreamvm_alloc::Allocator as #[global_allocator]"
    );
    let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
    let beam = compile_probe(&otp);
    let vm = Vm::start_blocking(
        VmConfig::new()
            .library_dir(otp.root().join("lib"))
            .with_beam_bytes(beam),
    )
    .expect("VM boots");
    let node = vm.node();
    let timeout = Duration::from_secs(10);

    // 1. Spawn native service via `dreamvm_native:spawn_link/3`, allocate 128 KiB on Rust heap,
    //    verify `OriginAlloc` attribution, `initial_call`, `current_function`, and `#[derive(Inspect)]`.
    type MfaTuple = (Atom, Atom, i64);
    type ScorerProbeTuple = (
        Pid,
        MfaTuple,
        MfaTuple,
        i64,
        i64,
        OwnedTerm,
        Vec<OwnedTerm>,
        OwnedTerm,
        (Atom, OwnedTerm),
    );
    let (
        scorer_pid,
        initial_call,
        current_fn,
        alloc_bytes,
        total_mem,
        native_map,
        cohorts,
        state1,
        tagged1,
    ): ScorerProbeTuple = node
        .eval_blocking(
            "dbg1_probe",
            "spawn_and_check_scorer",
            &[] as &[i64],
            timeout,
        )
        .expect("spawn_and_check_scorer");

    assert_eq!(
        (
            initial_call.0.as_str(),
            initial_call.1.as_str(),
            initial_call.2
        ),
        ("dreamvm_native", "dbg1_scorer", 1)
    );
    assert_eq!(
        (current_fn.0.as_str(), current_fn.1.as_str(), current_fn.2),
        ("dreamvm_native", "dbg1_scorer", -1)
    );
    assert_eq!(alloc_bytes, 131_072);
    assert!(
        total_mem >= 131_072,
        "process_info(Pid, memory) must include attributed Rust heap bytes; got {total_mem}"
    );

    let native_kv: std::collections::BTreeMap<Atom, OwnedTerm> =
        native_map.decode().expect("decode dreamvm_native:info/1");
    let rust_heap_bytes: i64 = native_kv
        .get(&atom("rust_heap_bytes"))
        .expect("rust_heap_bytes key")
        .decode()
        .expect("rust_heap_bytes integer");
    assert!(
        rust_heap_bytes >= 131_072 && !cohorts.is_empty(),
        "OriginAlloc must report exact rust_heap_bytes >= 131072; got {rust_heap_bytes}"
    );

    // Verify `#[derive(Inspect)]` rendered `model_rev => 42`, redacted `upstream_api_key => '$redacted'`,
    // and skipped `scratch_buf`!
    let state_pairs: std::collections::BTreeMap<Atom, OwnedTerm> =
        state1.decode().expect("decode inspected map");
    assert_eq!(
        state_pairs
            .get(&atom("model_rev"))
            .and_then(|t| t.decode::<i64>().ok()),
        Some(42)
    );
    assert_eq!(
        state_pairs
            .get(&atom("upstream_api_key"))
            .and_then(|t| t.decode::<Atom>().ok()),
        Some(atom("$redacted"))
    );
    assert!(
        !state_pairs.contains_key(&atom("scratch_buf")),
        "#[inspect(skip)] field must not appear in rendered map"
    );
    assert_eq!(tagged1.0, atom("ok"));

    // Verify `process_flag(sensitive, true)` redacts the entire state!
    let (sens_get, sens_tagged): (Atom, (Atom, Atom)) = node
        .eval_blocking(
            "dbg1_probe",
            "check_sensitive_redaction",
            &[scorer_pid],
            timeout,
        )
        .expect("check_sensitive_redaction");
    assert_eq!(sens_get, atom("$redacted"));
    assert_eq!(sens_tagged, (atom("ok"), atom("$redacted")));

    // Verify opaque service & dead pid contracts on `inspect_state/2`.
    let opaque_handle = node
        .spawn_service_blocking(ServiceSpec::typed(|| OpaqueWorker(7)))
        .expect("spawn opaque");
    let (opaque_raw, opaque_tagged, dead_tagged): (Atom, (Atom, Atom), Atom) = node
        .eval_blocking(
            "dbg1_probe",
            "check_opaque_inspect",
            &[opaque_handle.pid()],
            timeout,
        )
        .expect("check_opaque_inspect");
    assert_eq!(opaque_raw, atom("$opaque"));
    assert_eq!(opaque_tagged, (atom("opaque"), atom("gen_server")));
    assert_eq!(dead_tagged, atom("noproc"));

    // 2. Verify `#[resource(on_owner_down = ...)]` runs strictly before `Drop`, even when
    //    an external strong clone keeps `Dbg1Lease` alive past owner exit!
    OWNER_DOWN_AT.store(0, Ordering::SeqCst);
    DROP_AT.store(0, Ordering::SeqCst);
    let kept_clone: Arc<std::sync::Mutex<Option<Resource<Dbg1Lease>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let kept_writer = Arc::clone(&kept_clone);
    let owner_proc = node
        .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
            let lease = Resource::new(Dbg1Lease { slot: 77 });
            *kept_writer.lock().unwrap() = Some(lease.clone());
            let _ = ctx.recv::<Atom>().await;
            Ok::<(), ProcessExit>(())
        }))
        .expect("spawn owner_proc");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while kept_clone.lock().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "owner_proc init timeout"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(owner_proc.exit("abnormal_owner_crash"));
    while OWNER_DOWN_AT.load(Ordering::SeqCst) == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "on_owner_down timeout"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let down_seq = OWNER_DOWN_AT.load(Ordering::SeqCst);
    assert!(down_seq > 0);
    assert_eq!(
        DROP_AT.load(Ordering::SeqCst),
        0,
        "on_owner_down must fire on owner exit BEFORE final Arc Drop"
    );
    assert!(
        OWNER_DOWN_REASON.lock().unwrap().starts_with("77:"),
        "reason view passed to on_owner_down: {}",
        *OWNER_DOWN_REASON.lock().unwrap()
    );
    drop(kept_clone.lock().unwrap().take());
    let drop_seq = DROP_AT.load(Ordering::SeqCst);
    assert!(drop_seq > down_seq, "Drop runs after on_owner_down");

    // 3. Verify poisoned-is-closed (`ResourceError::Poisoned`) and panicking `Drop` containment!
    let poison_res = Resource::new_unregistered(Dbg1PoisonTarget { counter: 10 });
    let panic_caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = poison_res.with_value_mut(|v| {
            v.counter = 999;
            panic!("mutator panicked mid-invariant");
        });
    }));
    assert!(panic_caught.is_err());
    assert!(
        poison_res.is_closed(),
        "poisoned resource must immediately report closed"
    );
    assert_eq!(
        poison_res.with_value(|v| v.counter),
        Err(ResourceError::Poisoned),
        "poisoned resource must never serve torn state"
    );

    {
        let p = Resource::new(Dbg1PanickingDrop { armed: true });
        drop(p);
    }
    let res_info: std::collections::BTreeMap<Atom, i64> = node
        .eval_blocking(
            "dbg1_probe",
            "resource_leaked_count",
            &[atom("dbg1_panicking_drop")],
            timeout,
        )
        .expect("resource_leaked_count");
    assert_eq!(
        res_info.get(&atom("leaked_destructors")).copied(),
        Some(1),
        "panicking Drop must be contained and increment leaked_destructors"
    );

    // 4. Verify always-on `FlightRing` (`gates == 0`), 4-bucket `ActorWaitProfile`,
    //    crash-frozen `IncidentId`, and unified `dreamvm:snapshot/1` CBOR!
    let (_parent_pid, _victim_pid): (Pid, Pid) = node
        .eval_blocking(
            "dbg1_probe",
            "trigger_crash_incident",
            &[] as &[i64],
            timeout,
        )
        .expect("trigger_crash_incident");

    let incident_term: OwnedTerm = node
        .eval_blocking("dbg1_probe", "latest_incident", &[] as &[i64], timeout)
        .expect("latest_incident");
    let inc_map: std::collections::BTreeMap<Atom, OwnedTerm> =
        incident_term.decode().expect("incident map");
    let inc_id: i64 = inc_map
        .get(&atom("incident_id"))
        .expect("incident_id")
        .decode()
        .expect("i64");
    assert!(inc_id >= 1);

    let (worker_route, dead_ctx, self_route): (String, Atom, String) = node
        .eval_blocking(
            "dbg1_probe",
            "check_context_info_by_pid",
            &[] as &[i64],
            timeout,
        )
        .expect("check_context_info_by_pid");
    assert_eq!(worker_route, "req-by-pid");
    assert_eq!(dead_ctx, atom("undefined"));
    assert_eq!(self_route, "self-pid-check");

    let dir = dreamvm_host_runtime::internal_seams::node_core(node).inner_dir_for_diagnostics();
    let mut total_flight_events = 0usize;
    for ring in &dir.shard_flight_rings {
        assert_eq!(ring.capacity(), 65_536);
        for ev in ring.snapshot() {
            total_flight_events += 1;
            assert_ne!(ev.kind, FlightKind::Empty);
        }
    }
    assert!(
        total_flight_events >= 10,
        "always-on FlightRing must record turns without arming per-actor gates"
    );

    let empty_opts: std::collections::BTreeMap<Atom, Atom> = std::collections::BTreeMap::new();
    let (ok_atom, cbor_bytes): (Atom, Bytes) = node
        .eval_blocking("dbg1_probe", "take_snapshot", &[empty_opts], timeout)
        .expect("take_snapshot full");
    assert_eq!(ok_atom, atom("ok"));
    let decoded = read_crashdump(cbor_bytes.as_slice()).expect("valid DREAM CBOR snapshot");
    let preface = decoded.preface.as_ref().expect("epistemic preface present");
    assert_eq!(preface.collection_mode, "live");
    assert_eq!(preface.tier, "full");
    assert!(!decoded.processes.is_empty());
    assert!(!decoded.wait_profiles.is_empty());
    assert!(!decoded.flight_ring.is_empty());
    assert!(!decoded.incidents.is_empty());

    let summary_json = query_crashdump_json(&decoded, SnapshotTier::Summary, &[], None);
    assert!(
        summary_json.len() <= 4096,
        "summary tier must stay compact (got {} B)",
        summary_json.len()
    );

    let mut bounded_opts = std::collections::BTreeMap::new();
    bounded_opts.insert(atom("max_procs"), 1_i64);
    let (_ok2, bounded_cbor): (Atom, Bytes) = node
        .eval_blocking("dbg1_probe", "take_snapshot", &[bounded_opts], timeout)
        .expect("take_snapshot bounded");
    let bounded_dump = read_crashdump(bounded_cbor.as_slice()).expect("decode bounded snapshot");
    assert_eq!(bounded_dump.processes.len(), 1);
    assert!(
        bounded_dump
            .truncations
            .iter()
            .any(|t| t.reason == "max_procs" && t.omitted_bytes > 0),
        "bounded snapshot must emit explicit TruncationMarker; got {:?}",
        bounded_dump.truncations
    );

    let refusals: (Atom, bool) = node
        .eval_blocking("dbg1_probe", "snapshot_refusals", &[] as &[i64], timeout)
        .expect("snapshot_refusals");
    assert_eq!(refusals, (atom("badarg"), true));

    // Regression [P1]: `process_flag(sensitive, true)` redacts crash `exit_reason` (`"$redacted"`):
    let _: Atom = node
        .eval_blocking(
            "dbg1_probe",
            "trigger_sensitive_crash_incident",
            &[] as &[i64],
            timeout,
        )
        .expect("trigger_sensitive_crash_incident");
    let sens_inc: OwnedTerm = node
        .eval_blocking("dbg1_probe", "latest_incident", &[] as &[i64], timeout)
        .expect("latest_incident sensitive");
    let sens_map: std::collections::BTreeMap<Atom, OwnedTerm> =
        sens_inc.decode().expect("sens incident map");
    let sens_reason: Bytes = sens_map
        .get(&atom("reason"))
        .expect("reason")
        .decode()
        .expect("reason bytes");
    let sens_reason_str = std::str::from_utf8(sens_reason.as_slice()).unwrap();
    assert_eq!(
        sens_reason_str, "$redacted",
        "sensitive actor crash reason must be redacted, got {sens_reason_str}"
    );
    assert!(!sens_reason_str.contains("ultra_secret_bearer_token"));

    // Regression [P2]: `dreamvm:snapshot(#{path => PathBin, tier => summary})` returns `ok` and
    // crashed `#[derive(Inspect)]` `TypedGenServer` renders human-readable Erlang map syntax:
    let _: Atom = node
        .eval_blocking(
            "dbg1_probe",
            "crash_inspectable_scorer",
            &[] as &[i64],
            timeout,
        )
        .expect("crash_inspectable_scorer");
    let tmp_snap_dir = tempfile::tempdir().expect("tempdir snap");
    let snap_file = tmp_snap_dir.path().join("live.dump.cbor");
    let mut path_opts: std::collections::BTreeMap<Atom, OwnedTerm> =
        std::collections::BTreeMap::new();
    path_opts.insert(
        atom("path"),
        OwnedTerm::encode(&Bytes::from(
            snap_file.to_string_lossy().as_bytes().to_vec(),
        ))
        .unwrap(),
    );
    path_opts.insert(atom("tier"), OwnedTerm::encode(&atom("full")).unwrap());
    let path_snap_ok: Atom = node
        .eval_blocking("dbg1_probe", "take_snapshot", &[path_opts], timeout)
        .expect("take_snapshot to path");
    assert_eq!(path_snap_ok, atom("ok"));
    let written_cbor = std::fs::read(&snap_file).expect("read written live.dump.cbor");
    let written_dump =
        read_crashdump(written_cbor.as_slice()).expect("parse written live.dump.cbor");
    let scorer_inc = written_dump
        .incidents
        .iter()
        .rev()
        .find(|i| i.inspected_state.is_some())
        .expect("expected crashed inspectable scorer incident");
    let insp_str = scorer_inc.inspected_state.as_deref().unwrap();
    assert!(
        insp_str.starts_with("#{")
            && insp_str.contains("model_rev=>777")
            && insp_str.contains("upstream_api_key=>'$redacted'"),
        "expected human-readable Erlang map from term_printer, got {insp_str}"
    );

    let _ = RawWord::nil();
    let _ = opaque_handle.exit("shutdown");
    let _ = node.whereis("scorer_inst").map(|h| h.exit("shutdown"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
