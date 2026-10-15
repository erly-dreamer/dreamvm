//! Real OTP crypto wrappers on one original scheduler home.
//! The new fixture, canonical OTP crypto module and vector asset await generation.
use super::*;
use erly_etf::Term;
use std::sync::mpsc::{self, Receiver, Sender};

const PHASE: Duration = Duration::from_secs(600);

enum Command {
    Go(Instant),
    BeginTeardown(Instant),
    Release,
}
enum Event {
    Ready(DreamPid),
    WorkComplete,
    Done,
    Failed,
}

fn atom(value: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(value.as_bytes()).unwrap())
}
fn integer(value: usize) -> Term {
    u8::try_from(value).map_or_else(
        |_| Term::Integer(i32::try_from(value).unwrap()),
        Term::SmallInteger,
    )
}
fn payload_size(case: &str) -> usize {
    match case {
        "full_empty" => 0,
        "full_small" | "bad_tag_small" => 16,
        "full_record"
        | "bad_tag_record"
        | "bad_cipher_record"
        | "short1_record"
        | "short15_record"
        | "short15_bad_record"
        | "encrypt_record"
        | "resource_record"
        | "resource_bad_record" => 16384,
        _ => panic!("unknown fixed crypto case"),
    }
}

struct Vector {
    plain: Vec<u8>,
    ciphertext: Vec<u8>,
    tag: Vec<u8>,
}

fn original_vector(size: usize) -> Vector {
    // This is a separately committed output of vectors/0 on canonical pinned
    // OTP, not produced by either measured runtime. Bind its bytes in both peers.
    let vectors = erly_etf::decode_with_prefix(include_bytes!(
        "../../dreamvm-test-fixtures/fixtures/crypto_chacha_decrypt_vectors.etf"
    ))
    .unwrap();
    let Term::List { elements, tail } = &vectors else {
        panic!("OTP vector list")
    };
    assert_eq!(tail.as_ref(), &Term::Nil);
    assert_eq!(elements.len(), 3);
    let mut selected = None;
    for (entry, expected_size) in elements.iter().zip([0, 16, 16384]) {
        let Term::Tuple(fields) = entry else {
            panic!("OTP vector tuple")
        };
        let [length, plain, ciphertext, tag]: &[Term; 4] = fields.as_slice().try_into().unwrap();
        assert_eq!(length, &integer(expected_size));
        let (Term::Binary(plain), Term::Binary(ciphertext), Term::Binary(tag)) =
            (plain, ciphertext, tag)
        else {
            panic!("whole binary OTP vector fields")
        };
        assert_eq!(plain, &vec![7; expected_size]);
        assert_eq!(ciphertext.len(), expected_size);
        assert_eq!(tag.len(), 16);
        if expected_size == size {
            assert!(
                selected
                    .replace(Vector {
                        plain: plain.clone(),
                        ciphertext: ciphertext.clone(),
                        tag: tag.clone(),
                    })
                    .is_none()
            );
        }
    }
    selected.unwrap()
}

fn expected_result(case: &str, vector: &Vector) -> Term {
    match case {
        "bad_tag_small"
        | "bad_tag_record"
        | "bad_cipher_record"
        | "short15_bad_record"
        | "resource_bad_record" => atom("error"),
        "encrypt_record" => Term::Tuple(vec![
            Term::Binary(vector.ciphertext.clone()),
            Term::Binary(vector.tag.clone()),
        ]),
        _ => Term::Binary(vector.plain.clone()),
    }
}

