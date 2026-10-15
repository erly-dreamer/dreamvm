//! Fixed-work qualification of the original resident relationship-trace query.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::relationship_trace_query_benchmark();
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    eprintln!("relationship trace query qualification requires Linux without loom");
    std::process::exit(2);
}
