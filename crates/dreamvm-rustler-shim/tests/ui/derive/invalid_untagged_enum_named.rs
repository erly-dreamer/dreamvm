#[derive(rustler::NifUntaggedEnum)]
enum Invalid {
    Value { inner: i64 },
}

fn main() {}
