use dreamvm_host_runtime::{ExitReason, ProcessSpec};
use erly_symbols::Atom;

fn main() {
    let name = Atom::from_utf8(b"worker").unwrap();
    let spec = ProcessSpec::async_task(name, |_ctx| async { Ok::<(), ExitReason>(()) });
    let _ = spec.stack_size(64 * 1024);
}
