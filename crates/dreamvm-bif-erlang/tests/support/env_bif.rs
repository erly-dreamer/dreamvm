#![allow(dead_code)]

use dreamvm_bif_erlang::{ProcessBifKind, ProcessBifTable};
use dreamvm_bif_traits::{BifProcess, Env};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{Pid, Term, VmIdentityDomain};

struct TestProcess {
    domain: VmIdentityDomain,
}

impl BifProcess for TestProcess {
    type Ctx<'a> = ();

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn set_exception(&mut self, _exc: Exception) {}

    fn charge_reductions(&mut self, _cost: u32) {}

    fn apply_fun(
        &mut self,
        _fun_term: &Term,
        _args: &[Term],
        _ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception> {
        unreachable!("the Env BIF fixtures do not invoke higher-order callbacks")
    }

    fn make_ref(&mut self, _ctx: &mut Self::Ctx<'_>) -> dreamvm_term::Ref {
        let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
        self.domain
            .mint_ref(words)
            .expect("fresh test reference words are valid")
    }

    fn make_magic_ref(&mut self, _ctx: &mut Self::Ctx<'_>) -> dreamvm_term::Ref {
        let words = dreamvm_term::magic_ref_counter_words(dreamvm_term::next_ref_counter());
        self.domain
            .mint_magic_ref(words)
            .expect("fresh test magic-reference words are valid")
    }
}

pub struct EnvBifHarness {
    table: ProcessBifTable,
    process: TestProcess,
    caller: Pid,
}

impl EnvBifHarness {
    pub fn new() -> Self {
        Self::in_domain(VmIdentityDomain::new())
    }

    pub fn in_domain(domain: VmIdentityDomain) -> Self {
        let caller = domain
            .mint_pid(1, 0)
            .expect("test caller pid fields are valid");
        Self {
            table: ProcessBifTable::new(),
            process: TestProcess { domain },
            caller,
        }
    }

    pub fn call(
        &mut self,
        module: &str,
        function: &str,
        arity: u32,
        args: &[Term],
    ) -> NativeOutcome {
        let idx = self
            .table
            .lookup(module, function, arity)
            .unwrap_or_else(|| panic!("{module}:{function}/{arity} not in ProcessBifTable"));
        assert_eq!(
            self.table.kind(idx),
            Some(ProcessBifKind::Env),
            "{module}:{function}/{arity} must use the Env pole"
        );

        let mut ctx = ();
        let mut env = Env::new_bif(&mut self.process, &mut ctx, self.caller.clone());
        self.table.dispatch_env(idx, &mut env, args)
    }
}

impl Default for EnvBifHarness {
    fn default() -> Self {
        Self::new()
    }
}

pub fn call(module: &str, function: &str, arity: u32, args: &[Term]) -> NativeOutcome {
    EnvBifHarness::new().call(module, function, arity, args)
}

pub fn call_in_domain(
    domain: VmIdentityDomain,
    module: &str,
    function: &str,
    arity: u32,
    args: &[Term],
) -> NativeOutcome {
    EnvBifHarness::in_domain(domain).call(module, function, arity, args)
}
