fn main() -> Result<(), Box<dyn std::error::Error>> {
    dreamvm_build::ErlangApp::new("embedded_rules", "0.1.0")
        .source("beam/order_rules.erl")
        .app_file("beam/embedded_rules.app")
        .pack_to_out_dir("embedded_rules.zip")?;
    Ok(())
}
