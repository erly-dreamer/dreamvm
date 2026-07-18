rustler::init!("Elixir.Nif.InvalidDirtyTerm");

#[rustler::nif(schedule = "DirtyCpu")]
fn invalid<'call>(term: rustler::Term<'call>) -> rustler::Term<'call> {
    term
}

fn main() {}
