fn first() {}

fn load(_env: rustler::Env<'_>, _load_info: rustler::Term<'_>) -> bool {
    true
}

rustler::init!("Elixir.Init.LoadAfterList", [first], load = load);

fn main() {}
