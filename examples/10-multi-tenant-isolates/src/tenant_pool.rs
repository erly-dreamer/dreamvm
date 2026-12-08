use dreamvm::sandbox::{
    EtfTerm, ExhaustionPolicy, IsolateBootError, IsolateConfig, IsolateEvalError,
    IsolateFuelBudget, IsolateId, IsolateMemoryQuota, IsolateOutcome, VmIsolate,
};

const TENANT_RULES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/tenant_rules.beam"));

pub struct Tenant {
    pub vm: VmIsolate,
    fuel: IsolateFuelBudget,
}

impl Tenant {
    pub fn new(id: u64, reductions: u64, binary_bytes: usize) -> Result<Self, IsolateBootError> {
        let fuel = IsolateFuelBudget::new(reductions);
        let vm = VmIsolate::new(
            IsolateConfig::new(IsolateId(id))
                .with_fuel(fuel)
                .with_memory_quota(IsolateMemoryQuota {
                    max_total_bytes: 16 * 1024 * 1024,
                    max_binary_bytes: binary_bytes,
                    on_exhaustion: ExhaustionPolicy::RaiseSystemLimit,
                    ..IsolateMemoryQuota::default()
                }),
        )?;
        vm.load_beam(TENANT_RULES)?;
        Ok(Self { vm, fuel })
    }

    pub fn call(
        &self,
        function: &str,
        args: &[EtfTerm],
    ) -> Result<IsolateOutcome, IsolateEvalError> {
        self.vm.eval_etf("tenant_rules", function, args, self.fuel)
    }

    pub fn resume(&self) -> Result<IsolateOutcome, IsolateEvalError> {
        self.vm.resume_with_fuel(self.fuel.max_reds_per_window)
    }
}
