//! End-to-end coverage for on-demand module loading from the code path.
//!
//! This is the decisive end-to-end proof of the auto-load hook (DREAM's
//! `error_handler:undefined_function/3` -> `code:ensure_loaded/1`). The autoload
//! cases register only the caller and leave the callee as a `.beam` on the code
//! path, so a successful result proves that the scheduler parked the caller,
//! loaded the module, and resumed the original instruction. The loaded-export
//! miss cases deliberately preload their target and handler before the process
//! snapshot is created.
//!
//! The matrix covers every cross-module dispatch path so a regression on any
//! one is visible to the suite: plain `CallExt`
//! (non-tail); `CallExtOnly` (tail call); the `apply` opcode (`erlang:apply/3`);
//! `apply_last` (tail `erlang:apply/3`); and `apply_fun`, including an external
//! comparator driven through a higher-order BIF in both runtime compositions.
//! Those external-fun cases prove that the scheduler can park the caller, load
//! the fun's module, and resume the exact callback without replay.
//! They also cover a loaded owner with a missing export and an absent owner,
//! proving the two catchable `undef` terminals do not enter an auto-load loop.
//! A later-callback tail case proves that the default native continuation does
//! not replay an already-completed callback and preserves the discarded outer
//! raise-site frame across the wait.
//!
//! The fixtures are compiled at test time with the `mise`-pinned OTP `erlc`
//! (29.0.5): real BEAM bytes from the real toolchain, not constructed IR and
//! not a mocked module. Tests skip cleanly if `erlc` is unavailable.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifCostModel, BifRegistration, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::BifVisibility;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{BifCostModel, BifRegistration, BifVisibility, NativeOutcome};
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_process::SpawnOpts;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{ProcessPriority, ProcessStatus};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerRunValue};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::BifResolver;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

static EXTERNAL_COMPARATOR_TRANSCRIPT: std::sync::Mutex<Vec<(i64, i64)>> =
    std::sync::Mutex::new(Vec::new());
#[cfg(not(feature = "term-heap-kernel-migration"))]
static LATER_ITERATION_TRANSCRIPT: std::sync::Mutex<Vec<String>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Default)]
struct CapturedDispatch {
    site: Option<String>,
    module: Option<String>,
    function: Option<String>,
    arity: Option<u64>,
    outcome: Option<String>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct DispatchVisitor {
    captured: CapturedDispatch,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl tracing::field::Visit for DispatchVisitor {
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "arity" {
            self.captured.arity = Some(value);
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        let destination = match field.name() {
            "site" => &mut self.captured.site,
            "module" => &mut self.captured.module,
            "function" => &mut self.captured.function,
            "outcome" => &mut self.captured.outcome,
            _ => return,
        };
        *destination = Some(value.to_owned());
    }

    fn record_debug(&mut self, _field: &tracing::field::Field, _value: &dyn std::fmt::Debug) {}
}

#[cfg(feature = "term-heap-kernel-migration")]
struct DispatchSubscriber {
    events: std::sync::Arc<std::sync::Mutex<Vec<CapturedDispatch>>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl tracing::Subscriber for DispatchSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "dreamvm_interp::dispatch"
            && *metadata.level() == tracing::Level::TRACE
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn new_span(&self, _attributes: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = DispatchVisitor {
            captured: CapturedDispatch::default(),
        };
        event.record(&mut visitor);
        self.events
            .lock()
            .expect("dispatch trace lock")
            .push(visitor.captured);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

#[cfg(feature = "term-heap-kernel-migration")]
fn capture_dispatches<T>(run: impl FnOnce() -> T) -> (T, Vec<CapturedDispatch>) {
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = DispatchSubscriber {
        events: std::sync::Arc::clone(&events),
    };
    let result = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        run()
    });
    let events = std::sync::Arc::try_unwrap(events)
        .expect("the scoped subscriber releases its dispatch transcript")
        .into_inner()
        .expect("dispatch trace lock");
    (result, events)
}

/// Locate the `mise`-pinned OTP `erlc` (mise.toml: erlang 29.0.5).
fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
    erlc.is_file().then_some(erlc)
}

/// Execute one numeric fixture result on the same pinned OTP installation that
/// produced its BEAM files.
fn run_pinned_otp_integer(dir: &Path, expression: &str) -> Option<i64> {
    let erl = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erl")
        .ok()?;
    if !erl.is_file() {
        return None;
    }
    let output = Command::new(erl)
        .arg("+S")
        .arg("1:1")
        .arg("+SDcpu")
        .arg("1:1")
        .arg("+SDio")
        .arg("1")
        .arg("-pa")
        .arg(dir)
        .arg("-noshell")
        .arg("-eval")
        .arg(format!(
            "io:format(\"~B\", [(begin {expression} end)]), halt()."
        ))
        .output()
        .expect("run pinned OTP dynamic-apply oracle");
    assert!(
        output.status.success(),
        "pinned OTP dynamic-apply oracle failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout)
        .expect("pinned OTP output is UTF-8")
        .trim()
        .parse()
        .ok()
}

/// Compile `<name>.erl` (source `src`) to `<dir>/<name>.beam` via `erlc`.
fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
    assert!(
        dir.join(format!("{name}.beam")).is_file(),
        "{name}.beam must exist after erlc"
    );
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-d1b-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    p
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn fixture_bif_table() -> BifTable {
    fn record_external_comparator(args: &[Term]) -> NativeOutcome {
        let [left, right] = args else {
            return NativeOutcome::Except(dreamvm_error::Exception::badarg_no_interner());
        };
        let (ReprView::Int(left), ReprView::Int(right)) = (left.view(), right.view()) else {
            return NativeOutcome::Except(dreamvm_error::Exception::badarg_no_interner());
        };
        EXTERNAL_COMPARATOR_TRANSCRIPT
            .lock()
            .expect("external comparator transcript lock")
            .push((left, right));
        NativeOutcome::Return(Term::nil())
    }

    fn record_later_iteration(args: &[Term]) -> NativeOutcome {
        let [value] = args else {
            return NativeOutcome::Except(dreamvm_error::Exception::badarg_no_interner());
        };
        let ReprView::Atom(value) = value.view() else {
            return NativeOutcome::Except(dreamvm_error::Exception::badarg_no_interner());
        };
        LATER_ITERATION_TRANSCRIPT
            .lock()
            .expect("later-iteration transcript lock")
            .push(value.atom().as_str().to_owned());
        NativeOutcome::Return(Term::atom(
            erly_symbols::Atom::from_utf8(b"true").expect("true atom"),
        ))
    }

    let mut table = BifTable::new();
    table.extend_entries([
        BifRegistration {
            module: "d1b_autoload_probe",
            function: "record",
            arity: 2,
            cost_model: BifCostModel::Constant(1),
            func: record_external_comparator,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        },
        BifRegistration {
            module: "d1b_autoload_probe",
            function: "record_later_iteration",
            arity: 1,
            cost_model: BifCostModel::Constant(1),
            func: record_later_iteration,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        },
    ]);
    table
}

#[cfg(feature = "term-heap-kernel-migration")]
fn fixture_bif_table() -> BifTable {
    fn fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    fn fixture_add<'call>(
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        let result = args
            .with_term_ref_pair(0, 1, |left, right| {
                left.as_small()
                    .zip(right.as_small())
                    .and_then(|(left, right)| left.checked_add(right))
            })
            .ok()
            .flatten();
        let Some(result) = result else {
            return call
                .raise(ExceptionSpec::Badarith)
                .expect("the fixture-only selected terminal installs");
        };
        call.return_small(args, result)
            .expect("the fixture-only selected return installs")
    }

    fn fixture_multiply<'call>(
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        let result = args
            .with_term_ref_pair(0, 1, |left, right| {
                left.as_small()
                    .zip(right.as_small())
                    .and_then(|(left, right)| left.checked_mul(right))
            })
            .ok()
            .flatten();
        let Some(result) = result else {
            return call
                .raise(ExceptionSpec::Badarith)
                .expect("the fixture-only selected terminal installs");
        };
        call.return_small(args, result)
            .expect("the fixture-only selected return installs")
    }

