//! Actual populated native-message recipe preparation, without destination admission.
use super::*;
use crate::Resource;
use dreamvm_term::VmIdentityDomain;
use std::hint::black_box;
use std::sync::Barrier;

fn recipes() -> ([Resource<()>; 2], Vec<OwnedMessageBuildRecipe>) {
    let domain = VmIdentityDomain::new();
    let socket = domain.mint_ref([1, 0, 0]).unwrap();
    let handle = domain.mint_ref([2, 0, 0]).unwrap();
    let resource = Resource::new_unregistered(());
    let listener = resource.as_resource_ref();
    let accepted = Resource::new_unregistered(());
    let reason = Atom::known("cancelled");
    let recipes = vec![
        OwnedMessageBuildRecipe::SocketSelect {
            socket: socket.clone(),
            event: SocketSelectEvent::Select {
                handle: handle.clone(),
            },
        },
        OwnedMessageBuildRecipe::InetAsync {
            listener: listener.clone(),
            reference: 17,
            result: InetAsyncResult::Accepted(accepted.as_resource_ref()),
        },
        OwnedMessageBuildRecipe::SocketSelect {
            socket: socket.clone(),
            event: SocketSelectEvent::Abort {
                handle,
                reason: reason.clone(),
            },
        },
        OwnedMessageBuildRecipe::InetAsync {
            listener: listener.clone(),
            reference: 18,
            result: InetAsyncResult::Error(reason),
        },
        OwnedMessageBuildRecipe::SocketRegistry {
            action: SocketRegistryAction::Add,
            socket: socket.clone(),
        },
        OwnedMessageBuildRecipe::SocketRegistry {
            action: SocketRegistryAction::Delete,
            socket,
        },
        OwnedMessageBuildRecipe::PrimTtySelect {
            tty: listener,
            reader_token: OwnedTerm::portable_small(19).unwrap(),
        },
    ];
    ([resource, accepted], recipes)
}

fn prepare(recipe: &OwnedMessageBuildRecipe) {
    let (plan, owned) = recipe.clone().prepare_plan_with_owned().unwrap();
    if let OwnedMessageBuildRecipe::PrimTtySelect { .. } = recipe {
        let owned = owned.as_ref().unwrap();
        assert_eq!(owned.len(), 1);
        assert_eq!(owned[0].as_portable_small(), Some(19));
    } else {
        assert!(owned.is_none());
    }
    drop(black_box((plan, owned)));
}

fn pin(cpu: usize) {
    assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
    let mut set = rustix::thread::CpuSet::new();
    set.set(cpu);
    rustix::thread::sched_setaffinity(None, &set).unwrap();
    assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
}

#[test]
#[ignore = "fixed-work native recipe protocol-atom release qualification"]
fn fixed_work() {
    let case = std::env::var("DREAM_RECIPE_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_RECIPE_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    let threads: usize = std::env::var("DREAM_RECIPE_THREADS")
        .unwrap()
        .parse()
        .unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_RECIPE_CPUS")
        .unwrap()
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert!(iterations > 0 && matches!(threads, 1 | 4));
    assert_eq!(cpus.len(), threads);
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(i, cpu)| !cpus[..i].contains(cpu))
    );
    let index = match case.as_str() {
        "select" => Some(0),
        "accepted" => Some(1),
        "abort" => Some(2),
        "error" => Some(3),
        "add" => Some(4),
        "delete" => Some(5),
        "tty" => Some(6),
        "mixed" => None,
        _ => panic!("unknown recipe case"),
    };
    let barrier = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for &cpu in &cpus {
            let barrier = &barrier;
            workers.push(scope.spawn(move || {
                pin(cpu);
                let ([resource, accepted], recipes) = recipes();
                let retained = resources.each_ref().map(|resource| resource.strong_count());
                // Exercise every literal in each peer; first initialization is
                // included in command CPU, not multiplied per fixed-work item.
                for recipe in &recipes {
                    prepare(recipe);
                }
                barrier.wait();
                for iteration in 0..iterations {
                    prepare(&recipes[index.unwrap_or(iteration % recipes.len())]);
                }
                assert_eq!(
                    resources.each_ref().map(|resource| resource.strong_count()),
                    retained
                );
                assert!(resources.iter().all(|resource| !resource.is_closed()));
                iterations
            }));
        }
        let digest: usize = workers.into_iter().map(|w| w.join().unwrap()).sum();
        assert_eq!(digest, iterations * threads);
        println!("case={case} threads={threads} iterations={iterations} work_digest={digest}");
    });
}

#[test]
fn every_recipe_prepares_without_releasing_source_resources() {
    let ([resource, accepted], recipes) = recipes();
    let count = resources.each_ref().map(|resource| resource.strong_count());
    for recipe in &recipes {
        prepare(recipe);
    }
    assert_eq!(
        resources.each_ref().map(|resource| resource.strong_count()),
        count
    );
    assert!(resources.iter().all(|resource| !resource.is_closed()));
}
