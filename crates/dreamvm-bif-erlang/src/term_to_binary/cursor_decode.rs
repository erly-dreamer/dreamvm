//! One existing measured YoungCursor decode authority shared by call settlement
//! and the yielding destination. The caller prepares its real result target
//! after measurement and policy admission, before heap construction.

/// Outcome before the caller publishes its prepared result target.
#[doc(hidden)]
pub enum SelectedEtfCursorBuild<T> {
    Unsupported,
    Returned {
        built: dreamvm_gc::ProcessBuiltTerm,
        target: T,
        work_charged: usize,
    },
    Badarg,
    SystemLimit,
    Retry(Option<dreamvm_error::YieldingEtfPremeasure>),
}

const fn to_premeasure(
    measure: &dreamvm_etf::B2tMeasure,
    input_len: usize,
    safe: bool,
) -> dreamvm_error::YieldingEtfPremeasure {
    let limits = measure.limits();
    dreamvm_error::YieldingEtfPremeasure {
        input_len,
        direct_words: measure.direct_words,
        cold_slots: measure.cold_slots,
        physical_words: measure.physical_words,
        bytes_used: measure.bytes_used,
        work_charged: measure.work_charged,
        safe,
        used: measure.used(),
        max_depth: limits.max_depth,
        max_size_bytes: limits.max_size_bytes,
    }
}

/// Try the existing direct ETF measurement and writer under the actual heap.
/// # Errors
/// Returns destination preparation or framework build refusal before publication.
#[doc(hidden)]
pub fn try_build_etf_in_young_cursor<T>(
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    atoms: &dreamvm_atom_table::AtomTable,
    identity_domain: &dreamvm_term::VmIdentityDomain,
    input: &dreamvm_term::RegionSetBinaryInput,
    options: dreamvm_error::YieldingEtfDecodeOptions,
    remaining_reductions: i32,
    prepare: impl FnOnce() -> Result<T, dreamvm_error::YieldingResumeFailure>,
) -> Result<SelectedEtfCursorBuild<T>, dreamvm_error::YieldingResumeFailure> {
    try_build_etf_in_young_cursor_premeasured(
        scope,
        atoms,
        identity_domain,
        input,
        options,
        remaining_reductions,
        None,
        prepare,
    )
}

