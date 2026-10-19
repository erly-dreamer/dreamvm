use dreamvm_term::{OwnedTermRolePath, SharedFragmentRoot};

fn access_path_steps(path: &OwnedTermRolePath) {
    let _ = path.steps;
}

#[allow(unreachable_code)]
fn call_select_internal_root(root: &SharedFragmentRoot) {
    let _ = root.select_internal_root(unreachable!());
}

fn main() {}
