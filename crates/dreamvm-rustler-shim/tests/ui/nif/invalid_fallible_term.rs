rustler::init!("Elixir.Nif.InvalidFallibleTerm");

#[rustler::nif]
fn invalid<'call>(
    term: rustler::Term<'call>,
) -> rustler::NifResult<rustler::Term<'call>> {
    Ok(term)
}

fn main() {}