fn activate(
    scheduler: &mut crate::Scheduler,
    bytes: &[u8],
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
    let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap()
}
fn receive(events: &Receiver<Event>, deadline: Instant) -> Event {
    let event = events
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("original phase deadline");
    assert!(
        !matches!(event, Event::Failed),
        "original crypto worker failed"
    );
    event
}
fn command(commands: &Receiver<Command>, deadline: Instant) -> Command {
    commands
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("original command phase deadline")
}
fn physical_absence(scheduler: &crate::Scheduler, pid: &DreamPid) -> bool {
    let mut found = false;
    scheduler
        .kernel
        .residents
        .visit_residents(|resident| found |= resident.pid == *pid);
    !found
}
fn retired(scheduler: &crate::Scheduler, pid: &DreamPid) -> bool {
    physical_absence(scheduler, pid)
        && !scheduler.kernel.contains_resident(pid)
        && !scheduler.kernel.state().live_set_handle().contains(pid)
        && !scheduler.kernel.has_beam_tasks()
        && scheduler.kernel.pending_owner_exit_retry_len() == 0
        && scheduler.kernel.pending_resident_service_len() == 0
        && scheduler.kernel.pending_resident_action_len() == 0
}
fn nonterminal(
    scheduler: &mut crate::Scheduler,
    pid: &DreamPid,
    result: crate::RunResult,
    parks: &mut usize,
) {
    match result {
        crate::RunResult::Drained => {
            *parks += 1;
            scheduler.park_for_io_public(1);
        }
        crate::RunResult::Yielded(original)
        | crate::RunResult::Waiting(original)
        | crate::RunResult::ResidentActionWait(original) => assert_eq!(&original, pid),
        crate::RunResult::Exception(..)
        | crate::RunResult::Exited(..)
        | crate::RunResult::HaltRequested(_)
        | crate::RunResult::NodeTerminated(_)
        | crate::RunResult::ProcessCapacityWait(_)
        | crate::RunResult::ProfileDeliveryWait
        | crate::RunResult::TraceLifecycleWait => {
            panic!("unexpected original crypto scheduler result")
        }
    }
}

fn worker(
    case: &str,
    count: usize,
    cpu: usize,
    prep_deadline: Instant,
    commands: Receiver<Command>,
    report: &Sender<Event>,
) -> String {
    let mut affinity = rustix::thread::CpuSet::new();
    affinity.set(cpu);
    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_crypto::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    for (function, arity) in [
        ("aead_cipher_nif", 7),
        ("aead_cipher_init_nif", 4),
        ("aead_cipher_nif", 4),
    ] {
        let entry = bifs
            .entry(bifs.lookup("crypto", function, arity).unwrap())
            .unwrap();
        assert_eq!(entry.native_impl, "dreamvm-bif-crypto");
    }
    let mut scheduler = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    scheduler.kernel.claim_resident_home().unwrap();
    assert_eq!(scheduler.id.0, 1);
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/binary.beam").as_slice(),
        // Deliberately NOT fixtures/crypto.beam: that is the unrelated minimal
        // streaming-error module. This asset is the full pinned OTP wrapper.
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/crypto.beam").as_slice(),
    ] {
        activate(&mut scheduler, bytes);
    }
    let module = activate(
        &mut scheduler,
        include_bytes!("../../dreamvm-test-fixtures/fixtures/crypto_chacha_decrypt_perf.beam"),
    );
    let vector = original_vector(payload_size(case));
    let args = [
        atom(case),
        integer(count),
        Term::Binary(vector.plain.clone()),
        Term::Binary(vector.ciphertext.clone()),
        Term::Binary(vector.tag.clone()),
    ];
    let entry = scheduler
        .prepare_selected_direct_entry(scheduler.atom_table().intern("run").unwrap(), &args)
        .unwrap();
    let pid = scheduler
        .try_spawn_activated_module(module, entry, SpawnOpts::default())
        .unwrap();
    assert!(scheduler.kernel.contains_resident(&pid));
    assert!(scheduler.kernel.state().live_set_handle().contains(&pid));
    let mut steps = 0usize;
    let mut parks = 0usize;
    loop {
        assert!(
            Instant::now() < prep_deadline,
            "absolute crypto preparation deadline"
        );
        let waiting = scheduler
            .kernel
            .with_resident(&pid, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
                    && process.inbox.message_len() == 0
                    && process.pending_trap.is_none()
            })
            .unwrap_or(false);
        if waiting {
            break;
        }
        steps += 1;
        let result = scheduler.run_one();
        nonterminal(&mut scheduler, &pid, result, &mut parks);
    }
    report.send(Event::Ready(pid.clone())).unwrap();
    let Command::Go(work_deadline) = command(&commands, prep_deadline) else {
        panic!("Go first")
    };
    let message = Term::Tuple(vec![atom("crypto_go"), Term::Pid(pid.to_erly())]);
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &message,
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(64, 1024),
    )
    .unwrap();
    let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
        recipe,
        dreamvm_resources::StagedToken::Reset,
        false,
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("crypto_bench")),
    );
    assert!(
        scheduler
            .kernel
            .publish_selected_message_envelope(&pid, envelope, true)
            .unwrap()
            .is_some()
    );
    let expected = Term::Tuple(vec![
        atom("crypto_done"),
        atom(case),
        Term::Pid(pid.to_erly()),
        integer(count),
        expected_result(case, &vector),
        Term::Binary(vector.plain),
        Term::Binary(vector.ciphertext),
        Term::Binary(vector.tag),
    ]);
    loop {
        assert!(
            Instant::now() < work_deadline,
            "absolute crypto work deadline"
        );
        steps += 1;
        match scheduler.run_one() {
            crate::RunResult::Exited(original, crate::SchedulerExitReason::Normal, value) => {
                assert_eq!(original, pid);
                assert_eq!(dreamvm_etf::owned_to_etf(value).unwrap(), expected);
                break;
            }
            other => nonterminal(&mut scheduler, &pid, other, &mut parks),
        }
    }
    report.send(Event::WorkComplete).unwrap();
    let Command::BeginTeardown(teardown_deadline) = command(&commands, work_deadline) else {
        panic!("teardown follows full result validation")
    };
    while !retired(&scheduler, &pid) {
        assert!(
            Instant::now() < teardown_deadline,
            "absolute crypto teardown deadline"
        );
        steps += 1;
        let result = scheduler.run_one();
        nonterminal(&mut scheduler, &pid, result, &mut parks);
    }
    report.send(Event::Done).unwrap();
    assert!(matches!(
        command(&commands, teardown_deadline),
        Command::Release
    ));
    assert!(retired(&scheduler, &pid));
    let receipt = format!(
        "home=1 normal_exits=1 exact_calls={count} full_graphs_verified=true original_retired=true physical_retirement=true service_steps={steps} drained_parks={parks}"
    );
    drop(scheduler); // Original owners retire on the final pinned worker.
    receipt
}

