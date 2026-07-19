#[allow(unsafe_code)]
fn load(env: rustler::Env<'_>, _load_info: rustler::Term<'_>) -> bool {
    let safe = env.binary_to_term(&[131, 97, 42]).is_some();
    let trusted = unsafe { env.binary_to_term_trusted(&[131, 97, 42]) }.is_some();
    rustler::thread::is_scheduler_thread() && safe && trusted
}

rustler::init!("Elixir.Init.Load", load = load);

fn main() {}
