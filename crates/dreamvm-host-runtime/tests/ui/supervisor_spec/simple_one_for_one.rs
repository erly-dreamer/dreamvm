use dreamvm_host_runtime::{RestartStrategy, SupervisorSpec};

fn main() {
    let _ = SupervisorSpec::new(RestartStrategy::SimpleOneForOne);
}
