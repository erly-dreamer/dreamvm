fn load(_env: rustler::Env<'_>, _load_info: rustler::Term<'_>) -> bool {
    rustler::thread::is_scheduler_thread()
}

rustler::init!("Elixir.Init.Load", load = load);

fn main() {}
