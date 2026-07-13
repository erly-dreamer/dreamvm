use dreamvm_host_runtime::{SupervisorSpec, SupervisorStrategy};

fn main() {
    let _ = SupervisorSpec::new().strategy(SupervisorStrategy::SimpleOneForOne);
}
