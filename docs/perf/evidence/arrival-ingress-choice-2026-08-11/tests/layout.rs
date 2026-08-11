#![forbid(unsafe_code)]

use std::mem::{align_of, size_of};

use arrival_ingress_choice::candidate_a::WakeNotice;
use arrival_ingress_choice::common::{Payload, StageClass};

#[test]
fn representative_payload_matches_the_current_staged_entry_slot() {
    assert_eq!(size_of::<dreamvm_process::StagedEntry>(), 32);
    assert_eq!(align_of::<dreamvm_process::StagedEntry>(), 8);
    assert_eq!(size_of::<Payload>(), 32);
    assert_eq!(align_of::<Payload>(), 8);
    assert!(std::mem::needs_drop::<Payload>());
}

#[test]
fn notice_and_stage_class_inventory_are_explicit() {
    assert_eq!(size_of::<WakeNotice>(), 48);
    assert_eq!(StageClass::ALL.len(), 18);
    assert!(!StageClass::ALL.contains(&StageClass::Nif));
    assert!(StageClass::ALL.contains(&StageClass::SendToken));
    assert!(StageClass::ALL.contains(&StageClass::SendPriority));
    assert!(StageClass::ALL.contains(&StageClass::UnlinkAck));
    assert!(StageClass::ALL.contains(&StageClass::Demonitor));
    assert!(StageClass::ALL.contains(&StageClass::MonitorDown));
    assert!(StageClass::ALL.contains(&StageClass::PortExitNoProducer));
    assert!(StageClass::ALL.contains(&StageClass::DeferredMessageNoProducer));
}
