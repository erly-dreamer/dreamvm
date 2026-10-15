//! Genuine scheduler owners for the two four-owner unrelated-exit controls.
//! All other component controls remain in the owning inet crate.
use super::*;
use std::sync::mpsc;

fn pin(cpu: usize) {
    let mut affinity = rustix::thread::CpuSet::new();
    affinity.set(cpu);
    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
}

fn remove(scheduler: &mut crate::Scheduler, pid: &DreamPid) {
    let selected = match scheduler.kernel.select_resident_halt(pid).unwrap() {
        ResidentHaltStart::Ready(selected) => selected,
        ResidentHaltStart::Missing => panic!("the admitted actual resident must remain present"),
    };
    scheduler.kernel.finish_selected_halt_terminal(selected);
    assert!(!scheduler.kernel.state().live_set_handle().contains(pid));
    assert!(scheduler.kernel.resident_pid(pid).is_none());
}

enum Command {
    Start,
    RetireController,
    Stop,
}

pub(crate) fn run_from_env() {
    let cpus: Vec<usize> = std::env::var("DREAM_SOCKET_EXIT_CPUS")
        .unwrap()
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    if std::env::var("DREAM_SOCKET_EXIT_WORK").unwrap() != "unrelated" || cpus.len() == 1 {
        dreamvm_bif_inet::socket_exit_benchmark();
        return;
    }
    assert_eq!(cpus.len(), 4);
    let total: usize = std::env::var("DREAM_SOCKET_EXIT_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    let sockets: usize = std::env::var("DREAM_SOCKET_EXIT_SOCKETS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(total > 0 && total <= 65536 && total.is_multiple_of(4));
    assert!(matches!(sockets, 0 | 4096));
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    pin(cpus[0]);
    let nofile = rustix::process::getrlimit(rustix::process::Resource::Nofile);
    assert_eq!(nofile.current, Some(8192));
    println!("nofile_soft=8192 nofile_hard={:?}", nofile.maximum);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let _entered = runtime.enter();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary =
        crate::Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    let live = primary.kernel.state().live_set_handle();
    let directory = primary.kernel.state().pid_directory_handle();
    let controller = primary.kernel.admit_runtime_helper();
    assert!(live.contains(&controller));
    let fixture = dreamvm_bif_inet::ParallelSocketExitFixture::new(
        primary.prim_socket_registry(),
        controller.clone(),
        sockets,
    );
    let schedulers = crate::SchedulerSet::build(primary, 4).into_schedulers();
    let deadline = Duration::from_secs(30);
    std::thread::scope(|scope| {
        let (report_tx, report_rx) = mpsc::channel();
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (index, (scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (command_tx, command_rx) = mpsc::channel();
            commands.push(command_tx);
            let report_tx = report_tx.clone();
            let live = Arc::clone(&live);
            let directory = Arc::clone(&directory);
            let controller = controller.clone();
            let runtime = &runtime;
            workers.push(scope.spawn(move || {
                pin(cpu);
                let _entered = runtime.handle().enter();
                let mut scheduler = scheduler;
                scheduler.kernel.claim_resident_home().unwrap();
                assert!(Arc::ptr_eq(
                    &scheduler.kernel.state().live_set_handle(),
                    &live
                ));
                assert!(Arc::ptr_eq(
                    &scheduler.kernel.state().pid_directory_handle(),
                    &directory
                ));
                report_tx.send((index, 0)).unwrap();
                assert!(matches!(
                    command_rx.recv_timeout(deadline).unwrap(),
                    Command::Start
                ));
                for _ in 0..total / 4 {
                    let pid = scheduler.kernel.admit_runtime_helper();
                    assert!(live.contains(&pid));
                    remove(&mut scheduler, &pid);
                }
                report_tx.send((index, total / 4)).unwrap();
                loop {
                    match command_rx.recv_timeout(deadline).unwrap() {
                        Command::RetireController => {
                            assert_eq!(index, 0);
                            remove(&mut scheduler, &controller);
                            report_tx.send((index, 1)).unwrap();
                        }
                        Command::Stop => break,
                        Command::Start => panic!("one fixed work command per actual owner"),
                    }
                }
                // Each actual Store and Scheduler drops on its final owner
                // thread, after the component's controller cleanup is checked.
                drop(scheduler);
            }));
        }
        drop(report_tx);
        let mut ready = [false; 4];
        for _ in 0..4 {
            let (index, count) = report_rx.recv_timeout(deadline).unwrap();
            assert_eq!(count, 0);
            assert!(!std::mem::replace(&mut ready[index], true));
        }
        for command in &commands {
            command.send(Command::Start).unwrap();
        }
        let mut done = [false; 4];
        let mut digest = 0;
        for _ in 0..4 {
            let (index, count) = report_rx.recv_timeout(deadline).unwrap();
            assert_eq!(count, total / 4);
            assert!(!std::mem::replace(&mut done[index], true));
            digest += count;
        }
        assert_eq!(digest, total);
        fixture.completed();
        commands[0].send(Command::RetireController).unwrap();
        assert_eq!(report_rx.recv_timeout(deadline).unwrap(), (0, 1));
        fixture.retired(total, &cpus);
        for command in commands {
            command.send(Command::Stop).unwrap();
        }
        for worker in workers {
            worker.join().unwrap();
        }
    });
}
