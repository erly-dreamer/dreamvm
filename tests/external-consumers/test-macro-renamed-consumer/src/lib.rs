//! Compile and run proof that `#[renamed_test::test]` works when the facade is
//! a renamed dev-dependency.

#[cfg(test)]
mod tests {
    use renamed_test::{SimVm, Vm};

    #[renamed_test::test]
    fn vm_test_uses_the_renamed_facade(vm: &mut Vm) {
        let _ = vm;
    }

    #[renamed_test::test(sim, schedulers = 1, seeds = 1)]
    fn sim_test_uses_the_renamed_facade(sim: &mut SimVm) {
        let _ = sim;
    }
}