/// Try the existing direct ETF measurement and writer under the actual heap,
/// reusing a validated pre-GC measurement when options and budgets admit it.
/// # Errors
/// Returns destination preparation or framework build refusal before publication.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn try_build_etf_in_young_cursor_premeasured<T>(
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    atoms: &dreamvm_atom_table::AtomTable,
    identity_domain: &dreamvm_term::VmIdentityDomain,
    input: &dreamvm_term::RegionSetBinaryInput,
    options: dreamvm_error::YieldingEtfDecodeOptions,
    remaining_reductions: i32,
    premeasured: Option<dreamvm_error::YieldingEtfPremeasure>,
    prepare: impl FnOnce() -> Result<T, dreamvm_error::YieldingResumeFailure>,
) -> Result<SelectedEtfCursorBuild<T>, dreamvm_error::YieldingResumeFailure> {
    use dreamvm_etf::{B2tBuildFailure, SelectedEtfDecodeFailure as DecodeFailure};
    let limits = dreamvm_etf::DecodeLimits {
        max_depth: options.max_term_depth,
        max_size_bytes: options.max_term_size,
    };
    // Reserve the one-shot base and ordinary completion debits. The
    // measurement separately bounds billed units and inspected bytes;
    // bignum magnitude scans must not hide behind their small OTP fee.
    let maximum_work = usize::try_from(remaining_reductions.max(0))
        .unwrap_or(usize::MAX)
        .saturating_sub(2)
        .saturating_mul(128);
    let bytes = input.as_bytes();
    let measure = if let Some(cached) = premeasured.filter(|cached| {
        cached.input_len == bytes.len()
            && cached.safe == options.safe
            && cached.used == options.used
            && cached.max_depth == options.max_term_depth
            && cached.max_size_bytes == options.max_term_size
            && cached.work_charged <= maximum_work
            && cached.bytes_used <= maximum_work.saturating_mul(8)
    }) {
        dreamvm_etf::B2tMeasure::from_raw_parts(
            cached.direct_words,
            cached.cold_slots,
            cached.physical_words,
            cached.bytes_used,
            cached.work_charged,
            cached.used,
            limits,
        )
    } else {
        let measured = {
            let table = atoms;
            dreamvm_etf::b2t_measure_uncompressed(
                bytes,
                options.used,
                limits,
                maximum_work,
                &mut |atom| {
                    if options.safe && !table.contains_existing(atom) {
                        return Err(DecodeFailure::Badarg(
                            dreamvm_etf::EtfError::UnsupportedTermShape {
                                reason: "safe atom admission refused",
                            },
                        ));
                    }
                    Ok(())
                },
            )
        };
        match measured {
            Ok(Some(measure)) => measure,
            Ok(None) => return Ok(SelectedEtfCursorBuild::Unsupported),
            Err(DecodeFailure::Badarg(_)) => return Ok(SelectedEtfCursorBuild::Badarg),
            Err(DecodeFailure::SystemLimit | DecodeFailure::Capacity) => {
                return Ok(SelectedEtfCursorBuild::SystemLimit);
            }
        }
    };
    let needed = measure.physical_words;
    scope.note_young_cursor_demand(needed);
    // This running owner lends the actual heap throughout the transaction.
    // A miss requests the ordinary collection lane, retaining trace,
    // max-heap, complete-root and postcollection refresh authorities.
    dreamvm_term::refresh_young_alloc_occupancy(
        scope.collection_heap_words().contiguous_young_words(),
    );
    if !dreamvm_gc::request_young_capacity(needed) {
        return Ok(SelectedEtfCursorBuild::Retry(Some(to_premeasure(
            &measure,
            bytes.len(),
            options.safe,
        ))));
    }
    if !scope.has_young_cursor_capacity(measure.direct_words) {
        return Ok(SelectedEtfCursorBuild::Retry(Some(to_premeasure(
            &measure,
            bytes.len(),
            options.safe,
        ))));
    }
    let target = prepare()?;
    let mut decode_failure = None;
    let built = {
        let table = atoms;
        scope.with_young_built_term(measure.direct_words, measure.cold_slots, |cursor| {
            match dreamvm_etf::b2t_build_in_young_cursor(
                cursor,
                identity_domain,
                bytes,
                &measure,
                &mut |atom| {
                    table.intern(atom).map_err(|_| {
                        DecodeFailure::Badarg(dreamvm_etf::EtfError::UnsupportedTermShape {
                            reason: "atom admission refused",
                        })
                    })
                },
            ) {
                Ok(word) => Ok(word),
                Err(B2tBuildFailure::Young(error)) => Err(error),
                Err(B2tBuildFailure::Decode(error)) => {
                    decode_failure = Some(error);
                    Err(dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm.into())
                }
            }
        })
    };
    if let Some(error) = decode_failure {
        return Ok(match error {
            DecodeFailure::Badarg(_) => SelectedEtfCursorBuild::Badarg,
            DecodeFailure::SystemLimit | DecodeFailure::Capacity => {
                SelectedEtfCursorBuild::SystemLimit
            }
        });
    }
    match built {
        Ok(Some(built)) => Ok(SelectedEtfCursorBuild::Returned {
            built,
            target,
            work_charged: measure.work_charged,
        }),
        // A writer that still declines after measured capacity admission
        // rejoins the general decoder instead of retrying the same layout.
        Ok(None) => Ok(SelectedEtfCursorBuild::Unsupported),
        Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => Ok(
            SelectedEtfCursorBuild::Retry(Some(to_premeasure(&measure, bytes.len(), options.safe))),
        ),
        Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
            Ok(SelectedEtfCursorBuild::SystemLimit)
        }
        Err(_) => Err(dreamvm_error::YieldingResumeFailure::Build),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_gc::{ProcessHeap, ProcessRegionPostCollection, Rootset};
    use dreamvm_term::{PreparedTermBuildPlan, RegionSetCollectionKind, TermBuildRootMap};
    use std::convert::Infallible;

    #[test]
    fn binary_to_term_cursor_retries_after_minor_with_small_old_reserve() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut root = heap.with_term_scope(|scope| scope.nil());
        heap.with_term_scope(|mut scope| {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let n = builder.small(42)?;
                let tuple = builder.tuple(&[n])?;
                builder.select_result(tuple)
            })
            .unwrap();
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<dreamvm_term::AtomIndex, Infallible> { unreachable!() },
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
                .publish_into(&mut root);
        });
        for floor in [233, 233, 65536] {
            heap.with_term_scope(|mut scope| {
                scope
                    .collect_with_region_root_inventory_and_min_heap_size(
                        &lease,
                        RegionSetCollectionKind::Minor,
                        floor,
                        |admission| {
                            admission.admit(root).unwrap();
                            let mut roots = Rootset::with_capacity(1);
                            roots.push(&mut root);
                            Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
                        },
                    )
                    .unwrap();
            });
        }
        let value = erly_etf::Term::List {
            elements: (0..4000).map(erly_etf::Term::Integer).collect(),
            tail: Box::new(erly_etf::Term::Nil),
        };
        let bytes = erly_etf::encode_with_prefix(&value);
        let source = super::super::test_resident::Resident::new(&[erly_etf::Term::Binary(bytes)]);
        let input = source
            .owner
            .with_term_ref(&source.lease, source.words[0], |term| {
                term.retain_binary_input(usize::MAX).unwrap().unwrap()
            })
            .unwrap();
        let atoms = dreamvm_atom_table::AtomTable::default();
        heap.with_term_scope(|mut scope| {
            assert!(scope.observation().old_len > 0);
            let options = dreamvm_error::YieldingEtfDecodeOptions::default();
            let SelectedEtfCursorBuild::Retry(Some(measure)) = try_build_etf_in_young_cursor(
                &mut scope,
                &atoms,
                &domain,
                &input,
                options,
                4000,
                || Ok(()),
            )
            .unwrap() else {
                panic!("retained small Old reserve declines the first cursor");
            };
            assert!(!scope.has_young_cursor_capacity(measure.direct_words));
            scope
                .ensure_young_cursor_capacity_with_inventory(
                    &lease,
                    measure.direct_words,
                    measure.cold_slots,
                    true,
                    |admission| {
                        admission
                            .admit(root)
                            .unwrap_or_else(|_| panic!("complete-root cursor reserve"));
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut root);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap_or_else(|_| panic!("complete-root cursor reserve"));
            for _ in 0..4 {
                let SelectedEtfCursorBuild::Returned { built, .. } =
                    try_build_etf_in_young_cursor_premeasured(
                        &mut scope,
                        &atoms,
                        &domain,
                        &input,
                        options,
                        4000,
                        Some(measure),
                        || Ok(()),
                    )
                    .unwrap()
                else {
                    panic!("reserved repeated ETF decode uses YoungCursor");
                };
                let mut output = scope.nil();
                built.publish_into(&mut output);
                scope
                    .with_term_ref(output, |term| {
                        assert_eq!(
                            term.class().unwrap(),
                            dreamvm_term::LexicalTermClass::ListCell
                        );
                    })
                    .unwrap();
            }
            scope
                .with_term_ref(root, |term| {
                    assert_eq!(
                        term.with_tuple_element(0, |n| n.as_small()).unwrap(),
                        Some(Some(42))
                    );
                })
                .unwrap();
        });
    }
}
