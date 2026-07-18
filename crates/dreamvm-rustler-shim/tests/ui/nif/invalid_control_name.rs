rustler::init!("Elixir.Nif.InvalidControlName");

#[rustler::nif(name = "invalid\nname")]
fn invalid_control_name() {}

fn main() {}
