//! Tight-loop profiler for `Process::new` -- isolates the per-spawn cost
//! without criterion/rayon harness overhead. Run under `perf record` to
//! attribute cycles; not a benchmark (no measurement), just a hot loop.
//!
//! `cargo build --release --example spawn_new_loop -p dreamvm-process`
//! then `perf record -F 999 -g -- <bin>`.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{Process, SpawnOpts};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::VmIdentityDomain;

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn main() {
    let batch: u32 = 4096;
    let iters = 2000;
    let mut sink: u64 = 0;
    let domain = VmIdentityDomain::new();
    for _ in 0..iters {
        let v: Vec<Process> = (0..batch)
            .map(|i| {
                let pid = domain
                    .mint_pid(1, i)
                    .expect("profiled pid fields are valid");
                Process::new(domain.clone(), pid, SpawnOpts::default())
            })
            .collect();
        sink = sink.wrapping_add(v.len() as u64);
        // drop v here
    }
    std::hint::black_box(sink);
}

#[cfg(feature = "term-heap-kernel-migration")]
fn main() {}
