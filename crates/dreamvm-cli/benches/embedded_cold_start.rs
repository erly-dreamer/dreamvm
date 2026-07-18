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
// The three stable rows share the public `Vm::start_blocking` readiness
// boundary:
//
// - `cold_start_integrated/disk_otp_boot_to_ready` starts kernel and stdlib
//   from the selected installation's `lib` directory.
// - `cold_start_integrated/embedded_otp_bundle_construct` constructs and
//   validates a `RuntimeBundle` from the exact OTP ZIP compiled into this
//   benchmark by `dreamvm-cli`'s production build script.
// - `cold_start_integrated/embedded_otp_boot_to_ready` starts kernel and stdlib
//   from that bundle. Bundle construction is batched setup and is not timed.
//
// `BatchSize::PerIteration` makes Criterion end each measurement before it
// drops the returned `Vm`, so VM teardown is outside both boot rows.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_cli::{ApplicationBundle, RuntimeProfile, compiled_runtime_bundle};
use dreamvm_native::embed::{Vm, VmConfig};
use dreamvm_test_toolchain::OtpInstallation;

fn embedded_otp_bundle() -> dreamvm_cli::RuntimeBundle {
    compiled_runtime_bundle(RuntimeProfile::Otp, ApplicationBundle::empty())
        .expect("the benchmark must be built with embedded OTP and without embedded Elixir")
}

fn is_otp_only_build() -> bool {
    cfg!(feature = "embedded-otp") && !cfg!(feature = "embedded-elixir")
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

    // Validate the compiled archive before Criterion starts so a bad build
    // fails as a prerequisite rather than becoming a timing sample.
    let archive = embedded_otp_bundle();
    let otp_archive = archive
        .otp_archive()
        .expect("the OTP profile must contain an OTP archive");
    eprintln!(
        "DREAM_COLD_START_PROVENANCE {{\"kind\":\"embedded_otp\",\
         \"archive_sha256\":\"{}\",\"archive_bytes\":{},\"ebin_dirs\":{}}}",
        otp_archive.sha256(),
        otp_archive.blob_len(),
        otp_archive.lib_ebin_dirs().len(),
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

    group.finish();
}

criterion_group!(benches, bench_integrated_cold_start);
criterion_main!(benches);
