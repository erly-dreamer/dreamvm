use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const APPLICATION: &str = "embedded_rules";
const VERSION: &str = "0.1.0";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=beam/embedded_rules.app");
    println!("cargo:rerun-if-changed=beam/order_rules.erl");
    println!("cargo:rerun-if-env-changed=DREAM_ERLC");

    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("Cargo did not set OUT_DIR")?);
    let application_root = output.join(APPLICATION);
    let ebin = application_root.join("ebin");
    if application_root.exists() {
        fs::remove_dir_all(&application_root)?;
    }
    fs::create_dir_all(&ebin)?;

    let erlc = env::var_os("DREAM_ERLC").unwrap_or_else(|| OsString::from("erlc"));
    let compile = Command::new(&erlc)
        .args(["+deterministic", "-Werror", "-o"])
        .arg(&ebin)
        .arg("beam/order_rules.erl")
        .output()
        .map_err(|error| format!("could not run {}: {error}", PathBuf::from(&erlc).display()))?;
    if !compile.status.success() {
        return Err(format!(
            "erlc failed with {}\nstdout:\n{}\nstderr:\n{}",
            compile.status,
            String::from_utf8_lossy(&compile.stdout),
            String::from_utf8_lossy(&compile.stderr)
        )
        .into());
    }

    fs::copy(
        "beam/embedded_rules.app",
        ebin.join("embedded_rules.app"),
    )?;
    let archive = dreamvm_build::pack_application(APPLICATION, VERSION, &application_root)?;
    fs::write(output.join("embedded_rules.zip"), archive)?;
    Ok(())
}
