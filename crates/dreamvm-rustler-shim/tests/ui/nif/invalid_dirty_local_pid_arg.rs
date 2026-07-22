rustler::init!("Elixir.Nif.InvalidDirtyLocalPidArg");

#[rustler::nif(schedule = "DirtyCpu")]
fn dirty_pid(pids: Option<Vec<rustler::LocalPid>>) -> usize {
    pids.map_or(0, |pids| pids.len())
}

fn main() {}
