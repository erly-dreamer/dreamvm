rustler::init!("Elixir.Nif.InvalidUnknownOption");

#[rustler::nif(load = "callback")]
fn invalid_unknown_option() {}

fn main() {}