    fn fixture_greater_or_equal<'call>(
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        let result = args
            .with_term_ref_pair(0, 1, |left, right| {
                left.as_small()
                    .zip(right.as_small())
                    .map(|(left, right)| left >= right)
            })
            .ok()
            .flatten();
        let Some(result) = result else {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("the fixture-only selected terminal installs");
        };
        call.return_bool(args, result)
            .expect("the fixture-only selected return installs")
    }

    fn record_external_comparator<'call>(
        call: &mut NativeCall<'call>,
        args: BifArgs<'call>,
    ) -> NativeOutcome<'call> {
        let pair = args
            .with_term_ref_pair(0, 1, |left, right| left.as_small().zip(right.as_small()))
            .ok()
            .flatten();
        let Some(pair) = pair else {
            return call
                .raise(ExceptionSpec::Badarg)
                .expect("the fixture-only selected terminal installs");
        };
        EXTERNAL_COMPARATOR_TRANSCRIPT
            .lock()
            .expect("external comparator transcript lock")
            .push(pair);
        call.return_bool(args, true)
            .expect("the fixture-only selected return installs")
    }

    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    bif_table.extend_entries([BifRegistration {
        module: "d1b_autoload_probe",
        function: "record",
        arity: 2,
        cost_model: BifCostModel::Constant(1),
        func: record_external_comparator,
        cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|entry| *entry != ("erlang", "apply", 3))
        .filter(|&(module, function, arity)| {
            let module =
                erly_symbols::Atom::from_utf8(module.as_bytes()).expect("canonical module atom");
            let function = erly_symbols::Atom::from_utf8(function.as_bytes())
                .expect("canonical function atom");
            bif_table.resolve_bif(&module, &function, arity).is_none()
        })
        .map(|(module, function, arity)| {
            let func = match (module, function, arity) {
                ("erlang", "+", 2) => fixture_add,
                ("erlang", "*", 2) => fixture_multiply,
                ("erlang", ">=", 2) => fixture_greater_or_equal,
                _ => fixture_bif,
            };
            BifRegistration {
                module,
                function,
                arity,
                cost_model: BifCostModel::Constant(1),
                func,
                cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
                capability: None,
                visibility: BifVisibility::Public,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: module_path!(),
            }
        })
        .collect::<Vec<_>>();
    bif_table.extend_entries(missing);
    bif_table
}

/// Build a scheduler whose code path is `dir`, register ONLY `caller_name`
/// (lowered against the scheduler's atom table so indices match the on-demand
/// load), and spawn `caller_name:run(arg)`. Returns the scheduler, the entry
/// pid, and the lowered caller module (re-spawnable by the caller if needed).
fn setup(dir: &Path, caller_name: &str, arg: i64) -> (Scheduler, dreamvm_term::Pid) {
    setup_with_preloads(dir, caller_name, arg, &[], &[])
}

/// Build the normal focused scheduler after adding exact code paths and
/// activating the requested modules before the caller snapshot is created.
fn setup_with_preloads(
    dir: &Path,
    caller_name: &str,
    arg: i64,
    extra_code_paths: &[&Path],
    preloads: &[(&Path, &str)],
) -> (Scheduler, dreamvm_term::Pid) {
    // Scheduler first: the caller is lowered against the SAME atom table the
    // scheduler + the auto-load lowering closure use.
    let mut sched = Scheduler::new(AtomTable::default(), fixture_bif_table());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    for path in extra_code_paths {
        sched.code_path_mut().add_pathz((*path).to_path_buf());
    }

    // Preload `otp/lists`. The selected runtime executes its higher-order
    // functions from this module, while the default runtime can dispatch the
    // corresponding native higher-order implementation.
    let lists_bytes = dreamvm_test_fixtures::fixture_bytes("otp/lists");
    let lists_repr = dreamvm_loader::parse_beam(lists_bytes).expect("parse otp/lists");
    let lists_module: DreamModule =
        lower(&lists_repr, &fixture_bif_table()).expect("lower otp/lists");
    sched
        .activate_portable_module(std::sync::Arc::new(lists_module))
        .expect("activate exact lists owner");
    for (path, module) in preloads {
        activate_disk_module(&mut sched, path, module);
    }

    let caller_bytes = std::fs::read(dir.join(format!("{caller_name}.beam"))).unwrap();
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse caller");
    let caller_module: DreamModule =
        lower(&caller_repr, &fixture_bif_table()).expect("lower caller");
    let caller_module = sched
        .activate_portable_module(std::sync::Arc::new(caller_module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = direct_entry(&sched, run_fn, arg);
    let entry = sched.spawn_activated_module(caller_module, entry, SpawnOpts::default());
    (sched, entry)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn direct_entry(_sched: &Scheduler, function: dreamvm_term::AtomIndex, arg: i64) -> EntryPoint {
    EntryPoint {
        function,
        args: vec![Term::from(arg)],
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn direct_entry(sched: &Scheduler, function: dreamvm_term::AtomIndex, arg: i64) -> EntryPoint {
    let argument = u8::try_from(arg).expect("autoload fixtures use one small integer argument");
    sched
        .prepare_selected_direct_entry(function, &[erly_etf::Term::SmallInteger(argument)])
        .expect("prepare selected direct entry")
}

/// The outcome of driving the entry process to a terminal state.
enum Outcome {
    Exited(SchedulerRunValue),
    Raised(String),
    DriveFailed(String),
}

/// Terminal result plus the number of times the entry visibly parked.
struct DriveObservation {
    outcome: Outcome,
    waiting_slots: usize,
}

/// Drive the scheduler until the entry process exits, raises, or the run queue
/// drains. Productive process slots and scheduler-owned async waits have
/// separate bounds so host latency cannot consume the execution budget.
fn drive(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Outcome {
    drive_observing_waits(sched, entry).outcome
}

fn drive_observing_waits(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> DriveObservation {
    const PRODUCTIVE_SLOT_BUDGET: usize = 200;
    const WALL_BUDGET: Duration = Duration::from_secs(10);

    let mut waiting_slots = 0;
    let mut productive_slots = 0;
    let mut drained_waits = 0;
    #[cfg(feature = "term-heap-kernel-migration")]
    let mut resident_action_waits = 0;
    let mut last_result = String::new();
    let mut last_productive = String::new();
    let deadline = Instant::now() + WALL_BUDGET;
    while productive_slots < PRODUCTIVE_SLOT_BUDGET {
        if Instant::now() >= deadline {
            #[cfg(feature = "term-heap-kernel-migration")]
            let entry_status = sched
                .test_with_resident(entry, |process| {
                    format!(
                        "{:?}/owner_exit_reason={}",
                        process.status,
                        process.has_pending_owner_exit_reason()
                    )
                })
                .unwrap_or_else(|| "not resident".to_owned());
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            let entry_status = sched
                .test_with_resident(entry, |process| format!("{:?}", process.status))
                .unwrap_or_else(|| "not resident".to_owned());
            return DriveObservation {
                outcome: Outcome::DriveFailed(format!(
                    "entry process did not reach a terminal state before the wall deadline: \
                     productive={productive_slots}, entry_waits={waiting_slots}, \
                     drained={drained_waits}, resident_action_waits={}, \
                     entry_status={entry_status}, last={last_result}, \
                     last_productive={last_productive}",
                    {
                        #[cfg(feature = "term-heap-kernel-migration")]
                        {
                            resident_action_waits
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        {
                            0
                        }
                    }
                )),
                waiting_slots,
            };
        }
        let result = sched.run_one();
        last_result = format!("{result:?}");
        match result {
            RunResult::Exited(pid, _, value) if &pid == entry => {
                return DriveObservation {
                    outcome: Outcome::Exited(value),
                    waiting_slots,
                };
            }
            RunResult::Exception(pid, error) if &pid == entry => {
                return DriveObservation {
                    outcome: Outcome::Raised(format!("{error:?}")),
                    waiting_slots,
                };
            }
            RunResult::Waiting(pid) if &pid == entry => {
                waiting_slots += 1;
                productive_slots += 1;
                last_productive = last_result.clone();
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            RunResult::ResidentActionWait(_) => {
                resident_action_waits += 1;
                sched.park_for_io_public(10);
            }
            RunResult::Drained => {
                drained_waits += 1;
                sched.park_for_io_public(10);
            }
            RunResult::ProcessCapacityWait(_) => {
                return DriveObservation {
                    outcome: Outcome::DriveFailed(
                        "autoload fixture unexpectedly exhausted process capacity".to_owned(),
                    ),
                    waiting_slots,
                };
            }
            RunResult::NodeTerminated(_) => {
                return DriveObservation {
                    outcome: Outcome::DriveFailed(
                        "autoload fixture unexpectedly terminated the node".to_owned(),
                    ),
                    waiting_slots,
                };
            }
            RunResult::HaltRequested(_) => {
                return DriveObservation {
                    outcome: Outcome::DriveFailed(
                        "autoload fixture unexpectedly requested a VM halt".to_owned(),
                    ),
                    waiting_slots,
                };
            }
            _ => {
                productive_slots += 1;
                last_productive = last_result.clone();
            }
        }
    }
    DriveObservation {
        outcome: Outcome::DriveFailed(format!(
            "entry process exhausted the productive process-slot budget: \
             drained={drained_waits}, last={last_result}"
        )),
        waiting_slots,
    }
}

fn expect_int(outcome: Outcome, want: i64, what: &str) {
    match outcome {
        Outcome::Exited(v) => {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            match v.view() {
                ReprView::Int(n) => assert_eq!(n, want, "{what}: expected {want}, got {n}"),
                other => panic!("{what}: expected integer {want}, got {other:?}"),
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            assert_eq!(
                v.as_portable_small(),
                Some(want),
                "{what}: expected integer {want}, got {v:?}"
            );
        }
        Outcome::Raised(error) => {
            panic!("{what}: process raised instead of auto-loading + returning: {error}")
        }
        Outcome::DriveFailed(detail) => panic!("{what}: {detail}"),
    }
}

fn expect_atom(outcome: Outcome, want: &str, what: &str) {
    match outcome {
        Outcome::Exited(value) => {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            match value.view() {
                ReprView::Atom(atom) => assert_eq!(atom.atom().as_str(), want, "{what}"),
                other => panic!("{what}: expected atom {want}, got {other:?}"),
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            assert_eq!(
                value.as_portable_atom().map(|atom| atom.as_str()),
                Some(want),
                "{what}: expected atom {want}, got {value:?}"
            );
        }
        Outcome::Raised(error) => panic!("{what}: process raised: {error}"),
        Outcome::DriveFailed(detail) => panic!("{what}: {detail}"),
    }
}

/// The standard callee, resolvable only on disk. `double/1` for arithmetic
/// callers; `id/1` for the fun path.
fn write_callee(erlc: &Path, dir: &Path) {
    compile(
        erlc,
        dir,
        "d1b_callee",
        "-module(d1b_callee).\n-export([double/1, id/1]).\ndouble(X) -> X * 2.\nid(X) -> X.\n",
    );
}

fn write_external_comparator(erlc: &Path, dir: &Path) {
    compile(
        erlc,
        dir,
        "d1b_external_order",
        "-module(d1b_external_order).\n-export([order/2]).\n\
         order(A, B) ->\n\
         \x20   d1b_autoload_probe:record(A, B),\n\
         \x20   A =< B.\n",
    );
}

fn activate_disk_module(
    sched: &mut Scheduler,
    dir: &Path,
    name: &str,
) -> std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let bytes = std::fs::read(dir.join(format!("{name}.beam"))).expect("read module beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse module");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower module");
    sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact module owner")
}

fn configure_error_handler(sched: &mut Scheduler, entry: &dreamvm_term::Pid, module: &str) {
    let handler = sched
        .atom_table()
        .intern(module)
        .expect("intern custom error-handler module");
    assert!(
        sched
            .test_with_resident_mut_preserving_membership(entry, |process| {
                process.flags.error_handler = Some(handler);
            })
            .is_some(),
        "the custom error-handler fixture process remains resident"
    );
}

fn assert_apply2_route(
    owner: &dreamvm_code_server::ActivatedExecutionModule,
    tail: bool,
    context: &str,
) {
    assert!(
        owner.module().instructions.iter().any(|instruction| {
            let dest = match (instruction, tail) {
                (Instruction::CallExtOnly { arity: 2, dest }, true)
                | (Instruction::CallExt { arity: 2, dest }, false) => dest,
                _ => return false,
            };
            owner
                .atom(dest.module)
                .is_some_and(|module| module.atom().as_str() == "erlang")
                && owner
                    .atom(dest.function)
                    .is_some_and(|function| function.atom().as_str() == "apply")
        }),
        "{context} must execute a real {} erlang:apply/2 instruction",
        if tail { "tail" } else { "non-tail" }
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_apply3_entry_route(
    owner: &dreamvm_code_server::ActivatedExecutionModule,
    function_name: &str,
    tail: bool,
    context: &str,
) {
    let function = owner
        .module()
        .functions
        .iter()
        .find(|function| {
            function.arity == 3
                && owner
                    .module()
                    .atom(function.name)
                    .is_some_and(|name| name.as_str() == function_name)
        })
        .unwrap_or_else(|| panic!("{context} must define {function_name}/3"));
    let range = owner
        .module()
        .function_instruction_range(function)
        .unwrap_or_else(|| panic!("{context} must retain the {function_name}/3 instruction range"));
    let matching_routes = owner.module().instructions[range]
        .iter()
        .filter(|instruction| {
            let dest = match (instruction, tail) {
                (Instruction::CallExtOnly { arity: 3, dest }, true)
                | (Instruction::CallExt { arity: 3, dest }, false) => dest,
                _ => return false,
            };
            owner
                .atom(dest.module)
                .is_some_and(|module| module.atom().as_str() == "erlang")
                && owner
                    .atom(dest.function)
                    .is_some_and(|function| function.atom().as_str() == "apply")
                && dest.bif_ref().is_none()
                && dest.process_bif_index().is_none()
        })
        .count();
    assert_eq!(
        matching_routes,
        1,
        "{context} {function_name}/3 must execute exactly one real {} erlang:apply/3 instruction",
        if tail { "tail" } else { "non-tail" }
    );
}

/// CallExt (non-tail): `run(X) -> d1b_callee:double(X) + 1.` -- the `+ 1` forces
/// a non-tail call (a return frame is pushed). 21 -> 43.
#[test]
fn call_ext_resolves_unloaded_callee() {
    #[cfg(feature = "term-heap-kernel-migration")]
    assert!(
        tokio::runtime::Handle::try_current().is_err(),
        "the selected autoload and normal-exit path is exercised without Tokio"
    );
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("callext");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_callext",
        "-module(d1b_callext).\n-export([run/1]).\nrun(X) -> d1b_callee:double(X) + 1.\n",
    );
    let callee = erly_symbols::Atom::from_utf8(b"d1b_callee").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_callext", 21);
    assert!(
        !sched.code_server().is_loaded(&callee),
        "callee preloaded?!"
    );
    let outcome = drive(&mut sched, &entry);
    assert!(
        sched.code_server().is_loaded(&callee),
        "callee must be loaded after the auto-load hook fired"
    );
    expect_int(outcome, 43, "CallExt");
    let _ = std::fs::remove_dir_all(&dir);
}

/// CallExtOnly (tail): `run(X) -> d1b_callee:double(X).` -- a direct tail call,
/// no return frame. 21 -> 42.
#[test]
fn call_ext_only_tail_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("calltail");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_calltail",
        "-module(d1b_calltail).\n-export([run/1]).\nrun(X) -> d1b_callee:double(X).\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_calltail", 21);
    expect_int(drive(&mut sched, &entry), 42, "CallExtOnly (tail)");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply` opcode (non-tail `erlang:apply/3`): `run(X) -> M = d1b_callee, M:F`
/// via apply/3, + 1 to force non-tail. The dynamic module operand routes
/// through the `apply` opcode rather than `CallExt`. 21 -> 43.
#[test]
fn apply_3_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply3");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_apply",
        "-module(d1b_apply).\n-export([run/1]).\n\
         run(X) -> erlang:apply(d1b_callee, double, [X]) + 1.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_apply", 21);
    expect_int(drive(&mut sched, &entry), 43, "apply/3");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `apply_last` (tail `erlang:apply/3`): the apply IS the function body, so the
/// compiler emits the tail `apply_last`. The auto-load must fire BEFORE the
/// Y-slot deallocate (else the re-run double-pops). 21 -> 42.
#[test]
fn apply_last_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("applylast");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_applylast",
        "-module(d1b_applylast).\n-export([run/1]).\n\
         run(X) -> erlang:apply(d1b_callee, double, [X]).\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_applylast", 21);
    expect_int(drive(&mut sched, &entry), 42, "apply_last");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The pinned stock `error_handler` loads an absent target, verifies its
/// export, then tail-calls `erlang:apply/3`. The caller snapshot deliberately
/// predates target activation, so the final dynamic dispatch must resolve the
/// CodeServer's newly current owner rather than loop or consult the snapshot.
#[test]
fn stock_error_handler_retry_applies_the_newly_current_target() {
    let otp = match dreamvm_test_toolchain::OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: mise OTP 29.0.5 is not installed");
            return;
        }
        Err(error) => panic!("the selected OTP installation is invalid: {error}"),
    };
    let erlc = otp.executable("erlc").expect("pinned OTP provides erlc");
    let kernel_ebin = otp
        .app_ebin("kernel")
        .expect("pinned OTP provides the kernel application");
    let dir = unique_tmpdir("stock-handler-dynamic-retry");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_stock_handler_retry",
        "-module(d1b_stock_handler_retry).\n-export([run/1]).\n\
         run(X) -> error_handler:undefined_function(d1b_callee, double, [X]).\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_code_server_marker",
        "-module(d1b_code_server_marker).\n-export([run/1]).\n\
         run(_) -> receive after infinity -> ok end.\n",
    );

    let (mut sched, entry) = setup_with_preloads(
        &dir,
        "d1b_stock_handler_retry",
        21,
        &[kernel_ebin.as_path()],
        &[
            (kernel_ebin.as_path(), "error_handler"),
            (dir.as_path(), "d1b_code_server_marker"),
        ],
    );
    let handler = erly_symbols::Atom::from_utf8(b"error_handler").expect("handler atom");
    let target = erly_symbols::Atom::from_utf8(b"d1b_callee").expect("target atom");
    let handler_owner = sched
        .code_server()
        .acquire_current_for_dispatch(&handler)
        .expect("pinned error_handler is current before the caller starts");
    assert!(
        handler_owner
            .module()
            .instructions
            .iter()
            .any(|instruction| {
                let Instruction::CallExtOnly { arity: 3, dest } = instruction else {
                    return false;
                };
                handler_owner
                    .atom(dest.module)
                    .is_some_and(|module| module.atom().as_str() == "erlang")
                    && handler_owner
                        .atom(dest.function)
                        .is_some_and(|function| function.atom().as_str() == "apply")
            }),
        "pinned error_handler must retain its tail erlang:apply/3 retry"
    );
    drop(handler_owner);
    let marker =
        erly_symbols::Atom::from_utf8(b"d1b_code_server_marker").expect("code-server marker atom");
    let marker_owner = sched
        .code_server()
        .acquire_current_for_dispatch(&marker)
        .expect("code-server marker is current");
    let run = sched.atom_table().intern("run").expect("marker run atom");
    let marker_entry = direct_entry(&sched, run, 0);
    let marker_pid = sched.spawn_activated_module(marker_owner, marker_entry, SpawnOpts::default());
    let code_server = sched
        .atom_table()
        .intern("code_server")
        .expect("code_server name atom");
    sched
        .register_name(code_server, marker_pid)
        .expect("register a distinct live code_server marker");
    assert!(
        !sched.code_server().is_loaded(&target),
        "target must be absent from the caller's initial snapshot"
    );

    expect_int(
        drive(&mut sched, &entry),
        42,
        "stock error_handler dynamic retry",
    );
    assert!(
        sched.code_server().is_loaded(&target),
        "stock error_handler must leave the loaded target current"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A missing dynamic export may enter only the exact current target owner's
/// exported `'$handle_undefined_function'/2`. This runs in both runtime
/// compositions so the selected exception/materialization path cannot regress
/// independently from the default term path.
#[test]
fn apply_3_loaded_missing_export_uses_current_target_handler() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply3-current-handler");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_apply_handler_target",
        "-module(d1b_apply_handler_target).\n\
         -export(['$handle_undefined_function'/2]).\n\
         '$handle_undefined_function'(missing, [X]) -> X + 10.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply_handler_caller",
        "-module(d1b_apply_handler_caller).\n-export([run/1]).\n\
         run(X) -> erlang:apply(d1b_apply_handler_target, missing, [X]).\n",
    );
    let target =
        erly_symbols::Atom::from_utf8(b"d1b_apply_handler_target").expect("target module atom");
    let (mut sched, entry) = setup(&dir, "d1b_apply_handler_caller", 61);
    assert!(
        !sched.code_server().is_loaded(&target),
        "target must begin absent so the retry installs its current owner"
    );
    expect_int(
        drive(&mut sched, &entry),
        71,
        "dynamic apply target handler",
    );
    assert!(
        sched.code_server().is_loaded(&target),
        "the target handler executes only after exact current activation"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An explicit `erlang:apply(Fun, Args)` over an already-current external-fun
/// module applies the same target `'$handle_undefined_function'/2` policy as a
/// direct external-fun call. Both instruction positions execute real BEAM:
/// the non-tail call resumes its arithmetic suffix, while the tail call
/// returns the handler value directly. Neither may signal autoload or replace
/// the exact current target generation.
#[test]
fn apply_2_loaded_missing_export_uses_current_target_handler_in_both_positions() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply2-current-handler");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_apply2_handler_target",
        "-module(d1b_apply2_handler_target).\n\
         -export(['$handle_undefined_function'/2]).\n\
         '$handle_undefined_function'(missing, [X]) -> X + 10.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply2_handler_call",
        "-module(d1b_apply2_handler_call).\n-export([run/1, invoke/2]).\n\
         -compile({no_inline, [invoke/2]}).\n\
         run(X) ->\n\
         \x20   Fun = fun d1b_apply2_handler_target:missing/1,\n\
         \x20   invoke(Fun, [X]).\n\
         invoke(Fun, Args) -> erlang:apply(Fun, Args) + 1.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply2_handler_tail",
        "-module(d1b_apply2_handler_tail).\n-export([run/1, invoke/2]).\n\
         -compile({no_inline, [invoke/2]}).\n\
         run(X) ->\n\
         \x20   Fun = fun d1b_apply2_handler_target:missing/1,\n\
         \x20   invoke(Fun, [X]).\n\
         invoke(Fun, Args) -> erlang:apply(Fun, Args).\n",
    );

    let target =
        erly_symbols::Atom::from_utf8(b"d1b_apply2_handler_target").expect("target module atom");
    for (caller, tail, expected) in [
        ("d1b_apply2_handler_call", false, 72),
        ("d1b_apply2_handler_tail", true, 71),
    ] {
        let (mut sched, entry) = setup_with_preloads(
            &dir,
            caller,
            61,
            &[],
            &[(&dir, "d1b_apply2_handler_target")],
        );
        let caller_atom = erly_symbols::Atom::from_utf8(caller.as_bytes()).unwrap();
        let caller_owner = sched
            .code_server()
            .acquire_current_for_dispatch(&caller_atom)
            .expect("apply/2 caller is current");
        assert_apply2_route(&caller_owner, tail, caller);
        drop(caller_owner);

        let current_before = sched
            .code_server()
            .acquire_current_for_dispatch(&target)
            .expect("apply/2 target is current before dispatch");
        let observed = drive_observing_waits(&mut sched, &entry);
        expect_int(observed.outcome, expected, "apply/2 current target handler");
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_eq!(
            observed.waiting_slots, 0,
            "a current missing export must not enter autoload"
        );
        let current_after = sched
            .code_server()
            .acquire_current_for_dispatch(&target)
            .expect("apply/2 target remains current after handler dispatch");
        assert!(
            std::sync::Arc::ptr_eq(&current_before, &current_after),
            "handler dispatch must retain the exact current target generation"
        );
        if let Some(otp) = run_pinned_otp_integer(
            &dir,
            &format!("code:ensure_loaded(d1b_apply2_handler_target), {caller}:run(61)"),
        ) {
            assert_eq!(otp, expected, "pinned OTP {caller} result changed");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A dynamic apply/2 whose external fun resolves to an ordinary stateless BIF
/// must resume at the same non-tail continuation after the selected resident
/// settlement. This is the sibling of the handler argument-list settlement:
/// both temporarily restore the original `Fun` and `Args` inputs before the
/// resident terminal advances the continuation.
#[test]
fn apply_2_external_stateless_bif_resumes_its_continuation() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply2-stateless");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_apply2_stateless",
        "-module(d1b_apply2_stateless).\n-export([run/1, invoke/2]).\n\
         -compile({no_inline, [invoke/2]}).\n\
         run(X) -> invoke(fun erlang:'+'/2, [X, 1]).\n\
         invoke(Fun, Args) ->\n\
         \x20   case erlang:apply(Fun, Args) of\n\
         \x20       62 -> 93;\n\
         \x20       _ -> 94\n\
         \x20   end.\n",
    );

    let (mut sched, entry) = setup(&dir, "d1b_apply2_stateless", 61);
    let caller = erly_symbols::Atom::from_utf8(b"d1b_apply2_stateless").unwrap();
    let caller_owner = sched
        .code_server()
        .acquire_current_for_dispatch(&caller)
        .expect("stateless apply/2 caller is current");
    assert_apply2_route(&caller_owner, false, "stateless invoke/2");
    drop(caller_owner);
    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(observed.outcome, 93, "apply/2 stateless BIF continuation");
    if let Some(otp) = run_pinned_otp_integer(&dir, "d1b_apply2_stateless:run(61)") {
        assert_eq!(otp, 93, "pinned OTP stateless apply/2 result changed");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(feature = "term-heap-kernel-migration")]
fn run_apply3_stateless_case(tail: bool) {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let kind = if tail { "tail" } else { "call" };
    let entry_function = if tail { "tail" } else { "invoke" };
    let module = format!("d1b_apply3_stateless_{kind}");
    let expected = if tail { 62 } else { 139 };
    let dir = unique_tmpdir(&format!("apply3-stateless-{kind}"));
    std::fs::create_dir_all(&dir).unwrap();
    let body = if tail {
        "run(X) -> tail(erlang, '+', [X, 1]).\n\
         tail(M, F, Args) -> erlang:apply(erlang, apply, [M, F, Args]).\n"
    } else {
        "run(X) -> invoke(erlang, '+', [X, 1]).\n\
         invoke(M, F, Args) ->\n\
         \x20   case erlang:apply(erlang, apply, [M, F, Args]) of\n\
         \x20       62 -> 139;\n\
         \x20       _ -> 140\n\
         \x20   end.\n"
    };
    compile(
        &erlc,
        &dir,
        &module,
        &format!(
            "-module({module}).\n-export([run/1, {entry_function}/3]).\n\
             -compile({{no_inline, [{entry_function}/3]}}).\n{body}"
        ),
    );

    let (mut sched, entry) = setup(&dir, &module, 61);
    let caller = erly_symbols::Atom::from_utf8(module.as_bytes()).unwrap();
    let caller_owner = sched
        .code_server()
        .acquire_current_for_dispatch(&caller)
        .expect("apply/3 stateless caller is current");
    assert_apply3_entry_route(&caller_owner, entry_function, tail, &module);
    drop(caller_owner);

    let (outcome, dispatches) = capture_dispatches(|| drive(&mut sched, &entry));
    expect_int(outcome, expected, "apply/3 stateless BIF continuation");
    let expected_site = if tail {
        "CallExtOnlyApply3"
    } else {
        "CallExtApply3"
    };
    assert!(
        dispatches.iter().any(|dispatch| {
            dispatch.site.as_deref() == Some(expected_site)
                && dispatch.module.as_deref() == Some("erlang")
                && dispatch.function.as_deref() == Some("+")
                && dispatch.arity == Some(2)
                && dispatch.outcome.as_deref() == Some("bif")
        }),
        "apply/3 must dispatch the real selected stateless target: {dispatches:?}"
    );
    if let Some(otp) = run_pinned_otp_integer(&dir, &format!("{module}:run(61)")) {
        assert_eq!(otp, expected, "pinned OTP {module} result changed");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A non-tail dynamic call into the real `erlang:apply/3` export restores its
/// `{Module, Function, Args}` inputs while the selected stateless target is
/// settled, then advances the ordinary continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn apply_3_external_stateless_bif_resumes_its_non_tail_continuation() {
    run_apply3_stateless_case(false);
}

/// A tail dynamic call into the real `erlang:apply/3` export preserves the
/// same replay inputs and arms the deferred tail return after settlement.
#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn apply_3_external_stateless_bif_resumes_its_tail_continuation() {
    run_apply3_stateless_case(true);
}

/// A pending old-generation callable reached through
/// `apply/3 -> apply/3 -> apply/2 -> LocalFun` parks with the inner
/// direct-call X0 sidecar armed. The outer target has arity three, so it
/// overwrites all three original Apply3 registers before the wait. Every
/// dynamic apply intercept then rebases the same sidecar before restoring its
/// own outer inputs. Aborting the purge must therefore replay the exact
/// compound Apply3 input rather than letting slot entry replace its module
/// register with the inner closure argument.
#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn nested_apply_3_callable_purge_restores_all_outer_inputs() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply3-callable-purge");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_apply3_purge_source",
        "-module(d1b_apply3_purge_source).\n-export([make/0]).\n\
         make() -> fun local/1.\n\
         local(X) -> X + 1.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply3_purge_caller",
        "-module(d1b_apply3_purge_caller).\n-export([run/1, invoke/3]).\n\
         -compile({no_inline, [invoke/3]}).\n\
         run(F) -> invoke(erlang, apply, [erlang, apply, [F, [41]]]).\n\
         invoke(M, F, Args) -> erlang:apply(erlang, apply, [M, F, Args]).\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), fixture_bif_table());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    let old = activate_disk_module(&mut sched, &dir, "d1b_apply3_purge_source");
    let make = sched.atom_table().intern("make").expect("intern make");
    let maker = sched.spawn_activated_module(
        old,
        EntryPoint {
            function: make,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let local_fun = match drive(&mut sched, &maker) {
        Outcome::Exited(value) => value,
        Outcome::Raised(error) => panic!("local-fun producer raised: {error}"),
        Outcome::DriveFailed(detail) => panic!("local-fun producer did not finish: {detail}"),
    };

    compile(
        &erlc,
        &dir,
        "d1b_apply3_purge_source",
        "-module(d1b_apply3_purge_source).\n-export([make/0]).\n\
         make() -> fun local/1.\n\
         local(X) -> X + 100.\n",
    );
    let _current = activate_disk_module(&mut sched, &dir, "d1b_apply3_purge_source");
    let source = erly_symbols::Atom::from_utf8(b"d1b_apply3_purge_source").unwrap();
    let token = match sched.code_server().prepare_old_callable_purge(&source) {
        dreamvm_code_server::PrepareCallablePurge::Prepared(token) => token,
        other => panic!("prepare exact nested-apply callable purge: {other:?}"),
    };

    let caller = activate_disk_module(&mut sched, &dir, "d1b_apply3_purge_caller");
    assert_apply3_entry_route(&caller, "invoke", true, "nested callable-purge caller");
    let run = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        caller,
        EntryPoint {
            function: run,
            args: vec![local_fun],
        },
        SpawnOpts::default(),
    );

    let mut parked = false;
    for _ in 0..16 {
        match sched.run_one() {
            RunResult::Waiting(pid) if pid == entry => {
                parked = true;
                break;
            }
            RunResult::ResidentActionWait(_) | RunResult::Drained => sched.park_for_io_public(10),
            RunResult::Exception(pid, error) if pid == entry => {
                panic!("nested apply raised before callable purge resolved: {error:?}")
            }
            RunResult::Exited(pid, _, value) if pid == entry => {
                panic!("nested apply bypassed callable purge wait and returned {value:?}")
            }
            other => panic!("unexpected nested apply pre-purge outcome: {other:?}"),
        }
    }
    assert!(
        parked,
        "nested apply must park on the exact old-generation purge"
    );

    let process_info_fixture =
        dreamvm_test_fixtures::fixture_path("process_info_selected_transport");
    let process_info_dir = process_info_fixture
        .parent()
        .expect("committed process-info fixture has one parent directory");
    let process_info = activate_disk_module(
        &mut sched,
        process_info_dir,
        "process_info_selected_transport",
    );
    let gc_requester = sched
        .atom_table()
        .intern("gc_requester")
        .expect("intern committed GC requester");
    let gc_entry = sched
        .prepare_selected_direct_entry(gc_requester, &[erly_etf::Term::Pid(entry.to_erly())])
        .expect("prepare the committed GC requester argument");
    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    let collector = sched.spawn_activated_module(
        process_info,
        gc_entry,
        SpawnOpts {
            priority: Some(ProcessPriority::High),
            min_heap_size: Some(100_000),
            ..SpawnOpts::default()
        },
    );
    expect_atom(
        drive(&mut sched, &collector),
        "ok",
        "parked nested-apply major collection",
    );
    assert_eq!(
        sched.vm_registries().gc_accounting.totals().0,
        collections_before + 1,
        "the real system task collects the parked apply caller exactly once",
    );
    assert_eq!(
        sched.test_with_resident(&entry, |process| {
            (process.status.clone(), process.pending_trap.is_some())
        }),
        Some((ProcessStatus::TrapWaiting, true)),
        "the outer Apply3 inputs and callable wait remain parked after collection",
    );

    sched
        .code_server()
        .abort_old_callable_purge(token)
        .expect("abort the exact nested-apply callable purge");
    expect_int(
        drive(&mut sched, &entry),
        42,
        "nested apply callable-purge replay",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A process-specific `undefined_function/3` owns an apply/2 external-export
/// miss before the stock target hook. The target is already current, so the
/// result and zero-wait observation distinguish handler precedence from an
/// autoload retry or target-hook fallback.
#[test]
fn apply_2_loaded_missing_export_prefers_the_custom_process_handler() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply2-custom-handler");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_apply2_custom_target",
        "-module(d1b_apply2_custom_target).\n\
         -export(['$handle_undefined_function'/2]).\n\
         '$handle_undefined_function'(missing, [X]) -> X + 10.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply2_custom_handler",
        "-module(d1b_apply2_custom_handler).\n-export([undefined_function/3]).\n\
         undefined_function(d1b_apply2_custom_target, missing, [X]) -> X + 20.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply2_custom_caller",
        "-module(d1b_apply2_custom_caller).\n-export([run/1, invoke/2]).\n\
         -compile({no_inline, [invoke/2]}).\n\
         run(X) ->\n\
         \x20   Fun = fun d1b_apply2_custom_target:missing/1,\n\
         \x20   invoke(Fun, [X]).\n\
         invoke(Fun, Args) -> erlang:apply(Fun, Args) + 1.\n",
    );

    let (mut sched, entry) = setup_with_preloads(
        &dir,
        "d1b_apply2_custom_caller",
        61,
        &[],
        &[
            (&dir, "d1b_apply2_custom_target"),
            (&dir, "d1b_apply2_custom_handler"),
        ],
    );
    let caller = erly_symbols::Atom::from_utf8(b"d1b_apply2_custom_caller").unwrap();
    let caller_owner = sched
        .code_server()
        .acquire_current_for_dispatch(&caller)
        .expect("custom-handler apply/2 caller is current");
    assert_apply2_route(&caller_owner, false, "custom-handler invoke/2");
    drop(caller_owner);
    configure_error_handler(&mut sched, &entry, "d1b_apply2_custom_handler");
    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(observed.outcome, 82, "apply/2 custom handler precedence");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert_eq!(
        observed.waiting_slots, 0,
        "a current target under a custom handler must not enter autoload"
    );
    if let Some(otp) = run_pinned_otp_integer(
        &dir,
        "code:ensure_loaded(d1b_apply2_custom_caller), \
         code:ensure_loaded(d1b_apply2_custom_target), \
         code:ensure_loaded(d1b_apply2_custom_handler), \
         process_flag(error_handler, d1b_apply2_custom_handler), \
         d1b_apply2_custom_caller:run(61)",
    ) {
        assert_eq!(otp, 82, "pinned OTP custom-handler result changed");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A configured custom handler without an exported `undefined_function/3` is
/// terminal for a tail apply/2 miss. The target's stock hook must not run, the
/// exact target MFA stays at the top of the stack, the tail helper is absent,
/// and the outer catcher remains.
#[test]
fn apply_2_tail_custom_missing_is_exact_undef_without_helper_frame() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply2-custom-missing");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_apply2_missing_target",
        "-module(d1b_apply2_missing_target).\n\
         -export(['$handle_undefined_function'/2]).\n\
         '$handle_undefined_function'(_, _) -> erlang:error(stock_hook_ran).\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply2_missing_handler",
        "-module(d1b_apply2_missing_handler).\n-export([marker/0]).\n\
         marker() -> ok.\n\
         undefined_function(_, _, _) -> erlang:error(custom_handler_ran).\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply2_missing_caller",
        "-module(d1b_apply2_missing_caller).\n-export([run/1, invoke/2]).\n\
         -compile({no_inline, [invoke/2]}).\n\
         run(X) ->\n\
         \x20   Fun = fun d1b_apply2_missing_target:missing/1,\n\
         \x20   try invoke(Fun, [X]) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{d1b_apply2_missing_target, missing, [61], _},\n\
         \x20                {?MODULE, run, _, _} | _] -> 89;\n\
         \x20               _ -> erlang:error({bad_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         invoke(Fun, X) -> erlang:apply(Fun, X).\n",
    );

    let (mut sched, entry) = setup_with_preloads(
        &dir,
        "d1b_apply2_missing_caller",
        61,
        &[],
        &[
            (&dir, "d1b_apply2_missing_target"),
            (&dir, "d1b_apply2_missing_handler"),
        ],
    );
    let caller = erly_symbols::Atom::from_utf8(b"d1b_apply2_missing_caller").unwrap();
    let caller_owner = sched
        .code_server()
        .acquire_current_for_dispatch(&caller)
        .expect("tail apply/2 caller is current");
    assert_apply2_route(&caller_owner, true, "custom-missing invoke/2");
    drop(caller_owner);
    configure_error_handler(&mut sched, &entry, "d1b_apply2_missing_handler");
    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(
        observed.outcome,
        89,
        "tail apply/2 custom-missing exact undef",
    );
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert_eq!(
        observed.waiting_slots, 0,
        "custom-missing apply/2 must not enter stock autoload"
    );
    if let Some(otp) = run_pinned_otp_integer(
        &dir,
        "code:ensure_loaded(d1b_apply2_missing_caller), \
         code:ensure_loaded(d1b_apply2_missing_target), \
         code:ensure_loaded(d1b_apply2_missing_handler), \
         process_flag(error_handler, d1b_apply2_missing_handler), \
         d1b_apply2_missing_caller:run(61)",
    ) {
        assert_eq!(otp, 89, "pinned OTP tail-frame result changed");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A closure whose body cross-module-calls the unloaded callee. The scheduler
/// must preserve the callback and its arguments while the callee is loaded,
/// then resume the same callback. 21 -> 42.
#[test]
fn apply_fun_closure_body_resolves_unloaded_callee() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("applyfun");
    std::fs::create_dir_all(&dir).unwrap();
    write_callee(&erlc, &dir);
    // lists:map(F, [X]) runs F(X) via apply_fun; F's body first-calls the
    // unloaded d1b_callee and returns the result to run/1.
    compile(
        &erlc,
        &dir,
        "d1b_applyfun",
        "-module(d1b_applyfun).\n-export([run/1]).\n\
         run(X) ->\n\
         \x20   F = fun(N) -> d1b_callee:double(N) end,\n\
         \x20   [R] = lists:map(F, [X]),\n\
         \x20   R.\n",
    );
    let callee = erly_symbols::Atom::from_utf8(b"d1b_callee").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_applyfun", 21);
    assert!(
        !sched.code_server().is_loaded(&callee),
        "callee preloaded?!"
    );
    expect_int(drive(&mut sched, &entry), 42, "apply_fun closure body");
    assert!(
        sched.code_server().is_loaded(&callee),
        "callee must be loaded after the apply_fun auto-load"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An unresolved external fun enters the process's custom
/// `undefined_function/3` before the stock handler can load a target that is
/// available on the code path. The target's absence from the CodeServer after
/// the call is the durable no-autoload oracle.
#[test]
fn custom_error_handler_wins_before_target_autoload() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("custom-handler-before-autoload");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_custom_before_autoload",
        "-module(d1b_custom_before_autoload).\n-export([undefined_function/3]).\n\
         undefined_function(d1b_handler_target, available, [_]) -> 100.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_handler_target",
        "-module(d1b_handler_target).\n\
         -export([available/1, '$handle_undefined_function'/2]).\n\
         available(X) -> X * 2.\n\
         '$handle_undefined_function'(_, _) -> 200.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_custom_before_autoload_caller",
        "-module(d1b_custom_before_autoload_caller).\n\
         -export([run/1, invoke/2]).\n\
         -compile({no_inline, [invoke/2]}).\n\
         run(X) -> invoke(fun d1b_handler_target:available/1, X) + 1.\n\
         invoke(Fun, X) -> Fun(X).\n",
    );

    let target = erly_symbols::Atom::from_utf8(b"d1b_handler_target").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_custom_before_autoload_caller", 7);
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_custom_before_autoload");
    configure_error_handler(&mut sched, &entry, "d1b_custom_before_autoload");
    assert!(
        !sched.code_server().is_loaded(&target),
        "the available target must begin unloaded"
    );

    #[cfg(feature = "term-heap-kernel-migration")]
    let (outcome, dispatches) = capture_dispatches(|| drive(&mut sched, &entry));
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let outcome = drive(&mut sched, &entry);
    expect_int(outcome, 101, "custom handler before target autoload");
    assert!(
        !sched.code_server().is_loaded(&target),
        "a custom handler must prevent the stock handler from loading the target"
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    assert!(
        !dispatches.iter().any(|dispatch| {
            dispatch.module.as_deref() == Some("d1b_handler_target")
                && dispatch.outcome.as_deref() == Some("autoload")
        }),
        "selected dispatch must emit no target autoload after choosing a custom handler: \
         {dispatches:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A configured custom module without an exported `undefined_function/3` is
/// the terminal handler miss. A private callback is not callable. The miss
/// neither autoloads the target nor falls through to the target's
/// stock-handler-only `'$handle_undefined_function'/2` export.
#[test]
fn missing_custom_error_handler_export_is_exact_undef_without_autoload() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("missing-custom-handler-export");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_missing_custom_handler",
        "-module(d1b_missing_custom_handler).\n-export([marker/1]).\n\
         marker(invoke) -> undefined_function(d1b_handler_target, missing, [0]);\n\
         marker(_) -> ok.\n\
         undefined_function(_, _, _) -> 201.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_handler_target",
        "-module(d1b_handler_target).\n\
         -export([available/1, '$handle_undefined_function'/2]).\n\
         available(X) -> X * 2.\n\
         '$handle_undefined_function'(_, _) -> 200.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_missing_custom_handler_caller",
        "-module(d1b_missing_custom_handler_caller).\n\
         -export([run/1, invoke/2]).\n\
         -compile({no_inline, [invoke/2]}).\n\
         run(X) ->\n\
         \x20   try invoke(fun d1b_handler_target:missing/1, X) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{d1b_handler_target, missing, [X], _} | _] -> 109;\n\
         \x20               _ -> erlang:error({unexpected_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         invoke(Fun, X) -> Fun(X).\n",
    );

    let target = erly_symbols::Atom::from_utf8(b"d1b_handler_target").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_missing_custom_handler_caller", 7);
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_missing_custom_handler");
    let target_owner = activate_disk_module(&mut sched, &dir, "d1b_handler_target");
    let target_hook = erly_symbols::Atom::from_utf8(b"$handle_undefined_function").unwrap();
    assert!(
        target_owner
            .module()
            .resolve_exported_function(&target_hook, 2)
            .is_some(),
        "the loaded target must expose the stock-handler-only fallback"
    );
    configure_error_handler(&mut sched, &entry, "d1b_missing_custom_handler");
    assert!(
        sched.code_server().is_loaded(&target),
        "the target-module handler fixture must begin loaded"
    );

    #[cfg(feature = "term-heap-kernel-migration")]
    let (outcome, dispatches) = capture_dispatches(|| drive(&mut sched, &entry));
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let outcome = drive(&mut sched, &entry);
    expect_int(
        outcome,
        109,
        "missing custom handler export exact MFA undef",
    );
    assert!(
        sched.code_server().is_loaded(&target),
        "a missing custom callback must retain the same loaded target"
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    assert!(
        !dispatches.iter().any(|dispatch| {
            dispatch.module.as_deref() == Some("d1b_handler_target")
                && dispatch.outcome.as_deref() == Some("autoload")
        }),
        "selected dispatch must emit no target autoload after a terminal custom miss: \
         {dispatches:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The default native `lists:sort/2` callback trampoline consumes the same
/// custom-handler disposition as direct CallFun dispatch. A callable custom
/// handler becomes the preemptible callback body without loading the target.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn native_higher_order_callback_dispatches_callable_custom_handler() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("native-ho-custom-handler");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_native_ho_handler",
        "-module(d1b_native_ho_handler).\n-export([undefined_function/3]).\n\
         undefined_function(d1b_native_ho_target, order, [A, B]) -> A =< B.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_native_ho_target",
        "-module(d1b_native_ho_target).\n-export([order/2]).\n\
         order(_, _) -> erlang:error(unexpected_target_call).\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_native_ho_caller",
        "-module(d1b_native_ho_caller).\n-export([run/1]).\n\
         run(_) ->\n\
         \x20   case lists:sort(fun d1b_native_ho_target:order/2, [2, 1]) of\n\
         \x20       [1, 2] -> 113;\n\
         \x20       Other -> erlang:error({bad_native_ho_result, Other})\n\
         \x20   end.\n",
    );

    let target = erly_symbols::Atom::from_utf8(b"d1b_native_ho_target").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_native_ho_caller", 0);
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_native_ho_handler");
    configure_error_handler(&mut sched, &entry, "d1b_native_ho_handler");
    assert!(!sched.code_server().is_loaded(&target));
    expect_int(
        drive(&mut sched, &entry),
        113,
        "native higher-order custom handler callback",
    );
    assert!(
        !sched.code_server().is_loaded(&target),
        "native higher-order custom dispatch must not load the target"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A private `undefined_function/3` cannot become a native higher-order
/// callback. The exact target MFA raises before either stock target handling
/// or the following external-fun autoload slice can run.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn native_higher_order_private_custom_handler_is_exact_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("native-ho-private-handler");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_native_ho_private_handler",
        "-module(d1b_native_ho_private_handler).\n-export([marker/1]).\n\
         marker(invoke) -> undefined_function(d1b_native_ho_target, missing, [2, 1]);\n\
         marker(_) -> ok.\n\
         undefined_function(_, _, _) -> false.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_native_ho_target",
        "-module(d1b_native_ho_target).\n\
         -export(['$handle_undefined_function'/2]).\n\
         '$handle_undefined_function'(_, _) -> true.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_native_ho_private_caller",
        "-module(d1b_native_ho_private_caller).\n-export([run/1]).\n\
         run(_) ->\n\
         \x20   try lists:sort(fun d1b_native_ho_target:missing/2, [2, 1]) of\n\
         \x20       Value -> erlang:error({unexpected_native_ho_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{d1b_native_ho_target, missing, [2, 1], _} | _] -> 127;\n\
         \x20               _ -> erlang:error({bad_native_ho_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n",
    );

    let target = erly_symbols::Atom::from_utf8(b"d1b_native_ho_target").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_native_ho_private_caller", 0);
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_native_ho_private_handler");
    let _target = activate_disk_module(&mut sched, &dir, "d1b_native_ho_target");
    configure_error_handler(&mut sched, &entry, "d1b_native_ho_private_handler");
    assert!(sched.code_server().is_loaded(&target));
    expect_int(
        drive(&mut sched, &entry),
        127,
        "native higher-order private custom handler",
    );
    assert!(sched.code_server().is_loaded(&target));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An external comparator supplied to `lists:sort/2` must park while its
/// module is loaded, then resume the exact callback once. The fixture callback
/// transcript makes callback replay, substitution, and argument
/// reversal observable without pretending to emulate process-local dictionary
/// state.
#[test]
fn external_fun_comparator_autoload_parks_then_resumes_once() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("external-order");
    std::fs::create_dir_all(&dir).unwrap();
    EXTERNAL_COMPARATOR_TRANSCRIPT
        .lock()
        .expect("external comparator transcript lock")
        .clear();
    write_external_comparator(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_external_sort",
        "-module(d1b_external_sort).\n-export([run/1]).\n\
         run(_) ->\n\
         \x20   case lists:sort(fun d1b_external_order:order/2, [2, 1]) of\n\
         \x20       [1, 2] -> 73;\n\
         \x20       Other -> erlang:error({bad_sorted_result, Other})\n\
         \x20   end.\n",
    );
    let comparator = erly_symbols::Atom::from_utf8(b"d1b_external_order").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_external_sort", 0);
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert!(
        sched
            .test_with_resident_mut_preserving_membership(&entry, |process| {
                process.flags.trace_flags |= dreamvm_trace::flags::TRACE_CALLS;
            })
            .is_some(),
        "the trace-enabled comparator caller remains resident"
    );
    assert!(
        !sched.code_server().is_loaded(&comparator),
        "external comparator must begin unloaded"
    );

    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(
        observed.outcome,
        73,
        "external comparator auto-load transcript",
    );
    assert!(
        observed.waiting_slots > 0,
        "external comparator auto-load must visibly park the caller"
    );
    assert!(
        sched.code_server().is_loaded(&comparator),
        "external comparator must be loaded before the callback resumes"
    );
    assert_eq!(
        *EXTERNAL_COMPARATOR_TRANSCRIPT
            .lock()
            .expect("external comparator transcript lock"),
        [(2, 1)],
        "the exact callback must run once with its original argument order"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A tail higher-order call can finish one callback before a later callback
/// needs the shared autoload flight. The completed callback must not replay,
/// and the failed later callback must retain the original tail position.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn later_tail_callback_autoloads_without_replay_or_raise_site_frame() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("later-tail-external-autoload");
    std::fs::create_dir_all(&dir).unwrap();
    LATER_ITERATION_TRANSCRIPT
        .lock()
        .expect("later-iteration transcript lock")
        .clear();
    compile(
        &erlc,
        &dir,
        "d1b_later_tail_caller",
        "-module(d1b_later_tail_caller).\n-export([run/1, tail_filter/0]).\n\
         -compile({no_inline, [tail_filter/0]}).\n\
         run(_) -> catch_tail().\n\
         catch_tail() ->\n\
         \x20   try tail_filter() of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{d1b_later_absent, accept, [aes_128_gcm], _} | Rest] ->\n\
         \x20                   case has_frame(tail_filter, Rest) of\n\
         \x20                       false -> 137;\n\
         \x20                       Shape -> erlang:error({bad_tail_stack, Shape, Stack})\n\
         \x20                   end;\n\
         \x20               _ -> erlang:error({bad_later_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         tail_filter() ->\n\
         \x20   First = fun(Value) ->\n\
         \x20       d1b_autoload_probe:record_later_iteration(Value)\n\
         \x20   end,\n\
         \x20   Suite = #{key_exchange => dhe_rsa, cipher => aes_128_gcm,\n\
         \x20             mac => aead, prf => sha256},\n\
         \x20   ssl:filter_cipher_suites(\n\
         \x20       [Suite],\n\
         \x20       [{key_exchange, First},\n\
         \x20        {cipher, fun d1b_later_absent:accept/1}]).\n\
         has_frame(_, []) -> false;\n\
         has_frame(Name, [{?MODULE, Name, _, _} | _]) -> true;\n\
         has_frame(Name, [_ | Rest]) -> has_frame(Name, Rest).\n",
    );
    let absent = erly_symbols::Atom::from_utf8(b"d1b_later_absent").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_later_tail_caller", 0);
    assert!(!sched.code_server().is_loaded(&absent));

    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(
        observed.outcome,
        137,
        "later tail callback exact autoload terminal",
    );
    assert!(
        observed.waiting_slots > 0,
        "the later absent callback must visibly join the autoload flight"
    );
    assert_eq!(
        *LATER_ITERATION_TRANSCRIPT
            .lock()
            .expect("later-iteration transcript lock"),
        ["dhe_rsa"],
        "the completed first callback must not replay around the later wait"
    );
    assert!(!sched.code_server().is_loaded(&absent));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A missing external comparator owner attempts auto-load, then raises the
/// catchable external-MFA `undef` terminal with the original callback
/// arguments. The failed load must visibly park instead of spinning inline.
#[test]
fn absent_external_comparator_raises_exact_mfa_undef_after_waiting() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("absent-external-order");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_absent_external_sort",
        "-module(d1b_absent_external_sort).\n-export([run/1]).\n\
         run(_) ->\n\
         \x20   try lists:sort(fun d1b_absent_order:order/2, [2, 1]) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{d1b_absent_order, order, [2, 1], _} | _] -> 79;\n\
         \x20               _ -> erlang:error({unexpected_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n",
    );
    let comparator = erly_symbols::Atom::from_utf8(b"d1b_absent_order").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_absent_external_sort", 0);

    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(observed.outcome, 79, "absent external comparator MFA undef");
    assert!(
        observed.waiting_slots > 0,
        "the failed external comparator load must visibly park the caller"
    );
    assert!(
        !sched.code_server().is_loaded(&comparator),
        "an absent comparator must remain unloaded"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A loaded external-fun owner with a missing export raises the exact MFA
/// `undef` without replacing the already-current executable generation.
#[test]
fn loaded_external_comparator_missing_export_raises_undef_without_reloading() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("missing-external-export");
    std::fs::create_dir_all(&dir).unwrap();
    write_external_comparator(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_missing_external_export",
        "-module(d1b_missing_external_export).\n-export([run/1, invoke/1]).\n\
         -compile({no_inline, [invoke/1]}).\n\
         run(_) ->\n\
         \x20   try invoke(fun d1b_external_order:missing/2) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{d1b_external_order, missing, [2, 1], _} | _] -> 83;\n\
         \x20               _ -> erlang:error({unexpected_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         invoke(Fun) -> Fun(2, 1).\n",
    );
    let comparator = erly_symbols::Atom::from_utf8(b"d1b_external_order").unwrap();
    let missing = erly_symbols::Atom::from_utf8(b"missing").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_missing_external_export", 0);
    let owner = activate_disk_module(&mut sched, &dir, "d1b_external_order");
    let current_before = sched
        .code_server()
        .acquire_current_for_dispatch(&comparator)
        .expect("missing-export case requires a loaded comparator owner");
    assert!(
        std::sync::Arc::ptr_eq(&owner, &current_before),
        "the installed comparator is the exact current generation"
    );
    assert!(
        current_before
            .module()
            .resolve_exported_function(&missing, 2)
            .is_none(),
        "the exact current generation must lack the requested export"
    );

    #[cfg(feature = "term-heap-kernel-migration")]
    let (observed, dispatches) = capture_dispatches(|| drive_observing_waits(&mut sched, &entry));
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(
        observed.outcome,
        83,
        "loaded external comparator missing-export MFA undef",
    );
    let current_after = sched
        .code_server()
        .acquire_current_for_dispatch(&comparator)
        .expect("the loaded comparator owner remains current after exact MFA undef");
    assert!(
        std::sync::Arc::ptr_eq(&current_before, &current_after),
        "a missing export must not replace or reload the current owner"
    );
    assert!(
        current_after
            .module()
            .resolve_exported_function(&missing, 2)
            .is_none(),
        "the exact current owner must still lack the requested export"
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    let target_dispatches = dispatches.iter().filter(|dispatch| {
        dispatch.module.as_deref() == Some("d1b_external_order")
            && dispatch.function.as_deref() == Some("missing")
            && dispatch.arity == Some(2)
    });
    #[cfg(feature = "term-heap-kernel-migration")]
    let (undef, autoload) = target_dispatches.fold((0, 0), |(undef, autoload), dispatch| {
        assert!(
            dispatch
                .site
                .as_deref()
                .is_some_and(|site| site.starts_with("CallFun")),
            "the target outcome must come from selected CallFun dispatch: {dispatch:?}"
        );
        match dispatch.outcome.as_deref() {
            Some("undef") => (undef + 1, autoload),
            Some("autoload") => (undef, autoload + 1),
            _ => (undef, autoload),
        }
    });
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        assert_eq!(undef, 1, "the loaded missing export emits one exact undef");
        assert_eq!(
            autoload, 0,
            "the loaded missing export must not signal another auto-load"
        );
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    assert_eq!(
        observed.waiting_slots, 0,
        "a current owner with a missing export must not enter autoload"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A process configured with a custom error handler preserves the tail
/// position of an external fun miss. The default fixture configures it through
/// `process_flag(error_handler, Module)`. Selected evidence instead uses the
/// pre-existing membership-preserving `ProcessFlags` test projection to set
/// `error_handler`; it does not claim that the selected `process_flag/2` BIF
/// executed. The handler frame is visible, while the `tail/1` helper is absent
/// and the outer catcher remains.
#[test]
fn external_fun_tail_miss_preserves_custom_error_handler_tail_position() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("tail-custom-error-handler");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_tail_custom_handler",
        "-module(d1b_tail_custom_handler).\n-export([undefined_function/3]).\n\
         undefined_function(Module, Function, Arguments) ->\n\
         \x20   Marker = {custom_handler, Module, Function, Arguments},\n\
         \x20   case Marker of {never, _, _, _} -> ok end.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_tail_absent",
        "-module(d1b_tail_absent).\n-export([other/0]).\nother() -> ok.\n",
    );
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let caller_source = "-module(d1b_tail_custom_caller).\n-export([run/1, tail/1]).\n\
         -compile({no_inline, [tail/1]}).\n\
         run(_) ->\n\
         \x20   process_flag(error_handler, d1b_tail_custom_handler),\n\
         \x20   catch_tail(fun d1b_tail_absent:missing/1).\n\
         catch_tail(Fun) ->\n\
         \x20   try tail(Fun) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:{case_clause,{custom_handler, d1b_tail_absent, missing, [41]}}:Stack ->\n\
         \x20           case {top_is_handler(Stack), has_frame(tail, Stack),\n\
         \x20                 has_frame(catch_tail, Stack)} of\n\
         \x20               {true, false, true} -> 97;\n\
         \x20               Shape -> erlang:error({bad_custom_tail_stack, Shape, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         tail(Fun) -> Fun(41).\n\
         top_is_handler([{d1b_tail_custom_handler, undefined_function, _, _} | _]) -> true;\n\
         top_is_handler(_) -> false.\n\
         has_frame(_, []) -> false;\n\
         has_frame(Name, [{?MODULE, Name, _, _} | _]) -> true;\n\
         has_frame(Name, [_ | Rest]) -> has_frame(Name, Rest).\n";
    #[cfg(feature = "term-heap-kernel-migration")]
    let caller_source = "-module(d1b_tail_custom_caller).\n-export([run/1, tail/1]).\n\
         -compile({no_inline, [tail/1]}).\n\
         run(_) -> catch_tail(fun d1b_tail_absent:missing/1).\n\
         catch_tail(Fun) ->\n\
         \x20   try tail(Fun) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:{case_clause,{custom_handler, d1b_tail_absent, missing, [41]}}:Stack ->\n\
         \x20           case {top_is_handler(Stack), has_frame(tail, Stack),\n\
         \x20                 has_frame(catch_tail, Stack)} of\n\
         \x20               {true, false, true} -> 97;\n\
         \x20               Shape -> erlang:error({bad_custom_tail_stack, Shape, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         tail(Fun) -> Fun(41).\n\
         top_is_handler([{d1b_tail_custom_handler, undefined_function, _, _} | _]) -> true;\n\
         top_is_handler(_) -> false.\n\
         has_frame(_, []) -> false;\n\
         has_frame(Name, [{?MODULE, Name, _, _} | _]) -> true;\n\
         has_frame(Name, [_ | Rest]) -> has_frame(Name, Rest).\n";
    compile(&erlc, &dir, "d1b_tail_custom_caller", caller_source);

    let (mut sched, entry) = setup(&dir, "d1b_tail_custom_caller", 0);
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_tail_custom_handler");
    let _target = activate_disk_module(&mut sched, &dir, "d1b_tail_absent");
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let handler = sched
            .atom_table()
            .intern("d1b_tail_custom_handler")
            .expect("intern custom error handler");
        assert!(
            sched
                .test_with_resident_mut_preserving_membership(&entry, |process| {
                    process.flags.error_handler = Some(handler);
                })
                .is_some(),
            "the selected fixture entry remains resident"
        );
    }
    expect_int(
        drive(&mut sched, &entry),
        97,
        "custom external-fun error handler tail position",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A missing custom callback is itself terminal in tail position. The exact
/// target MFA is the top frame, the discarded tail helper stays absent, and
/// neither stock autoload nor the loaded target's fallback hook may run.
#[test]
fn external_fun_tail_custom_missing_is_exact_undef_without_raise_site() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("tail-custom-missing");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_tail_missing_handler",
        "-module(d1b_tail_missing_handler).\n-export([marker/1]).\n\
         marker(invoke) -> undefined_function(d1b_tail_missing_target, missing, [47]);\n\
         marker(_) -> ok.\n\
         undefined_function(_, _, _) -> 211.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_tail_missing_target",
        "-module(d1b_tail_missing_target).\n\
         -export(['$handle_undefined_function'/2]).\n\
         '$handle_undefined_function'(_, _) -> 223.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_tail_missing_caller",
        "-module(d1b_tail_missing_caller).\n-export([run/1, tail/1]).\n\
         -compile({no_inline, [tail/1]}).\n\
         run(_) -> catch_tail(fun d1b_tail_missing_target:missing/1).\n\
         catch_tail(Fun) ->\n\
         \x20   try tail(Fun) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{d1b_tail_missing_target, missing, [47], _} | Rest] ->\n\
         \x20                   case {has_frame(tail, Rest), has_frame(catch_tail, Rest)} of\n\
         \x20                       {false, true} -> 131;\n\
         \x20                       Shape -> erlang:error({bad_missing_tail_stack, Shape, Stack})\n\
         \x20                   end;\n\
         \x20               _ -> erlang:error({bad_missing_tail_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         tail(Fun) -> Fun(47).\n\
         has_frame(_, []) -> false;\n\
         has_frame(Name, [{?MODULE, Name, _, _} | _]) -> true;\n\
         has_frame(Name, [_ | Rest]) -> has_frame(Name, Rest).\n",
    );

    let target = erly_symbols::Atom::from_utf8(b"d1b_tail_missing_target").unwrap();
    let (mut sched, entry) = setup(&dir, "d1b_tail_missing_caller", 0);
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_tail_missing_handler");
    let _target = activate_disk_module(&mut sched, &dir, "d1b_tail_missing_target");
    configure_error_handler(&mut sched, &entry, "d1b_tail_missing_handler");
    assert!(sched.code_server().is_loaded(&target));
    #[cfg(feature = "term-heap-kernel-migration")]
    let (outcome, dispatches) = capture_dispatches(|| drive(&mut sched, &entry));
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let outcome = drive(&mut sched, &entry);
    expect_int(outcome, 131, "tail custom-missing exact target undef");
    #[cfg(feature = "term-heap-kernel-migration")]
    assert!(
        !dispatches.iter().any(|dispatch| {
            dispatch.module.as_deref() == Some("d1b_tail_missing_target")
                && dispatch.outcome.as_deref() == Some("autoload")
        }),
        "tail CustomMissing must not enter stock target autoload: {dispatches:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A loaded target's `$handle_undefined_function/2` hook has the same tail
/// continuation contract as a custom process error handler.
#[test]
fn external_fun_tail_miss_preserves_module_handler_tail_position() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("tail-module-error-handler");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_tail_module_handler",
        "-module(d1b_tail_module_handler).\n\
         -export(['$handle_undefined_function'/2]).\n\
         '$handle_undefined_function'(Function, Arguments) ->\n\
         \x20   Marker = {module_handler, ?MODULE, Function, Arguments},\n\
         \x20   case Marker of {never, _, _, _} -> ok end.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_tail_module_caller",
        "-module(d1b_tail_module_caller).\n-export([run/1, tail/1]).\n\
         -compile({no_inline, [tail/1]}).\n\
         run(_) -> catch_tail(fun d1b_tail_module_handler:missing/1).\n\
         catch_tail(Fun) ->\n\
         \x20   try tail(Fun) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:{case_clause,{module_handler, d1b_tail_module_handler, missing, [43]}}:Stack ->\n\
         \x20           case {top_is_handler(Stack), has_frame(tail, Stack),\n\
         \x20                 has_frame(catch_tail, Stack)} of\n\
         \x20               {true, false, true} -> 101;\n\
         \x20               Shape -> erlang:error({bad_module_tail_stack, Shape, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         tail(Fun) -> Fun(43).\n\
         top_is_handler([{d1b_tail_module_handler, '$handle_undefined_function', _, _} | _]) -> true;\n\
         top_is_handler(_) -> false.\n\
         has_frame(_, []) -> false;\n\
         has_frame(Name, [{?MODULE, Name, _, _} | _]) -> true;\n\
         has_frame(Name, [_ | Rest]) -> has_frame(Name, Rest).\n",
    );

    let (mut sched, entry) = setup(&dir, "d1b_tail_module_caller", 0);
    #[cfg(feature = "term-heap-kernel-migration")]
    let handler = activate_disk_module(&mut sched, &dir, "d1b_tail_module_handler");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let _ = activate_disk_module(&mut sched, &dir, "d1b_tail_module_handler");
    #[cfg(feature = "term-heap-kernel-migration")]
    assert!(
        handler.module().instructions.iter().any(|instruction| {
            matches!(
                instruction,
                dreamvm_ir::Instruction::TestHeap { live: 2, .. }
            )
        }),
        "the real handler must preseed the narrow live hint that exception unwind retires"
    );
    expect_int(
        drive(&mut sched, &entry),
        101,
        "target-module external-fun handler tail position",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A retained local fun whose defining generation has been deleted and
/// purged must attempt auto-load, then raise `undef` over OTP's exact
/// `{Fun, Args, []}` frame when no replacement exists. The failing invocation
/// is a real fused tail CallFun, so its `tail/1` helper must be absent while
/// the outer catcher remains in the stacktrace.
#[test]
fn purged_local_tail_fun_uses_lambda_undef_frame_after_waiting() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("purged-local-tail");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_tail_local_source",
        "-module(d1b_tail_local_source).\n-export([make/0]).\n\
         make() -> fun local/2.\n\
         local(_, _) -> unexpected.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_tail_local_caller",
        "-module(d1b_tail_local_caller).\n-export([run/1, tail/1]).\n\
         -compile({no_inline, [tail/1]}).\n\
         run(F) -> catch_tail(F).\n\
         catch_tail(F) ->\n\
         \x20   try tail(F) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{TopFun, [11, 13], []} | Rest] when TopFun =:= F ->\n\
         \x20                   case {has_frame(tail, Rest),\n\
         \x20                         has_frame(catch_tail, Rest)} of\n\
         \x20                       {false, true} -> 89;\n\
         \x20                       Other -> erlang:error({bad_tail_stack, Other, Stack})\n\
         \x20                   end;\n\
         \x20               _ -> erlang:error({bad_lambda_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n\
         tail(F) -> F(11, 13).\n\
         has_frame(_, []) -> false;\n\
         has_frame(Name, [{?MODULE, Name, _, _} | _]) -> true;\n\
         has_frame(Name, [_ | Rest]) -> has_frame(Name, Rest).\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_missing_local_handler",
        "-module(d1b_missing_local_handler).\n-export([marker/0]).\nmarker() -> ok.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), fixture_bif_table());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_missing_local_handler");
    let source_owner = activate_disk_module(&mut sched, &dir, "d1b_tail_local_source");
    let make = sched.atom_table().intern("make").expect("intern make");
    let maker = sched.spawn_activated_module(
        source_owner,
        EntryPoint {
            function: make,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let local_fun = match drive(&mut sched, &maker) {
        Outcome::Exited(value) => value,
        Outcome::Raised(error) => panic!("local-fun producer raised: {error}"),
        Outcome::DriveFailed(detail) => panic!("local-fun producer did not finish: {detail}"),
    };

    let source = erly_symbols::Atom::from_utf8(b"d1b_tail_local_source").unwrap();
    {
        let mut code_server = sched.code_server();
        assert!(matches!(
            code_server.delete_current(&source),
            dreamvm_code_server::DeleteResult::Deleted
        ));
        let token = match code_server.prepare_old_callable_purge(&source) {
            dreamvm_code_server::PrepareCallablePurge::Prepared(token) => token,
            other => panic!("prepare exact local-fun purge: {other:?}"),
        };
        code_server
            .complete_old_callable_purge(token)
            .expect("complete exact local-fun purge");
    }
    let source_index = sched
        .atom_table()
        .intern("d1b_tail_local_source")
        .expect("intern local-fun source module");
    sched.unregister_module(&source_index);
    std::fs::remove_file(dir.join("d1b_tail_local_source.beam"))
        .expect("remove the only auto-load source after activation");
    assert!(
        !sched.code_server().is_loaded(&source),
        "the local fun must have no current generation before invocation"
    );

    let caller_bytes =
        std::fs::read(dir.join("d1b_tail_local_caller.beam")).expect("read tail caller");
    let caller_repr = dreamvm_loader::parse_beam(&caller_bytes).expect("parse tail caller");
    let caller_module: DreamModule =
        lower(&caller_repr, &fixture_bif_table()).expect("lower tail caller");
    assert!(
        caller_module
            .instructions
            .iter()
            .any(|instruction| matches!(
                instruction,
                dreamvm_ir::Instruction::CallFunLast { .. }
                    | dreamvm_ir::Instruction::CallFun2Last { .. }
            )),
        "the real fixture must retain one fused tail CallFun"
    );
    let caller_owner = sched
        .activate_portable_module(std::sync::Arc::new(caller_module))
        .expect("activate exact tail caller owner");
    let run = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        caller_owner,
        EntryPoint {
            function: run,
            args: vec![local_fun],
        },
        SpawnOpts::default(),
    );
    configure_error_handler(&mut sched, &entry, "d1b_missing_local_handler");
    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(observed.outcome, 89, "purged local tail-fun undef frame");
    assert!(
        observed.waiting_slots > 0,
        "the absent local-fun module must visibly park for one failed auto-load"
    );
    assert!(
        !sched.code_server().is_loaded(&source),
        "a missing local-fun module must remain absent after failed auto-load"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:apply(LocalFun, Args)` shares an autoload setup enum with external
/// funs, but a configured `undefined_function/3` handler must not claim the
/// local closure. After its defining generation disappears, the call parks for
/// autoload and then retains OTP's exact `{Fun, Args, []}` lambda terminal.
#[test]
fn apply_local_fun_ignores_configured_external_handler() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("apply-local-handler");
    std::fs::create_dir_all(&dir).unwrap();
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let source = "-module(d1b_apply_local_source).\n-export([make/0]).\n\
         make() -> binary_to_term(term_to_binary(fun local/2)).\n\
         local(_, _) -> unexpected.\n";
    #[cfg(feature = "term-heap-kernel-migration")]
    let source = "-module(d1b_apply_local_source).\n-export([make/0]).\n\
         make() -> fun local/2.\n\
         local(_, _) -> unexpected.\n";
    compile(&erlc, &dir, "d1b_apply_local_source", source);
    compile(
        &erlc,
        &dir,
        "d1b_apply_local_caller",
        "-module(d1b_apply_local_caller).\n-export([run/1]).\n\
         run(F) ->\n\
         \x20   try erlang:apply(F, [11, 13]) of\n\
         \x20       Value -> erlang:error({unexpected_success, Value})\n\
         \x20   catch\n\
         \x20       error:undef:Stack ->\n\
         \x20           case Stack of\n\
         \x20               [{TopFun, [11, 13], []} | _] when TopFun =:= F -> 137;\n\
         \x20               _ -> erlang:error({bad_lambda_undef, Stack})\n\
         \x20           end\n\
         \x20   end.\n",
    );
    compile(
        &erlc,
        &dir,
        "d1b_apply_local_handler",
        "-module(d1b_apply_local_handler).\n-export([undefined_function/3]).\n\
         undefined_function(M, F, Args) -> {wrong_external_handler, M, F, Args}.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), fixture_bif_table());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    let _handler = activate_disk_module(&mut sched, &dir, "d1b_apply_local_handler");
    let source_owner = activate_disk_module(&mut sched, &dir, "d1b_apply_local_source");
    let make = sched.atom_table().intern("make").expect("intern make");
    let maker = sched.spawn_activated_module(
        source_owner,
        EntryPoint {
            function: make,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    let local_fun = match drive(&mut sched, &maker) {
        Outcome::Exited(value) => value,
        Outcome::Raised(error) => panic!("local-fun producer raised: {error}"),
        Outcome::DriveFailed(detail) => panic!("local-fun producer did not finish: {detail}"),
    };
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    match local_fun.view() {
        ReprView::Fun(fun) => {
            assert_eq!(fun.kind, dreamvm_term::FunKind::Local);
            assert_eq!(fun.fun_label, u32::MAX);
        }
        other => panic!("NEW_FUN_EXT round-trip returned {other:?}"),
    }

    let source = erly_symbols::Atom::from_utf8(b"d1b_apply_local_source").unwrap();
    {
        let mut code_server = sched.code_server();
        assert!(matches!(
            code_server.delete_current(&source),
            dreamvm_code_server::DeleteResult::Deleted
        ));
        let token = match code_server.prepare_old_callable_purge(&source) {
            dreamvm_code_server::PrepareCallablePurge::Prepared(token) => token,
            other => panic!("prepare exact local-fun purge: {other:?}"),
        };
        code_server
            .complete_old_callable_purge(token)
            .expect("complete exact local-fun purge");
    }
    let source_index = sched
        .atom_table()
        .intern("d1b_apply_local_source")
        .expect("intern local-fun source module");
    sched.unregister_module(&source_index);
    std::fs::remove_file(dir.join("d1b_apply_local_source.beam"))
        .expect("remove the only auto-load source after activation");

    let caller = activate_disk_module(&mut sched, &dir, "d1b_apply_local_caller");
    let run = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        caller,
        EntryPoint {
            function: run,
            args: vec![local_fun],
        },
        SpawnOpts::default(),
    );
    configure_error_handler(&mut sched, &entry, "d1b_apply_local_handler");
    let observed = drive_observing_waits(&mut sched, &entry);
    expect_int(observed.outcome, 137, "apply/2 local-fun undef frame");
    assert!(
        observed.waiting_slots > 0,
        "the absent local-fun module must visibly park for failed auto-load"
    );
    assert!(
        !sched.code_server().is_loaded(&source),
        "the external-function handler must not resolve the local-fun module"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// S1: a present (loaded) module with a MISSING export raises a catchable
/// `undef` -- it must NOT crash the VM (`UnsupportedInstruction` -> scheduler
/// panic). The callee loads fine via auto-load, but the called function is not
/// exported, so OTP raises `undef` after the successful ensure_loaded. The
/// caller catches it and returns the atom `caught`.
#[test]
fn present_module_missing_export_raises_catchable_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("noexport");
    std::fs::create_dir_all(&dir).unwrap();
    // The callee exists and loads, but does NOT export `nope/1`.
    write_callee(&erlc, &dir);
    compile(
        &erlc,
        &dir,
        "d1b_noexport",
        "-module(d1b_noexport).\n-export([run/1]).\n\
         run(X) ->\n\
         \x20   try d1b_callee:nope(X) of V -> V\n\
         \x20   catch error:undef -> caught end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_noexport", 7);
    expect_atom(
        drive(&mut sched, &entry),
        "caught",
        "missing export must raise a catchable undef",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A call into a module that is NOT on the code path raises a genuine `undef`
/// (after the failed auto-load) -- no infinite load/retry loop. The caller
/// catches it and returns `caught`.
#[test]
fn unresolvable_callee_raises_catchable_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("ghost");
    std::fs::create_dir_all(&dir).unwrap();
    compile(
        &erlc,
        &dir,
        "d1b_ghost_caller",
        "-module(d1b_ghost_caller).\n-export([run/1]).\n\
         run(X) ->\n\
         \x20   try d1b_ghost:nope(X) of V -> V\n\
         \x20   catch error:undef -> caught end.\n",
    );
    let (mut sched, entry) = setup(&dir, "d1b_ghost_caller", 7);
    expect_atom(
        drive(&mut sched, &entry),
        "caught",
        "unresolvable callee undef must remain catchable",
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A closure body whose final action is a tail call to a **process BIF** (one
/// resolved via `process_bif_table`, e.g.
/// `erlang:self/0`, `erlang:spawn_link/1`, `erlang:put/2`) used to pop the
/// `APPLY_FUN_RETURN_SENTINEL` and load `usize::MAX` as the next IP, surfacing
/// as a synthetic `apply_fun_interp_fault:InstructionPointerOutOfRange { ip:
/// 18446744073709551615 }`. The three CallExtOnly tail arms that dispatched
/// process / ETS / ETS HO BIFs had no sentinel check (only the regular
/// `bif_table` tail arm did). The fix routes them through `tail_return!()`
/// which honours the sentinel.
///
/// The original wedge surfaced when code_server's `init/3` did
/// `foreach(fun (M) -> ets:insert(...) end, erlang:pre_loaded())`.
/// `erlang:pre_loaded()` is a regular BIF and traced fine; on the very next
/// foreach iteration the closure body's tail action -- an `ets:insert/2` BIF
/// (resolved through the ETS BIF table) -- popped the sentinel and crashed.
/// With `pre_loaded() -> []` the foreach is empty and the actual call site
/// here uses `erlang:self/0` (a `process_bif_table` entry) as the simplest
/// triggering shape.
///
/// The fixture runs `lists:foreach(fun(_) -> self() end, [1])`. The closure
/// body's tail BIF used to crash; now it returns and the foreach completes.
#[test]
fn closure_tail_process_bif_does_not_load_sentinel_as_ip() {
    let Some(erlc) = erlc_path() else {
        eprintln!("SKIP: mise OTP 29.0.5 erlc not installed");
        return;
    };
    let dir = unique_tmpdir("sentinel36");
    std::fs::create_dir_all(&dir).unwrap();
    // `self()` is a process BIF; in a fun body whose tail call IS the BIF,
    // the closure body's CallExtOnly path used to pop the sentinel. With the
    // sentinel-aware pop, foreach returns `ok` and run/1 returns `done`.
    compile(
        &erlc,
        &dir,
        "iter36_sentinel",
        "-module(iter36_sentinel).\n-export([run/1]).\n\
         run(_) ->\n\
         \x20   lists:foreach(fun(_) -> self() end, [1]),\n\
         \x20   done.\n",
    );
    let (mut sched, entry) = setup(&dir, "iter36_sentinel", 0);
    expect_atom(
        drive(&mut sched, &entry),
        "done",
        "closure-tail process-BIF must not load APPLY_FUN_RETURN_SENTINEL as IP",
    );
    let _ = std::fs::remove_dir_all(&dir);
}
