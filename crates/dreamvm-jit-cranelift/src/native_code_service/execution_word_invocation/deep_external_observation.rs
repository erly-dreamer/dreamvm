//! Untimed evidence for the real nested external-return regression only.
use super::*;

#[derive(Debug, Default)]
pub(in crate::native_code_service) struct Counts {
    pub fresh: usize,
    pub zero_parent_bank_entries: usize,
    pub maximum_parent_capacity: usize,
    pub integer_nominations: usize,
    pub ready_transfers: usize,
    pub ready_refusals: usize,
    pub candidate_epoch_changes: usize,
    pub refused_candidate_entries: usize,
    pub refused_candidate_retirements: usize,
    pub resumed: usize,
    pub max_parked: usize,
    pub max_owned_controls: usize,
    pub retained_calls: usize,
    pub retained_parents: usize,
    pub published_external_parents: usize,
    pub recollected_parents: usize,
    pub parent_capacity_refusals: usize,
    pub duplicate_resumes: usize,
    pub epoch_changes: usize,
    pub epoch_banks: usize,
    pub epoch_parents: usize,
}

struct Watch {
    sources: [RawBeamSha256; 2],
    counts: Counts,
    resumed_controls: std::collections::BTreeSet<usize>,
    epoch_after_retention: Option<(RawBeamSha256, usize)>,
    epoch_after_candidate: Option<(RawBeamSha256, usize)>,
    refused_candidate: Option<usize>,
}

std::thread_local! {
    static WATCH: std::cell::RefCell<Option<Watch>> = const {
        std::cell::RefCell::new(None)
    };
}

pub(in crate::native_code_service) fn begin(sources: [RawBeamSha256; 2]) {
    WATCH.with_borrow_mut(|watch| {
        assert!(
            watch.is_none(),
            "one nested external observation per thread"
        );
        *watch = Some(Watch {
            sources,
            counts: Counts::default(),
            resumed_controls: std::collections::BTreeSet::new(),
            epoch_after_retention: None,
            epoch_after_candidate: None,
            refused_candidate: None,
        });
    });
}

pub(super) fn watches(request: &NativeLocalCallEntryRequest) -> bool {
    WATCH.with_borrow(|watch| {
        watch.as_ref().is_some_and(|watch| {
            matches!(request.callable().module().module().metadata.source_identity,
                BeamSourceIdentity::RawBeam(source) if watch.sources.contains(&source))
        })
    })
}

pub(super) fn record_integer_nomination(callable: &dreamvm_code_server::CallableGenerationLease) {
    WATCH.with_borrow_mut(|watch| {
        if let Some(watch) = watch.as_mut()
            && matches!(callable.module().module().metadata.source_identity,
                BeamSourceIdentity::RawBeam(source) if watch.sources.contains(&source))
        {
            watch.counts.integer_nominations += 1;
        }
    });
}

pub(super) fn record_parent_bank(request: &NativeLocalCallEntryRequest, capacity: usize) {
    if watches(request) {
        WATCH.with_borrow_mut(|watch| {
            let counts = &mut watch.as_mut().unwrap().counts;
            counts.zero_parent_bank_entries += usize::from(capacity == 0);
            counts.maximum_parent_capacity = counts.maximum_parent_capacity.max(capacity);
        });
    }
}

pub(super) fn record_ready_transfer(request: &NativeLocalCallEntryRequest) {
    if watches(request) {
        WATCH.with_borrow_mut(|watch| watch.as_mut().unwrap().counts.ready_transfers += 1);
    }
}

pub(in crate::native_code_service) fn arm_epoch_after_candidate(
    source: RawBeamSha256,
    entry: usize,
) {
    WATCH.with_borrow_mut(|watch| {
        watch
            .as_mut()
            .expect("original candidate observation")
            .epoch_after_candidate = Some((source, entry));
    });
}

pub(super) fn record_ready_candidate(
    caller: &NativeLocalCallEntryRequest,
    candidate: &NativeLocalCallEntryRequest,
) -> bool {
    WATCH.with_borrow_mut(|watch| {
        let Some(watch) = watch.as_mut() else {
            return false;
        };
        if !watch.epoch_after_candidate.is_some_and(|(source, entry)| {
            caller.entry_ip() == entry
                && caller.callable().module().module().metadata.source_identity
                    == BeamSourceIdentity::RawBeam(source)
        }) {
            return false;
        }
        assert_eq!(watch.counts.retained_calls, 1, "actual A pending bank");
        assert_eq!(
            watch.counts.retained_parents, 16,
            "actual A recursive prefix"
        );
        watch.epoch_after_candidate = None;
        watch.refused_candidate = Some(std::ptr::from_ref(candidate).addr());
        watch.counts.candidate_epoch_changes += 1;
        true
    })
}

