// Private fixed work for the actual reply-demonitor preparation consumer.
use super::*;
use std::hint::black_box;
use std::sync::mpsc;

const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Miss,
    NonReply,
    First,
    Middle,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
    Failed,
}

fn phase(events: &mpsc::Receiver<Phase>, expected: Phase, workers: usize) {
    for _ in 0..workers {
        assert_eq!(events.recv_timeout(DEADLINE).unwrap(), expected);
    }
}

fn worker(
    work: Work,
    population: usize,
    prefill: usize,
    rounds: usize,
    events: &mpsc::Sender<Phase>,
    commands: mpsc::Receiver<()>,
) -> (u64, usize, usize, Vec<u32>) {
    let mut kernel = ProcessKernel::new();
    kernel.residents.claim_current_thread().unwrap();
    let owner = kernel.spawn_resident(SpawnOpts::default());
    let target = kernel.spawn_resident(SpawnOpts::default());
    // Uniform ordinary three-word local identities. This is a constructed
    // registry fixture, not a monitor lifecycle or BEAM execution replay.
    let domain = kernel.state().identity_domain();
    let references: Vec<_> = (1..=prefill + 1)
        .map(|id| domain.mint_ref([id as u32, 0, 0]).unwrap())
        .collect();
    let mode = if work == Work::NonReply {
        dreamvm_process::AliasMonitorMode::Demonitor
    } else {
        dreamvm_process::AliasMonitorMode::ReplyDemonitor
    };
    kernel
        .with_resident_mut(&owner, |process| {
            let rare = process.rare_mut();
            for reference in &references[..prefill] {
                assert!(
                    rare.alias_monitors_out
                        .insert(reference.clone(), mode)
                        .is_none()
                );
                assert!(
                    rare.monitors_out
                        .insert(
                            reference.clone(),
                            dreamvm_process::OutgoingMonitorTarget::Pid(target.clone()),
                        )
                        .is_none()
                );
            }
            for reference in &references[population..prefill] {
                assert!(rare.alias_monitors_out.remove(reference).is_some());
                assert!(rare.monitors_out.remove(reference).is_some());
            }
        })
        .unwrap();
    let rank = match work {
        Work::First => 0,
        Work::Middle | Work::NonReply => population / 2,
        Work::Last => population - 1,
        Work::Miss => population,
    };
    let query = if work == Work::Miss {
        references[prefill].clone()
    } else {
        kernel
            .with_resident(&owner, |process| {
                process
                    .rare_opt()
                    .unwrap()
                    .alias_monitors_out
                    .keys()
                    .nth(rank)
                    .unwrap()
                    .clone()
            })
            .unwrap()
    };
    // A plain live alias can have no monitor entry. This is the production
    // caller's eligibility check, outside the measured preparation loop.
    assert!(
        kernel
            .state_mut()
            .insert_alias(query.clone(), owner.clone())
    );
    assert_eq!(kernel.state().resolve_alias(&query), Some(owner.clone()));
    let expects_reply = matches!(work, Work::First | Work::Middle | Work::Last);
    events.send(Phase::Ready).unwrap();
    commands.recv_timeout(DEADLINE).unwrap();
    let mut digest = 0_u64;
    for _ in 0..rounds {
        let prepared = black_box(&mut kernel)
            .prepare_selected_reply_demonitor(black_box(&owner), black_box(&query))
            .unwrap();
        match prepared {
            Some(PreparedSelectedReplyDemonitor::Local {
                reference,
                target: found,
            }) => {
                assert!(expects_reply);
                assert_eq!(reference, query);
                assert_eq!(found, target);
                digest = digest.wrapping_add(1);
            }
            None => assert!(!expects_reply),
            _ => panic!("the constructed target remains on this kernel"),
        }
    }
    kernel
        .with_resident(&owner, |process| {
            let rare = process.rare_opt().unwrap();
            assert_eq!(rare.alias_monitors_out.len(), population);
            assert_eq!(rare.monitors_out.len(), population);
            for reference in &references[..population] {
                assert!(rare.alias_monitors_out.contains_key(reference));
                assert_eq!(
                    rare.monitors_out.get(reference).unwrap().process_pid(),
                    Some(&target)
                );
            }
        })
        .unwrap();
    // Kernel and reference owners retire on this worker before Done is sent.
    (digest, population, rank, query.ids().to_vec())
}

pub(crate) fn run_from_env() {
    let read = |key: &str| std::env::var(key).unwrap();
    let work = match read("DREAM_ALIAS_WORK").as_str() {
        "miss" => Work::Miss,
        "nonreply" => Work::NonReply,
        "first" => Work::First,
        "middle" => Work::Middle,
        "last" => Work::Last,
        _ => panic!("unknown alias work"),
    };
    let population: usize = read("DREAM_ALIAS_POPULATION").parse().unwrap();
    let prefill: usize = read("DREAM_ALIAS_PREFILL").parse().unwrap();
    let rounds: usize = read("DREAM_ALIAS_ROUNDS").parse().unwrap();
    assert!(population <= prefill && prefill <= 10_000);
    assert!((1..=10_000_000).contains(&rounds));
    assert!(work == Work::Miss || population > 0);
    let cpus: Vec<usize> = read("DREAM_ALIAS_CPUS")
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    let allowed = core_affinity::get_core_ids().unwrap();
    for (index, cpu) in cpus.iter().enumerate() {
        assert!(allowed.iter().any(|allowed| allowed.id == *cpu));
        assert!(!cpus[..index].contains(cpu));
    }
    let (events, received) = mpsc::channel();
    let results = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for cpu in &cpus {
            let (command, receive) = mpsc::channel();
            commands.push(command);
            let events = events.clone();
            workers.push(scope.spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    assert!(core_affinity::set_for_current(core_affinity::CoreId {
                        id: *cpu
                    }));
                    let affinity = core_affinity::get_core_ids().unwrap();
                    assert_eq!(affinity.len(), 1);
                    assert_eq!(affinity[0].id, *cpu);
                    worker(work, population, prefill, rounds, &events, receive)
                }));
                match outcome {
                    Ok(result) => {
                        events.send(Phase::Done).unwrap();
                        result
                    }
                    Err(incident) => {
                        let _ = events.send(Phase::Failed);
                        std::panic::resume_unwind(incident);
                    }
                }
            }));
        }
        phase(&received, Phase::Ready, workers.len());
        for command in commands.drain(..) {
            command.send(()).unwrap();
        }
        phase(&received, Phase::Done, workers.len());
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let digest = results
        .iter()
        .fold(0_u64, |sum, result| sum.wrapping_add(result.0));
    println!(
        "work={work:?} population={population} prefill={prefill} rounds={rounds} cpus={cpus:?} results={results:?} work_digest={digest}"
    );
}
