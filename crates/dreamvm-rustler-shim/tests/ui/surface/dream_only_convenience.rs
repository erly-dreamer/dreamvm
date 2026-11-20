use rustler::{Atom, OwnedBinary};

fn inspect_atom(atom: Atom) {
    let _ = Atom::from_name("not_upstream");
    let _ = atom.as_str();
}

fn compare_raw(atom: Atom, raw: dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab) {
    let _ = atom == raw;
}

fn build_binary() {
    let _ = OwnedBinary::from_vec(vec![1, 2, 3]);
    let _ = OwnedBinary::from_slice(b"not upstream");
}

fn main() {}
