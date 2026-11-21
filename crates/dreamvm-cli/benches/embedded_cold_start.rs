// Criterion benchmark: integrated disk and embedded OTP startup on `CoreVm`.
//
// Run the bench with an OTP-only runtime payload:
//
//   cargo bench -p dreamvm-cli --bench embedded_cold_start \
//     --no-default-features --features embedded-otp

#![allow(missing_docs)]

use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm::{CodePath, Vm};
use dreamvm_cli::{ApplicationBundle, RuntimeProfile, compiled_runtime_bundle};
use dreamvm_core_code::EMBEDDED_OTP_ROOT;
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

    let production = embedded_otp_bundle();
    let otp_archive = production
        .otp_archive()
        .expect("the OTP profile must contain an OTP archive")
        .clone();

    let mut group = c.benchmark_group("cold_start_integrated");
    group.sample_size(10);

    group.bench_function("disk_otp_boot_to_ready", |b| {
        b.iter_batched(
            || disk_ebins.clone(),
            |ebins| {
                let mut vm = Vm::new();
                vm.configure_code_path(CodePath::from_dirs(ebins));
                boot_to_halt(&mut vm, otp.root());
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
            || otp_archive.clone(),
            |archive| {
                let mut vm = Vm::new();
                let mut cp = CodePath::from_dirs(archive.lib_ebin_dirs());
                cp.add_embedded_archive(archive);
                vm.configure_code_path(cp);
                boot_to_halt(&mut vm, Path::new(EMBEDDED_OTP_ROOT));
                vm
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

/// Boots through OTP's `init:boot/1` with the `no_dot_erlang` script and halts from
/// `-eval`: the boot script, `init`'s argument handling and its start instructions.
fn boot_to_halt(vm: &mut Vm, root: &Path) {
    let root = root.to_string_lossy();
    let args: Vec<String> = [
        "-root".to_owned(),
        root.to_string(),
        "-bindir".to_owned(),
        format!("{root}/erts-{}/bin", dreamvm_config::PINNED_ERTS_VERSION),
        "-progname".to_owned(),
        "erl".to_owned(),
        "-boot".to_owned(),
        format!("{root}/bin/no_dot_erlang"),
        "-noshell".to_owned(),
        "-eval".to_owned(),
        "halt().".to_owned(),
    ]
    .into();
    vm.boot_through_init(&args).expect("boot through init");
    let halted = vm
        .park_daemon_until_halt_or_stop(&AtomicBool::new(false))
        .expect("run to halt");
    assert_eq!(halted, Some(0), "OTP must boot to its -eval halt");
}

criterion_group!(benches, bench_integrated_cold_start);
criterion_main!(benches);
