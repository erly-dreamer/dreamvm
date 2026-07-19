use rustler::Atom;

fn assert_copy<T: Copy>() {}

fn main() {
    assert_copy::<Atom>();
}
