use std::convert::Infallible;

use dreamvm_native::embed::VmConfig;

fn main() {
    let _ = VmConfig::new()
        .with_runtime_service_factory(|_, _| Ok::<(), Infallible>(()));
}
