use dreamvm_native::embed::VmConfig;

fn main() {
    let _ = VmConfig::new().has_runtime_service();
}
