use dreamvm::embed::VmConfig;

fn main() {
    let _ = VmConfig::new().has_runtime_service();
}
