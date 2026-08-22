//! Source boundary for destination-aware MagicRef transfer compatibility.

use std::fs;
use std::path::{Path, PathBuf};

fn rust_sources(root: &Path, output: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("source directory") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            rust_sources(&path, output);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            output.push(path);
        }
    }
}

#[test]
fn magic_reference_transfer_stays_safe_narrow_and_destination_aware() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let transfer = fs::read_to_string(manifest.join("src/transfer.rs")).expect("transfer source");
    let magic = fs::read_to_string(manifest.join("src/magic.rs")).expect("magic source");
    let tagged = fs::read_to_string(manifest.join("src/tagged.rs")).expect("tagged source");
    let differential =
        fs::read_to_string(manifest.join("tests/magic_reference_transfer_differential.rs"))
            .expect("MagicRef differential source");

    assert_eq!(
        transfer
            .matches(".save_reference(&prepared.reference)")
            .count(),
        1,
        "one deferred terminal save loop owns cross-VM transfer publication"
    );
    assert_eq!(
        transfer.matches("source_payload.same_shell(").count(),
        1,
        "one release-build locus pairing check consumes the private shell seam"
    );
    assert_eq!(
        transfer.matches("recover_magic_reference(").count(),
        0,
        "direct transfer must not internalize or recover External references"
    );
    assert_eq!(
        magic.matches("pub(crate) fn same_shell(").count(),
        1,
        "the payload shell invariant remains crate-private"
    );
    assert_eq!(
        tagged.matches("take_magic_reference").count(),
        0,
        "MagicRef transfer adds no tagged extraction or unsafe boundary"
    );
    assert_eq!(
        transfer.matches("unsafe {").count(),
        0,
        "MagicRef transfer remains safe Rust"
    );
    let transfer_body = transfer
        .split("fn transfer_term_to_vm(")
        .nth(1)
        .expect("transfer implementation");
    let unchanged = transfer_body
        .find("return Ok(input.into_inner())")
        .expect("unchanged exact return");
    let reserve = transfer_body
        .find("context.reserve_magic_preparation")
        .expect("exact Magic census reserve");
    let prepare = transfer_body
        .find("context.prepare_magic_census")
        .expect("contained Magic census preparation");
    let consume = transfer_body
        .find("ContainedTransferBuild::new(input.into_inner())")
        .expect("owned consuming rebuild");
    assert!(
        unchanged < reserve && reserve < prepare && prepare < consume,
        "unchanged return, exact reserve, contained census, and input consume stay ordered"
    );
    let candidate = transfer_body
        .find("ContainedTransferTerm::new(build.values.pop()")
        .expect("contained complete candidate");
    let saves = transfer_body
        .find("context.publish_magic_saves()")
        .expect("deferred save publication");
    let publish = transfer_body
        .find("Ok(candidate.into_inner())")
        .expect("destination publication");
    assert!(
        candidate < saves && saves < publish,
        "candidate construction, save publication, and destination return stay ordered"
    );
    for required in [
        "erpc:call",
        "peer:random_name",
        "ets:match_spec_compile",
        "{true,false,true,true}",
    ] {
        assert!(
            differential.contains(required),
            "the pinned OTP peer oracle must retain {required}"
        );
    }

    let mut sources = Vec::new();
    rust_sources(&manifest.join("src"), &mut sources);
    let same_shell_consumers: Vec<_> = sources
        .into_iter()
        .filter(|path| {
            fs::read_to_string(path).is_ok_and(|source| {
                source
                    .split("#[cfg(test)]\nmod tests")
                    .next()
                    .expect("production source prefix")
                    .contains(".same_shell(")
            })
        })
        .collect();
    assert_eq!(
        same_shell_consumers,
        vec![manifest.join("src/transfer.rs")],
        "only destination-aware transfer may pair private MagicPayload shells"
    );
    let storage = fs::read_to_string(manifest.join("src/execution_word/region_set/storage.rs"))
        .expect("B5 storage source");
    let (_, storage_tests) = storage
        .split_once("#[cfg(test)]\nmod tests")
        .expect("B5 test boundary");
    assert_eq!(
        storage_tests.matches(".same_shell(").count(),
        10,
        "private B5 and Fragment tests, including canonical FlatMap value copy, compare exact MagicPayload shells without granting production authority"
    );
    let native_resource = fs::read_to_string(workspace_path(
        manifest,
        "crates/dreamvm-resources/src/native_resource.rs",
    ))
    .expect("native resource source");
    assert_eq!(
        native_resource
            .matches("dreamvm_term::MagicPayload::with_save_hook(")
            .count(),
        1,
        "one native-resource payload factory supplies the production save hook"
    );
}

fn workspace_path(manifest: &Path, relative: &str) -> PathBuf {
    manifest
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .join(relative)
}
