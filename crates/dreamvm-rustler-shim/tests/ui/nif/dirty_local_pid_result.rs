rustler::init!("Elixir.Nif.DirtyLocalPidResult");

#[rustler::nif(schedule = "DirtyIo")]
fn dirty_pid() -> Result<(i64, rustler::LocalPid), rustler::Error> {
    unreachable!()
}

fn main() {}
