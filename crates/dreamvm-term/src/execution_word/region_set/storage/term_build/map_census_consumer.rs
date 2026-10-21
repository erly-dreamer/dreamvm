//! Shared owning construction workload for unit controls and normal release
//! consumption. The standalone release consumer uses a normal library without
//! test fault hooks.

use super::*;

pub(super) fn map_census_consumer(
    producer: &str,
    family: &str,
    count: usize,
    depth: usize,
    repetitions: usize,
    slice: usize,
    transfer: bool,
) -> (usize, usize, usize) {
    assert!(repetitions > 0, "map census repetitions must be positive");
    assert!(matches!(
        family,
        "sibling" | "deep" | "shared" | "empty" | "nonmap"
    ));
    let map_budget = CanonicalMapBuildBudget::new(2, usize::MAX, usize::MAX, 1 << 20);
    let mut digest = 0usize;
    let mut logical_work = 0usize;
    let mut scratch_peak = 0usize;
    for _ in 0..repetitions {
        let plan = if producer == "sync" {
            let mut builder = TermBuilder::new(0);
            let mut roots = Vec::with_capacity(count);
            for index in 0..count {
                let mut key = builder.small(index as i64).unwrap();
                if family == "deep" || family == "shared" {
                    for _ in 0..depth {
                        key = if family == "shared" {
                            builder.tuple(&[key, key]).unwrap()
                        } else {
                            builder.tuple(&[key]).unwrap()
                        };
                    }
                }
                let value = builder.small(9).unwrap();
                if family == "nonmap" {
                    roots.push(builder.tuple(&[key, value]).unwrap());
                } else {
                    #[cfg(not(feature = "map-census-scratch"))]
                    {
                        scratch_peak = scratch_peak
                            .max((builder.values.len() + builder.nodes.len()) * size_of::<usize>());
                    }
                    let pairs = [(key, value)];
                    roots.push(
                        builder
                            .canonical_map(if family == "empty" { &[] } else { &pairs }, map_budget)
                            .unwrap(),
                    );
                    #[cfg(feature = "map-census-scratch")]
                    {
                        let scratch = builder.map_census.as_ref().unwrap();
                        scratch_peak = scratch_peak.max(
                            (scratch.seen_values.capacity()
                                + scratch.seen_nodes.capacity()
                                + scratch.touched_values.capacity()
                                + scratch.touched_nodes.capacity())
                                * size_of::<usize>(),
                        );
                    }
                }
            }
            let root = builder.tuple(&roots).unwrap();
            builder.select_result(root).unwrap();
            builder.prepare().unwrap()
        } else {
            assert_eq!(producer, "decoded");
            assert_ne!(
                family, "shared",
                "shared keys use the synchronous graph producer"
            );
            let mut session = SelectedTermBuildSession::new();
            {
                let mut apply = |kind: u8, argument: usize| {
                    loop {
                        let step = match kind {
                            0 => SelectedTermBuildStep::Small(argument as i64),
                            1 => SelectedTermBuildStep::Tuple(argument),
                            2 => SelectedTermBuildStep::Map {
                                pair_count: argument,
                                budget: map_budget,
                            },
                            _ => unreachable!(),
                        };
                        let progress = session.apply_bounded(step, slice).unwrap();
                        #[cfg(feature = "map-census-scratch")]
                        {
                            if let Some(scratch) = &session.builder.map_census {
                                scratch_peak = scratch_peak.max(
                                    (scratch.seen_values.capacity()
                                        + scratch.seen_nodes.capacity()
                                        + scratch.touched_values.capacity()
                                        + scratch.touched_nodes.capacity())
                                        * size_of::<usize>(),
                                );
                            }
                        }
                        #[cfg(not(feature = "map-census-scratch"))]
                        if let Some(SelectedTermBuildPending::MapCensus(census)) = &session.pending
                        {
                            scratch_peak = scratch_peak.max(
                                (census.seen_values.capacity() + census.seen_nodes.capacity())
                                    * size_of::<usize>(),
                            );
                        }
                        let (done, work) = match progress {
                            SelectedTermBuildProgress::Complete { work } => (true, work),
                            SelectedTermBuildProgress::Pending { work } => (false, work),
                        };
                        logical_work += work;
                        if done {
                            break;
                        }
                        if transfer {
                            session = std::mem::take(&mut session).into_transfer().restore();
                        }
                    }
                };
                for index in 0..count {
                    if family != "empty" {
                        apply(0, index);
                        if family == "deep" {
                            for _ in 0..depth {
                                apply(1, 1);
                            }
                        }
                        apply(0, 9);
                    }
                    if family == "nonmap" {
                        apply(1, 2);
                    } else {
                        apply(2, usize::from(family != "empty"));
                    }
                }
                apply(1, count);
            }
            session.finish().unwrap()
        };
        assert_eq!(
            plan.nodes.len(),
            count
                * match family {
                    "deep" | "shared" => depth + 1,
                    _ => 1,
                }
                + usize::from(count != 0)
        );
        if count == 0 {
            assert!(matches!(plan.values[plan.root], TermBuildValue::EmptyTuple));
        } else {
            let TermBuildValue::Node(root) = plan.values[plan.root] else {
                panic!("tuple root")
            };
            let TermBuildNode::Tuple { fields } = &plan.nodes[root] else {
                panic!("tuple root")
            };
            assert_eq!(fields.len(), count);
            for (index, field) in fields.iter().copied().enumerate() {
                let TermBuildValue::Node(node) = plan.values[field] else {
                    panic!("compound field")
                };
                let children = if family == "nonmap" {
                    let TermBuildNode::Tuple { fields } = &plan.nodes[node] else {
                        panic!("pair tuple")
                    };
                    &fields[..]
                } else {
                    let TermBuildNode::FlatMap {
                        pair_count,
                        children,
                    } = &plan.nodes[node]
                    else {
                        panic!("map field")
                    };
                    assert_eq!(*pair_count, usize::from(family != "empty"));
                    &children[..]
                };
                if family == "empty" {
                    assert!(children.is_empty());
                    continue;
                }
                assert_eq!(children.len(), 2);
                assert!(matches!(plan.values[children[1]], TermBuildValue::Small(9)));
                let mut key = children[0];
                if family == "deep" || family == "shared" {
                    for _ in 0..depth {
                        let TermBuildValue::Node(node) = plan.values[key] else {
                            panic!("nested key")
                        };
                        let TermBuildNode::Tuple { fields } = &plan.nodes[node] else {
                            panic!("tuple key")
                        };
                        assert_eq!(fields.len(), if family == "shared" { 2 } else { 1 });
                        if family == "shared" {
                            assert_eq!(fields[0], fields[1]);
                        }
                        key = fields[0];
                    }
                }
                let TermBuildValue::Small(actual) = plan.values[key] else {
                    panic!("scalar key")
                };
                assert_eq!(actual, index as i64);
                digest = digest
                    .wrapping_mul(31)
                    .wrapping_add(actual as usize)
                    .wrapping_add(9);
            }
        }
        digest = digest.wrapping_add(plan.nodes.len().wrapping_mul(17) + plan.direct_words);
        drop(std::hint::black_box(plan));
    }
    (digest, logical_work, scratch_peak)
}

