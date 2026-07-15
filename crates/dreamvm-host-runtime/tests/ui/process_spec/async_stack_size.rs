use dreamvm_host_runtime::{ExitReason, ProcessSpec};
use erly_symbols::Atom;

fn main() {
    let name = Atom::from_utf8(b"worker").unwrap();
    let spec = ProcessSpec::async_task(|_ctx| async { Ok::<(), ExitReason>(()) }).registered(name);
    let _ = spec.stack_size(64 * 1024);
}
