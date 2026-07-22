// Criterion benchmark: integrated disk and embedded OTP startup.
//
// This is maintainer measurement instrumentation. It does not define a public
// startup guarantee or replace the historical low-level rows in
// `crates/dreamvm/benches/cold_start.rs`.
//
// Run the bench with an OTP-only runtime payload so bundle construction
// validates exactly one production archive and both boot rows start the same
// base applications:
//
//   cargo bench -p dreamvm-cli --bench embedded_cold_start \
//     --no-default-features --features unsafe-arena,embedded-otp
//
// The four stable rows share the public `Vm::start_blocking` readiness
// boundary:
//
// - `cold_start_integrated/disk_otp_boot_to_ready` starts kernel and stdlib
//   from the selected installation's `lib` directory.
// - `cold_start_integrated/embedded_otp_bundle_construct` constructs and
//   validates a `RuntimeBundle` from the exact OTP ZIP compiled into this
//   benchmark by `dreamvm-cli`'s production build script, then explicitly
//   attaches the dormant BootImage to preserve this historical row's meaning.
// - `cold_start_integrated/embedded_otp_boot_to_ready` starts kernel and stdlib
//   from that image-enabled comparison bundle. Bundle construction is batched
//   setup and is not timed.
// - `cold_start_integrated/embedded_otp_boot_to_ready_image_disabled` starts
//   the production-default raw archive from the same executable without an
//   image attachment.
//
// `BatchSize::PerIteration` makes Criterion end each measurement before it
// drops the returned `Vm`, so VM teardown is outside both boot rows.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_boot_image::{BootImage, DecodeLimits};
use dreamvm_cli::{ApplicationBundle, RuntimeProfile, compiled_runtime_bundle};
use dreamvm_native::embed::{Vm, VmConfig};
use dreamvm_test_toolchain::OtpInstallation;
use sha2::{Digest, Sha256};

static EMBEDDED_OTP_BOOT_IMAGE: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/embedded_boot_image.bin"));

fn embedded_otp_bundle_without_image() -> dreamvm_cli::RuntimeBundle {
    compiled_runtime_bundle(RuntimeProfile::Otp, ApplicationBundle::empty())
        .expect("the benchmark must be built with embedded OTP and without embedded Elixir")
}

fn embedded_otp_bundle() -> dreamvm_cli::RuntimeBundle {
    embedded_otp_bundle_without_image()
        .with_otp_boot_image(
            EMBEDDED_OTP_BOOT_IMAGE,
            dreamvm_interp::pinned_otp_version(),
        )
        .expect("the historical enabled row requires the compiled OTP image")
}

fn is_otp_only_build() -> bool {
    cfg!(feature = "embedded-otp") && !cfg!(feature = "embedded-elixir")
}

fn build_stat(name: &str, value: Option<&str>) -> u64 {
    value
        .unwrap_or_else(|| panic!("build script did not emit {name}"))
        .parse()
        .unwrap_or_else(|error| panic!("build script emitted invalid {name}: {error}"))
}

