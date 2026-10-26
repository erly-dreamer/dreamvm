//! Real resident ownership shared by unit and integration fixtures.
#![allow(dead_code)]

use dreamvm_term::{
    ExecutionWord, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
    SchedulerTermLease, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
};
use erly_etf::Term;
use std::convert::Infallible;

pub struct Resident {
    _runtime: VmIdentityRuntimeOwner,
    _term_owner: dreamvm_term::TermDomainOwner,
    domain: VmIdentityDomain,
    pub owner: RegionSetOwner,
    pub lease: SchedulerTermLease,
    pub words: Vec<ExecutionWord>,
}

impl Resident {
    pub fn new(args: &[Term]) -> Self {
        let domain = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(domain.clone());
        let (term_owner, lease) = runtime.claim_term_domain_owner().expect("one owner");
        let owner = RegionSetOwner::new_empty(&lease).expect("empty resident owner");
        let mut result = Self {
            _runtime: runtime,
            _term_owner: term_owner,
            domain,
            owner,
            lease,
            words: Vec::new(),
        };
        for arg in args {
            let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
                arg,
                &result.domain,
                dreamvm_etf::SelectedEtfTermBuildLimits::new(4_000_000, 16_000_000),
            )
            .expect("fixture ETF recipe");
            let plan = recipe.prepare_plan().expect("fixture plan");
            let word = result.install(plan, &[]);
            result.words.push(word);
        }
        result
    }

    pub fn install(&mut self, plan: PreparedTermBuildPlan, ordinals: &[usize]) -> ExecutionWord {
        let prepared = plan
            .prepare_same_vm_process_term_build(
                |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
                TermBuildRootMap::from_complete_inventory_ordinals(
                    self.words.len(),
                    ordinals.to_vec().into_boxed_slice(),
                )
                .expect("exact local root map"),
            )
            .expect("selected plan preparation");
        let commit = self
            .owner
            .install_prepared_term_build(
                &self.lease,
                self.words.clone().into_boxed_slice(),
                RegionSetFragmentInstallVHeapBase::default(),
                prepared,
            )
            .expect("selected plan installation");
        if let Some(roots) = commit.rewritten_existing_roots {
            self.words = roots.into_vec();
        }
        commit.exported_root
    }

    pub fn project(&mut self, word: ExecutionWord) -> Term {
        let mut detach_retirement = None;
        let detached = self
            .owner
            .detach_term(&self.lease, word, &mut detach_retirement);
        if let Some(cancellation) = detach_retirement {
            cancellation
                .retire()
                .expect("resident fixture detach cancellation retires after owner use");
        }
        let detached = detached.result.expect("exact resident detach");
        let owned = detached.into_owned().expect("selected owned publication");
        dreamvm_etf::owned_to_etf(owned).expect("portable fixture result")
    }
}
