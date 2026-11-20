// Criterion benchmark: integrated disk and embedded OTP startup on `CoreVm`.
//
// Run the bench with an OTP-only runtime payload:
//
//   cargo bench -p dreamvm-cli --bench embedded_cold_start \
//     --no-default-features --features embedded-otp

#![allow(missing_docs)]

use std::collections::HashMap;
use std::hint::black_box;
use std::path::Path;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm::{CodePath, Vm};
use dreamvm_cli::{ApplicationBundle, RuntimeProfile, compiled_runtime_bundle};
use dreamvm_core_code::{EMBEDDED_OTP_ROOT, parse_boot_script};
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
        "embedded_cold_start requires --no-default-features --features embedded-otp"
    );

    let otp = OtpInstallation::discover().unwrap_or_else(|error| {
        panic!(
            "embedded_cold_start requires the mise.toml-pinned OTP root through \
             DREAM_OTP_ROOT: {error}"
        )
    });
    let disk_ebins = otp
        .ebin_dirs()
        .expect("the selected OTP root must contain application ebin directories");
    let disk_boot_bytes = std::fs::read(otp.root().join("bin/no_dot_erlang.boot"))
        .expect("read no_dot_erlang.boot from disk OTP");
    let disk_script = parse_boot_script(&disk_boot_bytes).expect("parse disk no_dot_erlang.boot");

    let production = embedded_otp_bundle();
    let otp_archive = production
        .otp_archive()
        .expect("the OTP profile must contain an OTP archive")
        .clone();
    let embedded_boot_bytes = otp_archive
        .read_file(&Path::new(EMBEDDED_OTP_ROOT).join("bin/no_dot_erlang.boot"))
        .expect("embedded OTP carries bin/no_dot_erlang.boot");
    let embedded_script =
        parse_boot_script(&embedded_boot_bytes).expect("parse embedded no_dot_erlang.boot");

    let mut group = c.benchmark_group("cold_start_integrated");
    group.sample_size(10);

    group.bench_function("disk_otp_boot_to_ready", |b| {
        b.iter_batched(
            || (disk_ebins.clone(), disk_script.clone()),
            |(ebins, script)| {
                let mut vm = Vm::new();
                vm.configure_code_path(CodePath::from_dirs(ebins));
                vm.ensure_init_relay_before_boot()
                    .expect("init relay bring-up");
                vm.run_boot_script(
                    &script,
                    Some(otp.root()),
                    &HashMap::new(),
                    false,
                    Some(true),
                )
                .expect("disk OTP must boot to ready");
                vm
            },
            BatchSize::PerIteration,
        );
    });

    group.bench_function("embedded_otp_bundle_construct", |b| {
        b.iter(|| black_box(embedded_otp_bundle()));
    });

    group.bench_function("embedded_otp_boot_to_ready", |b| {
        b.iter_batched(
            || (otp_archive.clone(), embedded_script.clone()),
            |(archive, script)| {
                let mut vm = Vm::new();
                let mut cp = CodePath::from_dirs(archive.lib_ebin_dirs());
                cp.add_embedded_archive(archive);
                vm.configure_code_path(cp);
                vm.ensure_init_relay_before_boot()
                    .expect("init relay bring-up");
                vm.run_boot_script(
                    &script,
                    Some(Path::new(EMBEDDED_OTP_ROOT)),
                    &HashMap::new(),
                    false,
                    Some(true),
                )
                .expect("embedded OTP must boot to ready");
                vm
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

criterion_group!(benches, bench_integrated_cold_start);
criterion_main!(benches);