fn bench_integrated_cold_start(c: &mut Criterion) {
    assert!(
        is_otp_only_build(),
        "embedded_cold_start requires --no-default-features \
         --features unsafe-arena,embedded-otp"
    );

    let otp = OtpInstallation::discover().unwrap_or_else(|error| {
        panic!(
            "embedded_cold_start requires the mise.toml-pinned OTP root through \
             DREAM_OTP_ROOT: {error}"
        )
    });
    otp.ebin_dirs()
        .expect("the selected OTP root must contain application ebin directories");
    let otp_lib = otp.root().join("lib");

    // Validate both the production default and the explicit historical
    // counterfactual before Criterion starts so a bad build fails as a
    // prerequisite rather than becoming a timing sample.
    let production = embedded_otp_bundle_without_image();
    assert!(
        !production.has_otp_boot_image(),
        "the production bundle must leave the compiled image detached"
    );
    let archive = embedded_otp_bundle();
    assert!(
        archive.has_otp_boot_image(),
        "the enabled counterfactual must carry the compiled image"
    );
    assert!(
        !embedded_otp_bundle_without_image().has_otp_boot_image(),
        "the production row must use only the raw archive"
    );
    let otp_archive = archive
        .otp_archive()
        .expect("the OTP profile must contain an OTP archive");
    let Some(source) = option_env!("DREAM_EMBED_OTP_ZIP_SOURCE") else {
        panic!("build script must identify the embedded OTP archive source");
    };
    let Some(policy) = option_env!("DREAM_EMBED_OTP_ZIP_POLICY") else {
        panic!("build script must identify the embedded OTP ZIP policy");
    };
    let stored_entries = build_stat(
        "DREAM_EMBED_OTP_ZIP_STORED_ENTRIES",
        option_env!("DREAM_EMBED_OTP_ZIP_STORED_ENTRIES"),
    );
    let stored_compressed_bytes = build_stat(
        "DREAM_EMBED_OTP_ZIP_STORED_COMPRESSED_BYTES",
        option_env!("DREAM_EMBED_OTP_ZIP_STORED_COMPRESSED_BYTES"),
    );
    let stored_uncompressed_bytes = build_stat(
        "DREAM_EMBED_OTP_ZIP_STORED_UNCOMPRESSED_BYTES",
        option_env!("DREAM_EMBED_OTP_ZIP_STORED_UNCOMPRESSED_BYTES"),
    );
    let deflated_entries = build_stat(
        "DREAM_EMBED_OTP_ZIP_DEFLATED_ENTRIES",
        option_env!("DREAM_EMBED_OTP_ZIP_DEFLATED_ENTRIES"),
    );
    let deflated_compressed_bytes = build_stat(
        "DREAM_EMBED_OTP_ZIP_DEFLATED_COMPRESSED_BYTES",
        option_env!("DREAM_EMBED_OTP_ZIP_DEFLATED_COMPRESSED_BYTES"),
    );
    let deflated_uncompressed_bytes = build_stat(
        "DREAM_EMBED_OTP_ZIP_DEFLATED_UNCOMPRESSED_BYTES",
        option_env!("DREAM_EMBED_OTP_ZIP_DEFLATED_UNCOMPRESSED_BYTES"),
    );
    let boot_image = BootImage::decode(EMBEDDED_OTP_BOOT_IMAGE.to_vec(), DecodeLimits::default())
        .expect("the benchmark's embedded boot image must decode");
    let boot_image_sha256 = format!("{:x}", Sha256::digest(EMBEDDED_OTP_BOOT_IMAGE));
    eprintln!(
        "DREAM_COLD_START_PROVENANCE {{\"kind\":\"embedded_otp\",\
         \"archive_sha256\":\"{}\",\"archive_bytes\":{},\"ebin_dirs\":{},\
         \"boot_image\":{{\"sha256\":\"{}\",\"bytes\":{},\"modules\":{}}},\
         \"production_boot_image_attached\":false,\
         \"enabled_row_activation\":\"DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE\",\
         \"archive_source\":\"{}\",\"zip_policy\":\"{}\",\
         \"stored\":{{\"entries\":{},\"compressed_bytes\":{},\"uncompressed_bytes\":{}}},\
         \"deflated\":{{\"entries\":{},\"compressed_bytes\":{},\"uncompressed_bytes\":{}}}}}",
        otp_archive.sha256(),
        otp_archive.blob_len(),
        otp_archive.lib_ebin_dirs().len(),
        boot_image_sha256,
        EMBEDDED_OTP_BOOT_IMAGE.len(),
        boot_image.modules().count(),
        source,
        policy,
        stored_entries,
        stored_compressed_bytes,
        stored_uncompressed_bytes,
        deflated_entries,
        deflated_compressed_bytes,
        deflated_uncompressed_bytes,
    );

    let mut group = c.benchmark_group("cold_start_integrated");
    group.sample_size(10);

    group.bench_function("disk_otp_boot_to_ready", |b| {
        b.iter_batched(
            || {
                VmConfig::new()
                    .library_dir(otp_lib.clone())
                    .start_application("kernel")
            },
            |config| Vm::start_blocking(config).expect("disk OTP must boot to ready"),
            BatchSize::PerIteration,
        );
    });

    group.bench_function("embedded_otp_bundle_construct", |b| {
        b.iter(|| black_box(embedded_otp_bundle()));
    });

    group.bench_function("embedded_otp_boot_to_ready", |b| {
        b.iter_batched(
            || VmConfig::new().runtime_bundle(embedded_otp_bundle()),
            |config| Vm::start_blocking(config).expect("embedded OTP must boot to ready"),
            BatchSize::PerIteration,
        );
    });

    group.bench_function("embedded_otp_boot_to_ready_image_disabled", |b| {
        b.iter_batched(
            || VmConfig::new().runtime_bundle(embedded_otp_bundle_without_image()),
            |config| Vm::start_blocking(config).expect("raw embedded OTP must boot to ready"),
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

criterion_group!(benches, bench_integrated_cold_start);
criterion_main!(benches);
