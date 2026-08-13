//! Same-source MagicRef recovery through the real ETF encode/decode boundary.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use dreamvm_etf::{binary_to_term_in_domain, term_to_binary};
use dreamvm_term::{
    MagicPayload, MagicReferenceRecovery, MagicReferenceSaveError, Ref, Term, VmIdentityDomain,
};

struct RecoveryPayload {
    registry: Weak<TestRecovery>,
    self_weak: OnceLock<Weak<Self>>,
    saves: AtomicUsize,
}

struct TestRecovery {
    saved: Mutex<Vec<(Ref, Weak<RecoveryPayload>)>>,
}

impl MagicReferenceRecovery for TestRecovery {
    fn recover_magic_reference(&self, reference: &Ref) -> Option<MagicPayload> {
        let payload = self
            .saved
            .lock()
            .unwrap()
            .iter()
            .find(|(saved, _)| saved == reference)?
            .1
            .upgrade()?;
        Some(MagicPayload::with_save_hook(payload, save_reference))
    }
}

fn save_reference(
    opaque: &Arc<dyn Any + Send + Sync>,
    reference: &Ref,
) -> Result<(), MagicReferenceSaveError> {
    let payload = opaque
        .downcast_ref::<RecoveryPayload>()
        .expect("test recovery payload");
    payload.saves.fetch_add(1, Ordering::Relaxed);
    let registry = payload
        .registry
        .upgrade()
        .expect("test recovery service remains live");
    let mut saved = registry.saved.lock().unwrap();
    if !saved.iter().any(|(current, _)| current == reference) {
        saved.push((
            reference.clone(),
            payload.self_weak.get().expect("payload self weak").clone(),
        ));
    }
    Ok(())
}

#[test]
fn etf_return_recovers_only_while_the_source_payload_is_live() {
    let domain = VmIdentityDomain::new();
    let recovery = Arc::new(TestRecovery {
        saved: Mutex::new(Vec::new()),
    });
    let service: Arc<dyn MagicReferenceRecovery> = recovery.clone();
    domain.bind_magic_reference_recovery(Arc::downgrade(&service));

    let payload = Arc::new(RecoveryPayload {
        registry: Arc::downgrade(&recovery),
        self_weak: OnceLock::new(),
        saves: AtomicUsize::new(0),
    });
    payload
        .self_weak
        .set(Arc::downgrade(&payload))
        .expect("set the self weak once");
    let payload_weak = Arc::downgrade(&payload);
    let reference = domain
        .mint_magic_ref(dreamvm_term::magic_ref_counter_words(1_001))
        .unwrap();
    let source = Term::magic_reference(
        reference.clone(),
        MagicPayload::with_save_hook(Arc::clone(&payload), save_reference),
    );
    drop(payload);

    let bytes = term_to_binary(&source).unwrap();
    assert_eq!(
        source
            .magic_payload()
            .and_then(|payload| payload.downcast_ref::<RecoveryPayload>())
            .unwrap()
            .saves
            .load(Ordering::Relaxed),
        1
    );
    let recovered = binary_to_term_in_domain(&bytes, &domain, None).unwrap();
    assert!(recovered.magic_payload().is_some());
    assert_eq!(recovered.as_reference(), Some(&reference));

    drop(recovered);
    drop(source);
    assert!(payload_weak.upgrade().is_none());
    let ordinary = binary_to_term_in_domain(&bytes, &domain, None).unwrap();
    assert!(ordinary.magic_payload().is_none());
    assert_eq!(ordinary.as_reference(), Some(&reference));
}
