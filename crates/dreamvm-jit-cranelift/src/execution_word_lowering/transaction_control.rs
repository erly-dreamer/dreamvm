//! Canonical per-source accounting joined to a transaction source plan.
//!
//! The plan owns source and control facts. This consumer seals the actual
//! interpreter cost of each bound instruction before code generation.

use dreamvm_interp::StandardCost;
use dreamvm_ir::DreamModule;
use dreamvm_native_statepoint::{TransactionPlan, TransactionPlanRejection};

pub(crate) struct TransactionSourceCosts {
    debits: Box<[u32]>,
}

impl TransactionSourceCosts {
    pub(crate) fn join(
        module: &DreamModule,
        plan: &TransactionPlan,
    ) -> Result<Self, TransactionPlanRejection> {
        let binding = plan
            .execution()
            .bind(module)
            .map_err(|_| TransactionPlanRejection::Semantic)?;
        let mut debits = Vec::new();
        debits
            .try_reserve_exact(plan.sites().len())
            .map_err(|_| TransactionPlanRejection::Storage)?;
        for site in plan.sites() {
            let instruction = binding
                .resolve_instruction(site.source)
                .ok_or(TransactionPlanRejection::Semantic)?;
            if site.source_steps != 1 {
                return Err(TransactionPlanRejection::Semantic);
            }
            debits.push(StandardCost::cost(instruction));
        }
        Ok(Self {
            debits: debits.into_boxed_slice(),
        })
    }

    pub(crate) fn fingerprint(&self, plan: &TransactionPlan) -> dreamvm_native_code::Fingerprint {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"DREAM.scoped-transaction.source-and-cost.v1\0");
        digest.update(plan.fingerprint());
        digest.update((self.debits.len() as u64).to_le_bytes());
        for debit in &self.debits {
            digest.update(debit.to_le_bytes());
        }
        dreamvm_native_code::Fingerprint::new(digest.finalize().into())
    }

    pub(crate) fn debit(&self, ordinal: u32) -> Option<u32> {
        self.debits.get(ordinal as usize).copied()
    }
}
