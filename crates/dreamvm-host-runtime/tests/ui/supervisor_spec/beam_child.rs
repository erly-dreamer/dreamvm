use dreamvm_host_runtime::Child;
use erly_symbols::Atom;

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).unwrap()
}

fn main() {
    let _ = Child::beam(
        atom("worker"),
        atom("worker"),
        atom("start_link"),
        Vec::new(),
    );
}
