fn load(_env: rustler::Env<'_>, _load_info: rustler::Term<'_>) -> bool {
    true
}

rustler::init!("Elixir.Init.Load", load = load);

fn main() {}
