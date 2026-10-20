use std::sync::Arc;

use dreamvm_process::{DirectoryGeneration, PidDirectory};
use dreamvm_term::Pid;

fn close_by_observation(directory: &Arc<PidDirectory>, pid: &Pid, generation: DirectoryGeneration) {
    let _ = directory.claim_resident_close(pid, generation);
}

fn main() {}
