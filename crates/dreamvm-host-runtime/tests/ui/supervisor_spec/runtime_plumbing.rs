use dreamvm_host_runtime::{Child, SupervisorSpec};

fn main() {
    let _ = Child::native;
    let _ = SupervisorSpec::start;
}

fn inspect_child(child: &Child) {
    let _ = child.spec();
}
