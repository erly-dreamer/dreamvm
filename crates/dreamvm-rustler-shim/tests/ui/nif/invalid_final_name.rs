rustler::init!("Elixir.Nif.InvalidFinalName");

#[rustler::nif(name = "valid_first", name = "invalid_雪")]
fn invalid_final_name() {}

fn main() {}
