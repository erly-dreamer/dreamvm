use std::{env, error::Error, fs, path::PathBuf, process::Command};

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed=gleam/src");
    println!("cargo:rerun-if-changed=gleam/gleam.toml");
    println!("cargo:rerun-if-changed=gleam/manifest.toml");
    println!("cargo:rerun-if-changed=beam");
    let gleam = Command::new("gleam")
        .arg("build")
        .current_dir("gleam")
        .output()?;
    if !gleam.status.success() {
        return Err(format!(
            "gleam build failed: {}",
            String::from_utf8_lossy(&gleam.stderr)
        )
        .into());
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    let root = out.join("gleam_counter");
    let ebin = root.join("ebin");
    fs::create_dir_all(&ebin)?;
    let compile = Command::new("erlc")
        .args(["+deterministic", "-Werror", "-o"])
        .arg(&ebin)
        .args(["beam/gleam_counter_app.erl", "beam/gleam_counter_sup.erl"])
        .output()?;
    if !compile.status.success() {
        return Err(format!(
            "erlc failed: {}{}",
            String::from_utf8_lossy(&compile.stdout),
            String::from_utf8_lossy(&compile.stderr)
        )
        .into());
    }
    fs::copy("beam/gleam_counter.app", ebin.join("gleam_counter.app"))?;
    for (name, application) in [
        ("gleam_counter", root),
        (
            "gleam_service",
            PathBuf::from("gleam/build/dev/erlang/gleam_service"),
        ),
    ] {
        let bytes = dreamvm_build::pack_application(name, "0.1.0", &application)?;
        fs::write(out.join(format!("{name}.zip")), bytes)?;
    }
    Ok(())
}
