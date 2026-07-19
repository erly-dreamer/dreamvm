use rustler::LocalPid;

fn assert_copy<T: Copy>() {}

fn main() {
    assert_copy::<LocalPid>();
}
