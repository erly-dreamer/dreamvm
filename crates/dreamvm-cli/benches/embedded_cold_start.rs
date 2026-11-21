// Criterion benchmark: integrated disk and embedded OTP startup on `CoreVm`.
//
// Run the bench with an OTP-only runtime payload:
//
//   cargo bench -p dreamvm-cli --bench embedded_cold_start \
//     --no-default-features --features embedded-otp
//
// The rows boot through OTP's `init:boot/1` to an `-eval` halt:
//
// - `cold_start_integrated/disk_otp_boot_to_ready` boots from the selected
//   installation's `lib` directory.
// - `cold_start_integrated/embedded_otp_bundle_construct` constructs and
//   validates a `RuntimeBundle` from the exact OTP ZIP compiled into this
//   benchmark by `dreamvm-cli`'s production build script.
// - `cold_start_integrated/embedded_otp_boot_to_ready_image_disabled` boots the
//   production-default raw archive from the same executable, with no BootImage
//   attached. No build produces a BootImage, so the historical image-enabled
//   `embedded_otp_boot_to_ready` row is not measured.
//
// `BatchSize::PerIteration` makes Criterion end each measurement before it
// drops the returned `Vm`, so VM teardown is outside the boot rows.

#![allow(missing_docs)]

use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm::{CodePath, Vm};
use dreamvm_cli::{ApplicationBundle, RuntimeBundle, RuntimeProfile, compiled_runtime_bundle};
use dreamvm_core_code::EMBEDDED_OTP_ROOT;
use dreamvm_test_toolchain::OtpInstallation;

fn embedded_otp_bundle_without_image() -> RuntimeBundle {
    compiled_runtime_bundle(RuntimeProfile::Otp, ApplicationBundle::empty())
        .expect("the benchmark must be built with embedded OTP and without embedded Elixir")
}

/// The code path a runtime bundle's OTP archive serves.
fn runtime_bundle(bundle: RuntimeBundle) -> CodePath {
    let archive = bundle
        .otp_archive()
        .expect("the OTP profile must contain an OTP archive");
    let mut code_path = CodePath::from_dirs(archive.lib_ebin_dirs());
    bundle.register_archives(&mut code_path);
    code_path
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

    // Validate the production default before Criterion starts.
    let production = embedded_otp_bundle_without_image();
    assert!(
        !production.has_otp_boot_image(),
        "the production bundle must leave any BootImage detached"
    );

    let disk_bindir = otp
        .root()
        .join(format!("erts-{}", dreamvm_config::PINNED_ERTS_VERSION))
        .join("bin");
    // The embedded root's port programs are written to a cache directory once, before timing.
    let embedded_bindir =
        dreamvm_core_code::otp_bindir(Path::new(EMBEDDED_OTP_ROOT), production.otp_archive())
            .expect("the embedded OTP archive must provide its bindir");

    let mut group = c.benchmark_group("cold_start_integrated");
    group.sample_size(10);

    group.bench_function("disk_otp_boot_to_ready", |b| {
        b.iter_batched(
            || disk_ebins.clone(),
            |ebins| {
                let mut vm = Vm::new();
                vm.configure_code_path(CodePath::from_dirs(ebins));
                boot_to_halt(&mut vm, otp.root(), &disk_bindir);
                vm
            },
            BatchSize::PerIteration,
        );
    });

    group.bench_function("embedded_otp_bundle_construct", |b| {
        b.iter(|| black_box(embedded_otp_bundle_without_image()));
    });

    group.bench_function("embedded_otp_boot_to_ready_image_disabled", |b| {
        b.iter_batched(
            || runtime_bundle(production.clone()),
            |code_path| {
                let mut vm = Vm::new();
                vm.configure_code_path(code_path);
                boot_to_halt(&mut vm, Path::new(EMBEDDED_OTP_ROOT), &embedded_bindir);
                vm
            },
            BatchSize::PerIteration,
        );
    });

    group.finish();
}

/// Boots through OTP's `init:boot/1` with the `no_dot_erlang` script and halts from
/// `-eval`: the boot script, `init`'s argument handling and its start instructions.
/// `bindir` is the `-bindir` `erl` passes for `root`.
fn boot_to_halt(vm: &mut Vm, root: &Path, bindir: &Path) {
    let root = root.to_string_lossy();
    let args: Vec<String> = [
        "-root".to_owned(),
        root.to_string(),
        "-bindir".to_owned(),
        bindir.to_string_lossy().into_owned(),
        "-progname".to_owned(),
        "erl".to_owned(),
        "-boot".to_owned(),
        format!("{root}/bin/no_dot_erlang"),
        "-noshell".to_owned(),
        "-eval".to_owned(),
        "halt().".to_owned(),
    ]
    .into();
    vm.set_init_args(
        vec![("root".to_owned(), vec![vec![root.to_string()]])],
        Vec::new(),
    );
    vm.boot_through_init(&args).expect("boot through init");
    let halted = vm
        .park_daemon_until_halt_or_stop(&AtomicBool::new(false))
        .expect("run to halt");
    let slogan = vm.code_server().take_halt_slogan();
    assert_eq!(
        halted,
        Some(0),
        "OTP must boot to its -eval halt: {slogan:?}"
    );
}

criterion_group!(benches, bench_integrated_cold_start);
criterion_main!(benches);
