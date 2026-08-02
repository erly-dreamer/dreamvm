//! Measurement-only generated executable for the AOT multi-VM ownership lane.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::time::{Duration, Instant};

use dreamvm_native::embed::{SchedulerTopology, Vm, VmConfig};
use serde_json::{Value, json};

mod aot {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/.dreamvm/aot/catalog.rs"
    ));
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Execution {
    Interpreter,
    Aot,
    Dynamic,
}

impl Execution {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "interpreter" => Ok(Self::Interpreter),
            "aot" => Ok(Self::Aot),
            "dynamic" => Ok(Self::Dynamic),
            _ => Err(format!("unknown execution mode {value:?}")),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Interpreter => "interpreter",
            Self::Aot => "aot",
            Self::Dynamic => "dynamic",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Runtime {
    Minimal,
    Otp,
}

impl Runtime {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "minimal" => Ok(Self::Minimal),
            "otp" => Ok(Self::Otp),
            _ => Err(format!("unknown runtime profile {value:?}")),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Otp => "otp",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BundleStrategy {
    Clone,
    Factory,
}

impl BundleStrategy {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "clone" => Ok(Self::Clone),
            "factory" => Ok(Self::Factory),
            _ => Err(format!("unknown bundle strategy {value:?}")),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Clone => "clone",
            Self::Factory => "factory",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Phase {
    Ready,
    FirstCall,
    PreJit,
    JitTrigger,
    WarmCall,
}

impl Phase {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "ready" => Ok(Self::Ready),
            "first-call" => Ok(Self::FirstCall),
            "pre-jit" => Ok(Self::PreJit),
            "jit-trigger" => Ok(Self::JitTrigger),
            "warm-call" => Ok(Self::WarmCall),
            _ => Err(format!("unknown terminal phase {value:?}")),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::FirstCall => "first_call",
            Self::PreJit => "pre_jit",
            Self::JitTrigger => "jit_trigger",
            Self::WarmCall => "warm_call",
        }
    }
}

struct Arguments {
    execution: Execution,
    runtime: Runtime,
    bundle: BundleStrategy,
    vm_count: usize,
    through: Phase,
    hold: bool,
}

fn arguments() -> Result<Arguments, String> {
    let mut execution = None;
    let mut runtime = None;
    let mut bundle = None;
    let mut vm_count = None;
    let mut through = None;
    let mut hold = false;
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--execution" => {
                execution = Some(Execution::parse(
                    &args.next().ok_or("--execution requires a value")?,
                )?);
            }
            "--runtime" => {
                runtime = Some(Runtime::parse(
                    &args.next().ok_or("--runtime requires a value")?,
                )?);
            }
            "--bundle" => {
                bundle = Some(BundleStrategy::parse(
                    &args.next().ok_or("--bundle requires a value")?,
                )?);
            }
            "--vms" => {
                let value = args.next().ok_or("--vms requires a value")?;
                let parsed = value
                    .parse::<usize>()
                    .map_err(|error| format!("invalid --vms value {value:?}: {error}"))?;
                if parsed == 0 {
                    return Err("--vms must be positive".to_owned());
                }
                vm_count = Some(parsed);
            }
            "--through" => {
                through = Some(Phase::parse(
                    &args.next().ok_or("--through requires a value")?,
                )?);
            }
            "--hold" => hold = true,
            _ => return Err(format!("unknown argument {flag:?}")),
        }
    }
    Ok(Arguments {
        execution: execution.ok_or("missing --execution")?,
        runtime: runtime.ok_or("missing --runtime")?,
        bundle: bundle.ok_or("missing --bundle")?,
        vm_count: vm_count.ok_or("missing --vms")?,
        through: through.ok_or("missing --through")?,
        hold,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Counters {
    static_attempts: u64,
    static_completions: u64,
    dynamic_completions: u64,
    cache_insertions: u64,
}

impl Counters {
    fn read() -> Self {
        Self {
            static_attempts: dreamvm_jit_cranelift::static_entry_native_attempts(),
            static_completions: dreamvm_jit_cranelift::static_entry_native_completions(),
            dynamic_completions: dreamvm_jit_cranelift::dynamic_entry_native_completions(),
            cache_insertions: dreamvm_jit_cranelift::jit_cache_insertions(),
        }
    }

    fn json(self) -> Value {
        json!({
            "static_attempts": self.static_attempts,
            "static_completions": self.static_completions,
            "dynamic_completions": self.dynamic_completions,
            "cache_insertions": self.cache_insertions,
        })
    }
}

fn application_bundle() -> dreamvm_cli::ApplicationBundle {
    dreamvm_cli::ApplicationBundle::new([dreamvm_cli::EmbeddedApplication::from_zip_bytes(
        "aot_probe",
        "1.0.0",
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.dreamvm/applications/aot_probe-1.0.0.zip"
        )),
    )
    .expect("generated application archive must be valid")])
    .expect("generated application identities must be unique")
}

