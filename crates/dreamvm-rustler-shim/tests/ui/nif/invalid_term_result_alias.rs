rustler::init!("Elixir.Nif.InvalidTermResultAlias");

type TermResult<'call> = rustler::NifResult<rustler::Term<'call>>;

#[rustler::nif]
fn invalid<'call>(term: rustler::Term<'call>) -> TermResult<'call> {
    Ok(term)
}

fn main() {}
