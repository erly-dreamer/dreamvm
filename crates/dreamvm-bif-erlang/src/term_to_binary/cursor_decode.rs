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
    Retry,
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
    let measured = {
        let table = atoms;
        dreamvm_etf::b2t_measure_uncompressed(
            input.as_bytes(),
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
    let measure = match measured {
        Ok(Some(measure)) => measure,
        Ok(None) => return Ok(SelectedEtfCursorBuild::Unsupported),
        Err(DecodeFailure::Badarg(_)) => return Ok(SelectedEtfCursorBuild::Badarg),
        Err(DecodeFailure::SystemLimit | DecodeFailure::Capacity) => {
            return Ok(SelectedEtfCursorBuild::SystemLimit);
        }
    };
    let needed = measure.physical_words;
    // This running owner lends the actual heap throughout the transaction.
    // A miss requests the ordinary collection lane, retaining trace,
    // max-heap, complete-root and postcollection refresh authorities.
    dreamvm_term::refresh_young_alloc_occupancy(
        scope.collection_heap_words().contiguous_young_words(),
    );
    if !dreamvm_gc::request_young_capacity(needed) {
        return Ok(SelectedEtfCursorBuild::Retry);
    }
    let target = prepare()?;
    let mut decode_failure = None;
    let built = {
        let table = atoms;
        scope.with_young_built_term(measure.direct_words, measure.cold_slots, |cursor| {
            match dreamvm_etf::b2t_build_in_young_cursor(
                cursor,
                identity_domain,
                input.as_bytes(),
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
        Ok(None) => {
            // Semantic Young admission already succeeded. A smaller Old
            // reserve or cold directory can still refuse this physical
            // cursor, and Minor need not enlarge either one. Rejoin the
            // selected decoder's complete-root growth instead of retrying
            // the same cursor after another billed collection.
            Ok(SelectedEtfCursorBuild::Unsupported)
        }
        Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
            Ok(SelectedEtfCursorBuild::Retry)
        }
        Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
            Ok(SelectedEtfCursorBuild::SystemLimit)
        }
        Err(_) => Err(dreamvm_error::YieldingResumeFailure::Build),
    }
}