fn runtime_bundle(runtime: Runtime) -> dreamvm_cli::RuntimeBundle {
    let applications = application_bundle();
    match runtime {
        Runtime::Minimal => dreamvm_cli::RuntimeBundle::minimal(applications),
        Runtime::Otp => {
            dreamvm_cli::compiled_runtime_bundle(dreamvm_cli::RuntimeProfile::Otp, applications)
                .expect("generated OTP runtime must be valid")
        }
    }
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn run_call(vms: &[Vm], argument: i64) -> Result<Vec<i64>, String> {
    vms.iter()
        .map(|vm| {
            vm.node()
                .eval_blocking("rec_mutual", "mf", &[argument], Duration::from_secs(30))
                .map_err(|error| format!("rec_mutual:mf({argument}) failed: {error}"))
        })
        .collect()
}

fn record_boundary(
    phase: Phase,
    started: Instant,
    timings: &mut BTreeMap<String, u64>,
    counters: &mut BTreeMap<String, Value>,
) -> Counters {
    timings.insert(phase.as_str().to_owned(), elapsed_us(started));
    let snapshot = Counters::read();
    counters.insert(phase.as_str().to_owned(), snapshot.json());
    snapshot
}

fn assert_answers(phase: Phase, answers: &[i64], expected: i64, vm_count: usize) {
    assert_eq!(answers.len(), vm_count, "{phase:?} lost a VM answer");
    assert!(
        answers.iter().all(|answer| *answer == expected),
        "{phase:?} returned a wrong answer: {answers:?}"
    );
}

fn assert_minimal_tiers(
    args: &Arguments,
    ready: Counters,
    first: Option<Counters>,
    pre_jit: Option<Counters>,
    trigger: Option<Counters>,
    warm: Option<Counters>,
) {
    if args.runtime != Runtime::Minimal {
        return;
    }
    match args.execution {
        Execution::Interpreter => {
            for observed in [first, pre_jit, trigger, warm].into_iter().flatten() {
                assert_eq!(observed, ready, "interpreter counters must remain flat");
            }
        }
        Execution::Aot => {
            for (calls, observed) in [(1_u64, first), (7, pre_jit), (8, trigger), (9, warm)] {
                if let Some(observed) = observed {
                    let expected = calls * args.vm_count as u64;
                    assert!(
                        observed.static_attempts >= ready.static_attempts + expected,
                        "retained entry attempts did not cover every VM call"
                    );
                    assert!(
                        observed.static_completions >= ready.static_completions + expected,
                        "retained entry completions did not cover every VM call"
                    );
                    assert_eq!(
                        observed.cache_insertions, ready.cache_insertions,
                        "retained execution populated the dynamic cache"
                    );
                    assert_eq!(
                        observed.dynamic_completions, ready.dynamic_completions,
                        "retained execution completed in dynamic native code"
                    );
                }
            }
        }
        Execution::Dynamic => {
            for observed in [first, pre_jit].into_iter().flatten() {
                assert_eq!(
                    observed.static_attempts, ready.static_attempts,
                    "empty-catalog execution attempted retained text"
                );
                assert_eq!(
                    observed.static_completions, ready.static_completions,
                    "empty-catalog execution completed retained text"
                );
                assert_eq!(
                    observed.cache_insertions, ready.cache_insertions,
                    "dynamic execution compiled before the eighth call"
                );
                assert_eq!(
                    observed.dynamic_completions, ready.dynamic_completions,
                    "dynamic execution completed natively before the eighth call"
                );
            }
            if let Some(observed) = trigger {
                assert_eq!(observed.static_attempts, ready.static_attempts);
                assert_eq!(observed.static_completions, ready.static_completions);
                assert!(
                    observed.cache_insertions > ready.cache_insertions,
                    "eighth calls did not populate scheduler-local JIT caches"
                );
                assert!(
                    observed.dynamic_completions
                        >= ready.dynamic_completions + args.vm_count as u64,
                    "eighth calls did not complete dynamically for every VM"
                );
            }
            if let (Some(trigger), Some(warm)) = (trigger, warm) {
                assert!(
                    warm.dynamic_completions >= trigger.dynamic_completions + args.vm_count as u64,
                    "warm calls did not reuse dynamic native code for every VM"
                );
            }
        }
    }
}

fn run() -> Result<(), String> {
    let args = arguments()?;
    let linked_count = aot::linked_artifacts().len();
    match args.execution {
        Execution::Aot if linked_count == 0 => {
            return Err("AOT mode requires a nonempty linked catalog".to_owned());
        }
        Execution::Interpreter | Execution::Dynamic if linked_count != 0 => {
            return Err(
                "interpreter and dynamic modes require the empty-catalog subject".to_owned(),
            );
        }
        _ => {}
    }

    let _ = dreamvm_logging::init(dreamvm_logging::Format::Json, "warn");
    let started = Instant::now();
    let install_started = Instant::now();
    dreamvm_cli::register_static_artifacts(aot::linked_artifacts())
        .map_err(|error| format!("cannot install linked static artifacts: {error}"))?;
    let catalog_install_us = elapsed_us(install_started);
    if args.execution != Execution::Interpreter {
        dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
    }

    let mut bundle_build_us = Vec::new();
    let shared_bundle = if args.bundle == BundleStrategy::Clone {
        let bundle_started = Instant::now();
        let bundle = runtime_bundle(args.runtime);
        bundle_build_us.push(elapsed_us(bundle_started));
        Some(bundle)
    } else {
        None
    };
    let mut vm_start_us = Vec::with_capacity(args.vm_count);
    let mut vms = Vec::with_capacity(args.vm_count);
    for _ in 0..args.vm_count {
        let bundle = match &shared_bundle {
            Some(bundle) => bundle.clone(),
            None => {
                let bundle_started = Instant::now();
                let bundle = runtime_bundle(args.runtime);
                bundle_build_us.push(elapsed_us(bundle_started));
                bundle
            }
        };
        let vm_started = Instant::now();
        let vm = Vm::start_blocking(
            VmConfig::new()
                .scheduler_topology(SchedulerTopology::single())
                .runtime_bundle(bundle),
        )
        .map_err(|error| format!("VM failed to reach ready: {error}"))?;
        vm_start_us.push(elapsed_us(vm_started));
        vms.push(vm);
    }

    let mut timings = BTreeMap::new();
    let mut counters = BTreeMap::new();
    let mut answers: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    let ready = record_boundary(Phase::Ready, started, &mut timings, &mut counters);
    let mut first = None;
    let mut pre_jit = None;
    let mut trigger = None;
    let mut warm = None;

    if args.through >= Phase::FirstCall {
        let values = run_call(&vms, 2)?;
        assert_answers(Phase::FirstCall, &values, 1, args.vm_count);
        answers.insert(Phase::FirstCall.as_str().to_owned(), values);
        first = Some(record_boundary(
            Phase::FirstCall,
            started,
            &mut timings,
            &mut counters,
        ));
    }
    if args.through >= Phase::PreJit {
        let mut values = Vec::new();
        for _ in 1..7 {
            values = run_call(&vms, 2)?;
        }
        assert_answers(Phase::PreJit, &values, 1, args.vm_count);
        answers.insert(Phase::PreJit.as_str().to_owned(), values);
        pre_jit = Some(record_boundary(
            Phase::PreJit,
            started,
            &mut timings,
            &mut counters,
        ));
    }
    if args.through >= Phase::JitTrigger {
        let values = run_call(&vms, 2)?;
        assert_answers(Phase::JitTrigger, &values, 1, args.vm_count);
        answers.insert(Phase::JitTrigger.as_str().to_owned(), values);
        trigger = Some(record_boundary(
            Phase::JitTrigger,
            started,
            &mut timings,
            &mut counters,
        ));
    }
    if args.through >= Phase::WarmCall {
        let values = run_call(&vms, 20)?;
        assert_answers(Phase::WarmCall, &values, 6_765, args.vm_count);
        answers.insert(Phase::WarmCall.as_str().to_owned(), values);
        warm = Some(record_boundary(
            Phase::WarmCall,
            started,
            &mut timings,
            &mut counters,
        ));
    }

    assert_minimal_tiers(&args, ready, first, pre_jit, trigger, warm);
    let payload = json!({
        "schema_version": 1,
        "execution": args.execution.as_str(),
        "runtime": args.runtime.as_str(),
        "bundle": args.bundle.as_str(),
        "vm_count": args.vm_count,
        "through": args.through.as_str(),
        "scheduler": {
            "per_vm_total": 1,
            "per_vm_online": 1,
            "start_order": "sequential",
            "call_order": "round-robin",
        },
        "artifacts": {"linked_count": linked_count},
        "timings_us": {
            "static_catalog_install": catalog_install_us,
            "bundle_build": bundle_build_us,
            "vm_start": vm_start_us,
            "boundaries": timings,
        },
        "counters": counters,
        "answers": answers,
        "counter_classification": if args.runtime == Runtime::Minimal {
            "exact isolated tier assertion"
        } else {
            "observational; OTP boot and background work may contribute"
        },
    });
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{payload}").map_err(|error| error.to_string())?;
    stdout.flush().map_err(|error| error.to_string())?;
    drop(stdout);
    if args.hold {
        let mut release = String::new();
        std::io::stdin()
            .read_line(&mut release)
            .map_err(|error| error.to_string())?;
    }
    std::process::exit(0);
}

fn main() {
    if let Err(error) = run() {
        eprintln!("aot-multivm-probe: {error}");
        std::process::exit(2);
    }
}
