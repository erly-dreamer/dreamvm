//! Consolidated live-OTP integration test binary for `erly-inspect`.

#[cfg(any(feature = "blocking", feature = "tokio", feature = "cluster"))]
pub(crate) fn shared_default_fixture()
-> Option<&'static dreamvm_test_support::otp_harness::OtpFixture> {
    static FIXTURE: std::sync::OnceLock<Option<dreamvm_test_support::otp_harness::OtpFixture>> =
        std::sync::OnceLock::new();
    FIXTURE
        .get_or_init(|| {
            dreamvm_test_support::otp_harness::OtpFixture::start(
                &dreamvm_test_support::otp_harness::OtpNodeSpec::new("inspect_shared"),
            )
        })
        .as_ref()
}

#[cfg(any(feature = "blocking", feature = "tokio", feature = "cluster"))]
pub(crate) fn unique_client_name(prefix: &str) -> String {
    static NEXT_CLIENT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = NEXT_CLIENT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{prefix}_{seq}")
}

/// Compile `source` to BEAM bytes with the fixture's pinned `erlc`, for
/// load requests that carry the object code inline. The source's
/// `-module` attribute must name `module`, which also names the compiled
/// output file. Panics with the compiler stderr when `erlc` fails.
#[cfg(any(feature = "blocking", feature = "tokio"))]
pub(crate) fn compile_beam_bytes(
    fixture: &dreamvm_test_support::otp_harness::OtpFixture,
    module: &str,
    source: &str,
) -> Vec<u8> {
    let tmpdir = tempfile::tempdir().expect("compile tempdir for disposable beam");
    let src_path = tmpdir.path().join(format!("{module}.erl"));
    std::fs::write(&src_path, source).expect("write disposable source");
    let mut cmd = dreamvm_test_support::otp_harness::otp_command_for(fixture.otp_version(), "erlc");
    cmd.arg("+deterministic")
        .arg("-o")
        .arg(tmpdir.path())
        .arg(&src_path);
    let out = cmd.output().expect("spawn pinned erlc");
    assert!(
        out.status.success(),
        "pinned erlc failed for {module}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beam_path = tmpdir.path().join(format!("{module}.beam"));
    std::fs::read(&beam_path).expect("read disposable compiled beam")
}

#[cfg(all(feature = "anchor", feature = "blocking"))]
mod anchor;
#[cfg(all(feature = "anchor", feature = "tokio"))]
mod anchor_tokio;
#[cfg(feature = "blocking")]
mod app_runtime_blocking;
#[cfg(feature = "tokio")]
mod app_runtime_tokio;
#[cfg(feature = "cluster")]
mod cluster;
#[cfg(all(feature = "cluster", feature = "blocking"))]
mod cluster_blocking;
#[cfg(all(feature = "cluster", feature = "blocking"))]
mod cluster_fanout;
#[cfg(feature = "blocking")]
mod code_blocking;
#[cfg(feature = "tokio")]
mod code_tokio;
#[cfg(feature = "cover")]
mod cover_blocking;
#[cfg(feature = "cover")]
mod cover_blocking_cluster_realotp;
#[cfg(feature = "blocking")]
mod cprof_blocking;
#[cfg(feature = "blocking")]
mod eprof_blocking;
#[cfg(feature = "blocking")]
mod file_blocking;
#[cfg(feature = "blocking")]
mod fprof_blocking;
#[cfg(feature = "blocking")]
mod global_blocking;
#[cfg(feature = "blocking")]
mod instrument_blocking;
#[cfg(feature = "blocking")]
mod msacc_blocking;
#[cfg(feature = "blocking")]
mod net_kernel_blocking;
#[cfg(feature = "blocking")]
mod persistent_term_blocking;
#[cfg(feature = "tokio")]
mod persistent_term_tokio;
#[cfg(feature = "blocking")]
mod pg_blocking;
#[cfg(feature = "blocking")]
mod port_info_blocking;
#[cfg(feature = "tokio")]
mod port_info_tokio;
#[cfg(feature = "blocking")]
mod process_info_blocking;
#[cfg(feature = "tokio")]
mod process_info_tokio;
#[cfg(feature = "blocking")]
mod supervisor_blocking;
#[cfg(feature = "blocking")]
mod sys_blocking;
#[cfg(feature = "tokio")]
mod sys_tokio;
#[cfg(feature = "blocking")]
mod system_info_blocking;
#[cfg(feature = "tokio")]
mod system_info_tokio;
#[cfg(feature = "blocking")]
mod trace_blocking;
