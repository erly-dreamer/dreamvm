#![forbid(unsafe_code)]

use std::mem::{align_of, size_of};
use std::sync::Arc;

use arrival_ingress_tokio_notify::candidate_a::WakeNotice;
use arrival_ingress_tokio_notify::common::{NoticeTransport, Payload, StageClass};
use tokio::sync::Notify;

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

#[test]
fn transport_reuses_the_scheduler_owned_notify_and_accounts_it_separately() {
    let scheduler_notify = Arc::new(Notify::new());
    let transport: Arc<NoticeTransport<WakeNotice>> =
        NoticeTransport::from_notifies(vec![Arc::clone(&scheduler_notify)], 8);

    assert!(Arc::ptr_eq(&scheduler_notify, &transport.home_notify(0)));
    assert!(
        transport.harness_total_requested_bytes_for_evidence()
            > transport.requested_bytes_for_evidence()
    );
}