pub(crate) fn run_from_env() {
    let case = std::env::var("DREAM_CRYPTO_AEAD_CASE").unwrap();
    let size = payload_size(&case);
    let count: usize = std::env::var("DREAM_CRYPTO_AEAD_CALLS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(matches!(count, 4 | 1024));
    let cpu: usize = std::env::var("DREAM_CRYPTO_AEAD_CPU")
        .unwrap()
        .parse()
        .unwrap();
    assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
    assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
    let prep_deadline = Instant::now() + PHASE;
    let (report, events) = mpsc::channel();
    let (control, commands) = mpsc::channel();
    let receipt = std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("crypto-aead-home-1".into())
            .stack_size(crate::BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(scope, || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    worker(&case, count, cpu, prep_deadline, commands, &report)
                }));
                match outcome {
                    Ok(receipt) => receipt,
                    Err(panic) => {
                        let _ = report.send(Event::Failed);
                        std::panic::resume_unwind(panic)
                    }
                }
            })
            .unwrap();
        let Event::Ready(_original_pid) = receive(&events, prep_deadline) else {
            panic!("actual receive park before Go")
        };
        let work_deadline = Instant::now() + PHASE;
        control.send(Command::Go(work_deadline)).unwrap();
        assert!(matches!(
            receive(&events, work_deadline),
            Event::WorkComplete
        ));
        let teardown_deadline = Instant::now() + PHASE;
        control
            .send(Command::BeginTeardown(teardown_deadline))
            .unwrap();
        assert!(matches!(receive(&events, teardown_deadline), Event::Done));
        control.send(Command::Release).unwrap();
        worker.join().unwrap()
    });
    println!("{receipt}");
    println!(
        "ordinary_library=true test=false observers=false topology=one-vm-one-original-home homes=1 case={case} calls={count} payload_bytes={size} aggregate_payload_bytes={} worker_stack_bytes={} prep_seconds=600 work_seconds=600 teardown_seconds=600 otp_vectors=true",
        count * size,
        crate::BEAM_INTERP_STACK_SIZE
    );
    println!("work_digest={case}:{count}:{size}:1");
}
