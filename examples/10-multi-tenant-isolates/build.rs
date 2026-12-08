#![forbid(unsafe_code)]

use dreamvm_build::toolchain::resolve_erlc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = "beam/tenant_rules.erl";
    println!("cargo:rerun-if-changed={source}");
    let status = resolve_erlc()?
        .command()
        .arg("-o")
        .arg(std::env::var("OUT_DIR")?)
        .arg(source)
        .status()?;
    if !status.success() {
        return Err(format!("compiling {source} failed with {status}").into());
    }
    Ok(())
}