pub(super) fn record_candidate_retirement(request: &NativeLocalCallEntryRequest) {
    WATCH.with_borrow_mut(|watch| {
        if let Some(watch) = watch.as_mut()
            && watch.refused_candidate == Some(std::ptr::from_ref(request).addr())
        {
            watch.refused_candidate = None;
            watch.counts.refused_candidate_retirements += 1;
        }
    });
}

pub(super) fn record_ready_refusal(
    request: &NativeLocalCallEntryRequest,
    candidate: &NativeLocalCallEntryRequest,
) {
    if watches(request) {
        WATCH.with_borrow_mut(|watch| {
            let watch = watch.as_mut().unwrap();
            watch.counts.ready_refusals += 1;
            let candidate = std::ptr::from_ref(candidate).addr();
            assert!(watch.refused_candidate.is_none_or(|held| held == candidate));
            watch.refused_candidate = Some(candidate);
        });
    }
}

pub(super) fn record(
    request: &NativeLocalCallEntryRequest,
    resumed: bool,
    parked: usize,
    owned: usize,
) {
    WATCH.with_borrow_mut(|watch| {
        let watch = watch.as_mut().expect("selected watched source");
        if watch.refused_candidate == Some(std::ptr::from_ref(request).addr()) {
            watch.counts.refused_candidate_entries += 1;
        }
        watch.counts.max_parked = watch.counts.max_parked.max(parked);
        watch.counts.max_owned_controls = watch.counts.max_owned_controls.max(owned);
        if resumed {
            watch.counts.resumed += 1;
            // All callers are allocated on descent; ascent makes no further
            // invocation. The original boxed continuation and request stay
            // put until retirement, so this workload cannot reuse an address
            // to disguise a second resume. This is no invocation capability.
            if !watch
                .resumed_controls
                .insert(std::ptr::from_ref(request).addr())
            {
                watch.counts.duplicate_resumes += 1;
            }
        } else {
            watch.counts.fresh += 1;
        }
    });
}

pub(in crate::native_code_service) fn arm_epoch_after_retention(
    source: RawBeamSha256,
    entry: usize,
) {
    WATCH.with_borrow_mut(|watch| {
        watch
            .as_mut()
            .expect("original caller observation")
            .epoch_after_retention = Some((source, entry));
    });
}

pub(super) fn record_retention(request: &NativeLocalCallEntryRequest, parents: usize) -> bool {
    if !watches(request) {
        return false;
    }
    WATCH.with_borrow_mut(|watch| {
        let watch = watch.as_mut().expect("watched original caller");
        watch.counts.retained_calls += 1;
        watch.counts.retained_parents += parents;
        if watch.epoch_after_retention.is_some_and(|(source, entry)| {
            request.entry_ip() == entry
                && request
                    .callable()
                    .module()
                    .module()
                    .metadata
                    .source_identity
                    == BeamSourceIdentity::RawBeam(source)
        }) {
            assert_eq!(parents, 8, "B retains its actual recursive parents");
            watch.epoch_after_retention = None;
            true
        } else {
            false
        }
    })
}

pub(super) fn record_epoch_census(banks: usize, parents: usize) {
    assert_eq!(banks, 2, "actual A attached and B pending banks coexist");
    assert_eq!(parents, 24, "actual A16 and B8 parent prefixes coexist");
    WATCH.with_borrow_mut(|watch| {
        let counts = &mut watch.as_mut().expect("original caller observation").counts;
        counts.epoch_changes += 1;
        counts.epoch_banks = banks;
        counts.epoch_parents = parents;
    });
}

pub(in crate::native_code_service) fn finish() -> Counts {
    WATCH.with_borrow_mut(|watch| watch.take().expect("started observation").counts)
}

// Count only actual publisher and canonical-bank initialization consumers.
// These scalar test records carry no alternate native state or authority.
pub(super) fn record_external_publication(request: &NativeLocalCallEntryRequest, parents: usize) {
    if watches(request) {
        WATCH.with_borrow_mut(|watch| {
            watch
                .as_mut()
                .expect("watched caller")
                .counts
                .published_external_parents += parents;
        });
    }
}

pub(super) fn record_parent_recollection(request: &NativeLocalCallEntryRequest, parents: usize) {
    if watches(request) {
        WATCH.with_borrow_mut(|watch| {
            watch
                .as_mut()
                .expect("watched caller")
                .counts
                .recollected_parents += parents;
        });
    }
}

pub(super) fn record_parent_capacity_refusal(request: &NativeLocalCallEntryRequest) {
    if watches(request) {
        WATCH.with_borrow_mut(|watch| {
            watch
                .as_mut()
                .expect("watched caller")
                .counts
                .parent_capacity_refusals += 1;
        });
    }
}
