//! Actual populated native-message recipe preparation, without destination admission.
use super::*;
use crate::Resource;
use dreamvm_term::VmIdentityDomain;
use std::hint::black_box;
use std::sync::Barrier;

fn recipes() -> ([Resource<()>; 2], Vec<OwnedMessageBuildRecipe>) {
    recipes_in(&VmIdentityDomain::new())
}

fn recipes_in(domain: &VmIdentityDomain) -> ([Resource<()>; 2], Vec<OwnedMessageBuildRecipe>) {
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
                let (resources, recipes) = recipes();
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
    let (resources, recipes) = recipes();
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

fn atom_fields(term: dreamvm_term::RegionSetTermRef<'_>, names: &mut Vec<String>) {
    if let Some(atom) = term.as_atom().unwrap() {
        names.push(atom.as_str().to_owned());
    } else if let Some(arity) = term.tuple_arity().unwrap() {
        for index in 0..arity {
            term.with_tuple_element(index, |field| atom_fields(field, names))
                .unwrap()
                .unwrap();
        }
    }
}

fn build_recipe(
    recipe: &OwnedMessageBuildRecipe,
    heap: &mut dreamvm_gc::ProcessHeap,
    lease: &dreamvm_term::SchedulerTermLease,
) -> dreamvm_term::ExecutionWord {
    use core::convert::Infallible;
    use dreamvm_gc::Rootset;
    use dreamvm_term::{TermBuildRootMap, atom_registry};
    let (plan, owned) = recipe.clone().prepare_plan_with_owned().unwrap();
    let mut roots: Vec<_> = owned
        .iter()
        .flatten()
        .map(|value| {
            dreamvm_term::execution_word_proof()
                .small(value.as_portable_small().unwrap())
                .unwrap()
        })
        .collect();
    let root_map = TermBuildRootMap::from_complete_inventory_ordinals(
        roots.len(),
        (0..roots.len()).collect::<Vec<_>>().into_boxed_slice(),
    )
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    root_map,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |admission| {
                        let mut inventory = Rootset::with_capacity(roots.len());
                        for root in &mut roots {
                            admission.admit(*root)?;
                            inventory.push(root);
                        }
                        Ok::<_, dreamvm_term::RegionRootValidationRejection>(inventory)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let (publication, _, _, incident) = commit.into_parts();
    assert!(!incident);
    let mut word = dreamvm_term::execution_word_proof().nil();
    publication.publish_into(&mut word);
    word
}

fn collect_consumed(heap: &mut dreamvm_gc::ProcessHeap, lease: &dreamvm_term::SchedulerTermLease) {
    use core::convert::Infallible;
    let commit = heap
        .collect_with_region_root_inventory(
            lease,
            dreamvm_term::RegionSetCollectionKind::Full,
            |_| {
                Ok::<_, Infallible>((
                    dreamvm_gc::Rootset::with_capacity(0),
                    dreamvm_gc::ProcessRegionPostCollection::none(),
                ))
            },
        )
        .unwrap();
    assert!(!commit.retirement_incident);
}

fn verify_materialized_fields(
    heap: &mut dreamvm_gc::ProcessHeap,
    word: dreamvm_term::ExecutionWord,
    index: usize,
) -> usize {
    let mut names = Vec::new();
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(word, |term| atom_fields(term, &mut names))
            .unwrap();
    });
    let expected: &[&str] = match index {
        0 => &["$socket", "$socket", "select"],
        1 => &["inet_async", "ok"],
        2 => &["$socket", "$socket", "abort", "cancelled"],
        3 => &["inet_async", "error", "cancelled"],
        4 => &["$socket", "add", "$socket"],
        5 => &["$socket", "del", "$socket"],
        6 => &["select", "ready_input"],
        _ => unreachable!(),
    };
    assert_eq!(names, expected);
    names.iter().map(String::len).sum()
}

#[test]
fn protocol_fields_materialize_under_the_real_heap_owner() {
    let domain = VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    let (resources, recipes) = recipes_in(&domain);
    let retained = resources.each_ref().map(|resource| resource.strong_count());
    for (index, recipe) in recipes.iter().enumerate() {
        let word = build_recipe(recipe, &mut heap, &lease);
        verify_materialized_fields(&mut heap, word, index);
    }
    collect_consumed(&mut heap, &lease);
    assert_eq!(
        resources.each_ref().map(|resource| resource.strong_count()),
        retained
    );
}

#[test]
#[ignore = "canonical atom resolution, real heap publication and bounded GC control"]
fn materialized_work() {
    let case = std::env::var("DREAM_RECIPE_CASE").unwrap();
    let seed = std::env::var("DREAM_RECIPE_ADMISSION_SEED").unwrap();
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
    assert!(matches!(seed.as_str(), "warm" | "cold"));
    if seed == "warm" {
        // Loaded BEAM modules commonly admit the receive protocol vocabulary
        // before native events. Keep those canonical owners independent of caches.
        for name in [
            "$socket",
            "add",
            "del",
            "select",
            "abort",
            "inet_async",
            "ok",
            "error",
            "ready_input",
        ] {
            dreamvm_term::atom_registry::intern_atom(&Atom::known(name));
        }
    }
    let index = match case.as_str() {
        "select" => Some(0),
        "accepted" => Some(1),
        "mixed" => None,
        _ => panic!("unknown materialization case"),
    };
    let barrier = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for &cpu in &cpus {
            let barrier = &barrier;
            workers.push(scope.spawn(move || {
                pin(cpu);
                let domain = VmIdentityDomain::new();
                let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
                let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
                let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
                let (resources, recipes) = recipes_in(&domain);
                let retained = resources.each_ref().map(|resource| resource.strong_count());
                for (index, recipe) in recipes.iter().enumerate() {
                    let word = build_recipe(recipe, &mut heap, &lease);
                    verify_materialized_fields(&mut heap, word, index);
                }
                collect_consumed(&mut heap, &lease);
                barrier.wait();
                let mut checksum = 0;
                for iteration in 0..iterations {
                    let selected = index.unwrap_or(iteration % recipes.len());
                    {
                        let word = build_recipe(&recipes[selected], &mut heap, &lease);
                        black_box(word);
                        if iteration + 1 == iterations {
                            checksum = verify_materialized_fields(&mut heap, word, selected);
                        }
                    } // No execution word remains live across collection.
                    if (iteration + 1) % 64 == 0 {
                        collect_consumed(&mut heap, &lease);
                    }
                }
                collect_consumed(&mut heap, &lease);
                assert_eq!(
                    resources.each_ref().map(|resource| resource.strong_count()),
                    retained
                );
                (iterations, checksum)
            }));
        }
        let (done, checksum) = workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .fold((0, 0), |(n, sum), (work, value)| (n + work, sum + value));
        assert_eq!(done, iterations * threads);
        println!(
            "case={case} seed={seed} threads={threads} iterations={iterations} work_digest={done}:{checksum}"
        );
    });
}
