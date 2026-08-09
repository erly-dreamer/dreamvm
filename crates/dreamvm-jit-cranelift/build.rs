//! Capture a canonical, path-free identity for diagnostic corpus builds.

use std::path::Path;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    emit_repository_rerun_paths();
    emit_optional("DREAMVM_NATIVE_TEXT_SOURCE_REVISION", source_revision());
    emit_optional("DREAMVM_NATIVE_TEXT_SOURCE_DIRTY", source_dirty());

    let rustc = rustc_identity();
    emit_optional("DREAMVM_NATIVE_TEXT_RUSTC_RELEASE", rustc.release);
    emit_optional("DREAMVM_NATIVE_TEXT_RUSTC_COMMIT_HASH", rustc.commit_hash);
    emit_optional("DREAMVM_NATIVE_TEXT_RUSTC_HOST", rustc.host);
    emit_optional(
        "DREAMVM_NATIVE_TEXT_BUILD_PROFILE",
        environment_build_token("PROFILE"),
    );
    emit_optional(
        "DREAMVM_NATIVE_TEXT_TARGET_TRIPLE",
        environment_build_token("TARGET"),
    );
}

fn emit_repository_rerun_paths() {
    for arguments in [
        &["rev-parse", "--show-toplevel"][..],
        &["rev-parse", "--git-path", "HEAD"][..],
        &["rev-parse", "--git-path", "index"][..],
    ] {
        if let Some(path) = git_line(arguments) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}

fn emit_optional(name: &str, value: Option<String>) {
    if let Some(value) = value {
        println!("cargo:rustc-env={name}={value}");
    }
}

fn manifest_directory() -> Option<String> {
    std::env::var("CARGO_MANIFEST_DIR").ok()
}

fn source_revision() -> Option<String> {
    git_line(&["rev-parse", "--verify", "HEAD"]).and_then(|revision| normalized_revision(&revision))
}

fn source_dirty() -> Option<String> {
    let directory = manifest_directory()?;
    let output = Command::new("git")
        .args(["status", "--porcelain=v1", "--untracked-files=normal"])
        .current_dir(Path::new(&directory))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(if output.stdout.is_empty() {
        "clean".to_owned()
    } else {
        "dirty".to_owned()
    })
}

fn git_line(arguments: &[&str]) -> Option<String> {
    let directory = manifest_directory()?;
    let output = Command::new("git")
        .args(arguments)
        .current_dir(Path::new(&directory))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    if value.is_empty()
        || value
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b'\0')
    {
        return None;
    }
    Some(value.to_owned())
}

#[derive(Default)]
struct RustcIdentity {
    release: Option<String>,
    commit_hash: Option<String>,
    host: Option<String>,
}

fn rustc_identity() -> RustcIdentity {
    let Some(rustc) = std::env::var_os("RUSTC") else {
        return RustcIdentity::default();
    };
    let Ok(output) = Command::new(rustc).arg("-vV").output() else {
        return RustcIdentity::default();
    };
    if !output.status.success() {
        return RustcIdentity::default();
    }
    let Ok(output) = String::from_utf8(output.stdout) else {
        return RustcIdentity::default();
    };
    let field = |name: &str| {
        output
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| normalized_build_token(value.trim()))
    };
    RustcIdentity {
        release: field("release: "),
        commit_hash: output
            .lines()
            .find_map(|line| line.strip_prefix("commit-hash: "))
            .and_then(|value| normalized_revision(value.trim())),
        host: field("host: "),
    }
}

fn environment_build_token(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .and_then(|value| normalized_build_token(&value))
}

fn normalized_revision(value: &str) -> Option<String> {
    if !matches!(value.len(), 40 | 64) || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(value.to_ascii_lowercase())
}

fn normalized_build_token(value: &str) -> Option<String> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
    {
        return None;
    }
    Some(value.to_owned())
}
