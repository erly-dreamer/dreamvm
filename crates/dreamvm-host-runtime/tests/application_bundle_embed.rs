//! The embedding facade consumes the same immutable bundle handle as the CLI.

#![cfg(feature = "beam")]

use std::io::{Cursor, Write};

use dreamvm_code_server::{APPLICATION_FILE_MODE, APPLICATION_INDEX_HEADER};
use dreamvm_host_runtime::{
    ApplicationBundle, Dream, DreamConfig, EmbeddedApplication, RuntimeBundle,
};
use sha2::{Digest, Sha256};

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn bundle() -> ApplicationBundle {
    let app = b"{application, embed_probe, [{vsn, \"1.0.0\"}, {modules, [factorial]}]} .";
    let beam = dreamvm_test_fixtures::fixture_bytes("factorial");
    let mut index = format!("{APPLICATION_INDEX_HEADER}\nname=embed_probe\nversion=1.0.0\n");
    for (path, bytes) in [
        ("ebin/embed_probe.app", app.as_slice()),
        ("ebin/factorial.beam", beam),
    ] {
        index.push_str(&format!(
            "file={path}\t{}\t{:o}\t{}\n",
            bytes.len(),
            APPLICATION_FILE_MODE,
            sha256(bytes)
        ));
    }

    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        let options = zip::write::FileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .last_modified_time(zip::DateTime::default())
            .unix_permissions(APPLICATION_FILE_MODE);
        for (path, bytes) in [
            (".dreamvm/index", index.as_bytes()),
            ("ebin/embed_probe.app", app.as_slice()),
            ("ebin/factorial.beam", beam),
        ] {
            zip.start_file(path, options).unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap();
    }

    let application = EmbeddedApplication::from_zip_bytes("embed_probe", "1.0.0", archive).unwrap();
    ApplicationBundle::new([application]).unwrap()
}

#[test]
fn dream_config_loads_a_module_from_an_immutable_bundle() {
    let runtime = RuntimeBundle::otp(otp_zip(), bundle()).unwrap();
    let dream = Dream::start(DreamConfig::new().runtime_bundle(runtime)).unwrap();
    let result: i64 = dream
        .node()
        .eval_blocking("factorial", "fact", &[5_i64])
        .unwrap();
    assert_eq!(result, 120);
    dream.stop();
}

fn otp_zip() -> Vec<u8> {
    let mut archive = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(Cursor::new(&mut archive));
        zip.start_file(
            "lib/kernel-1/ebin/kernel.beam",
            zip::write::FileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"unused fixture module").unwrap();
        zip.finish().unwrap();
    }
    archive
}
