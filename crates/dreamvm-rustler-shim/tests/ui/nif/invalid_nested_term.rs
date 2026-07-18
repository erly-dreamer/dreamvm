rustler::init!("Elixir.Nif.InvalidNestedTerm");

#[rustler::nif]
fn invalid<'call>(
    term: Option<rustler::Term<'call>>,
) -> Option<rustler::Term<'call>> {
    term
}

fn main() {}
