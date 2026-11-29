// Compile the tenant rules with `erlc` and pack them into one archive that
// src/sandbox_runner.rs embeds with `include_bytes!`.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    dreamvm_build::ErlangApp::new("tenant_rules", "0.1.0")
        .sources(["rules/tenant_promo.erl", "rules/rogue_tenant.erl"])
        .pack_to_out_dir("tenant_rules.zip")?;
    Ok(())
}
