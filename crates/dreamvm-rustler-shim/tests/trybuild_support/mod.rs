//! Bridge Cargo 1.100's build-dir v2 fingerprint layout for `trybuild`.
//!
//! `trybuild` 1.0.116 discovers non-default `--features` by walking two parent
//! directories up from `env::args_os().next()` and scanning
//! `.fingerprint/*-<hash>/*.json`. Under Cargo 1.100's build-dir layout, the
//! test binary lives at `<profile>/build/<pkg>/<hash>/out/<test>-<hash>` and
//! its unit metadata lives at `<profile>/build/<pkg>/<hash>/fingerprint/*.json`.
//! Staging that JSON under `<profile>/build/<pkg>/<hash>/.fingerprint/` lets
//! `trybuild` forward active Cargo features (`serde`, `big_integer`, etc.).

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;

pub fn new_test_cases() -> trybuild::TestCases {
    let _ = stage_unit_fingerprint();
    trybuild::TestCases::new()
}

fn stage_unit_fingerprint() -> Option<()> {
    let binary = PathBuf::from(env::args_os().next()?);
    let stem = binary.file_stem()?.to_str()?;
    let (_, hash) = stem.rsplit_once('-')?;
    if hash.len() != 16 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let unit_dir = binary.parent()?.parent()?;
    let v2_fingerprint_dir = unit_dir.join("fingerprint");
    if !v2_fingerprint_dir.is_dir() {
        return None;
    }
    let mut json_files = fs::read_dir(&v2_fingerprint_dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension() == Some(OsStr::new("json")));
    let json_source = json_files.next()?;
    if json_files.next().is_some() {
        return None;
    }
    let legacy_dir = unit_dir.join(".fingerprint").join(format!("unit-{hash}"));
    fs::create_dir_all(&legacy_dir).ok()?;
    let dest = legacy_dir.join("unit.json");
    let tmp = legacy_dir.join(format!("unit.{}.tmp", std::process::id()));
    fs::copy(&json_source, &tmp).ok()?;
    fs::rename(&tmp, &dest).ok()?;
    Some(())
}
