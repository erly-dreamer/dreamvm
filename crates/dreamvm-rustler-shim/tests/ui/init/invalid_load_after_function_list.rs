fn first() {}
fn load() {}

rustler::init!("Elixir.Init.LoadAfterList", [first], load = load);

fn main() {}
