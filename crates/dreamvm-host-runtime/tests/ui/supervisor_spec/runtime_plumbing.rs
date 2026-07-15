use dreamvm_host_runtime::{Child, SupervisorSpec};
use erly_symbols::Atom;

fn main() {
    let _ = Child::native;
    let _ = SupervisorSpec::start;
}

fn inspect_child(child: &Child) {
    let _ = child.spec();
}

fn overwrite_child_id(child: Child) {
    let _ = child.id(Atom::known("replacement"));
}
