use dreamvm_host_runtime::{Child, SupervisorSpec};

fn main() {
    let _ = Child::native;
    let _ = SupervisorSpec::start;
}