/// Run the fixed-work owning map construction consumer.
///
/// # Panics
/// Panics on invalid workload parameters or an incorrect constructed plan.
#[doc(hidden)]
pub fn run_map_census_consumer() {
    let producer = std::env::var("DREAMVM_CENSUS_PRODUCER").unwrap_or_else(|_| "decoded".into());
    let family = std::env::var("DREAMVM_CENSUS_FAMILY").unwrap_or_else(|_| "sibling".into());
    let parameter = |name: &str, default| {
        std::env::var(name)
            .map(|value| value.parse::<usize>().unwrap())
            .unwrap_or(default)
    };
    let count = parameter("DREAMVM_CENSUS_COUNT", 1024);
    let depth = parameter("DREAMVM_CENSUS_DEPTH", 16);
    let repetitions = parameter("DREAMVM_CENSUS_REPS", 16);
    let slice = parameter("DREAMVM_CENSUS_SLICE", 64);
    let transfer = parameter("DREAMVM_CENSUS_TRANSFER", 0) != 0;
    #[cfg(feature = "collection-lease-observation")]
    let allocations_before = dreamvm_alloc::thread_allocations();
    let (digest, logical_work, scratch_peak) = map_census_consumer(
        &producer,
        &family,
        count,
        depth,
        repetitions,
        slice,
        transfer,
    );
    #[cfg(feature = "collection-lease-observation")]
    eprintln!(
        "allocation_and_reallocation_calls={}",
        dreamvm_alloc::thread_allocations() - allocations_before
    );
    #[cfg(feature = "map-census-scratch")]
    let scratch_owner = if count != 0 && family != "nonmap" {
        size_of::<TermBuildMapCensusScratch>()
    } else {
        0
    };
    #[cfg(not(feature = "map-census-scratch"))]
    let scratch_owner = 0;
    println!(
        "map_census producer={producer} family={family} count={count} depth={depth} repetitions={repetitions} slice={slice} transfer={transfer} logical_work={logical_work} work_digest={digest}:{logical_work} census_mark_and_touched_capacity_peak_bytes={scratch_peak} census_scratch_owner_allocation_bytes={scratch_owner} builder_bytes={} partial_bytes={} pending_bytes={}",
        size_of::<TermBuilder<'static>>(),
        size_of::<SelectedTermBuildSessionTransfer>(),
        size_of::<SelectedTermBuildPending>(),
    );
}
