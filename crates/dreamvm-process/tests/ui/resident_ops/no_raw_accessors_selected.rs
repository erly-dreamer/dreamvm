use dreamvm_process::ResidentOps;
use dreamvm_term::Pid;

fn recover_raw_authority(residents: &mut ResidentOps<'_, '_>, pid: &Pid) {
    let _ = residents.table();
    let _ = residents.process_table_mut();
    let _ = residents.get(pid);
    let _ = residents.get_mut(pid);
    let _ = residents.timers_mut();
    let _ = residents.pending_spawns_mut();
    let _ = residents.iter();
    let _ = residents.run_queue();
    let _ = residents.home_directory();
    let _ = residents.route_directory();
}

fn main() {}
