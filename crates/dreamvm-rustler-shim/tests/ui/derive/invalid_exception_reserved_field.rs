#[derive(rustler::NifException)]
#[module = "Fixture.ReservedException"]
struct ReservedException {
    __exception__: bool,
}

fn main() {}
