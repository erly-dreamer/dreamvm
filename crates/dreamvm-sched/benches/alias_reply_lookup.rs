//! Fixed-work preparation of local alias replies.
#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    dreamvm_sched::alias_reply_lookup_benchmark();
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    eprintln!("alias lookup comparison requires Linux without loom");
    std::process::exit(2);
}
