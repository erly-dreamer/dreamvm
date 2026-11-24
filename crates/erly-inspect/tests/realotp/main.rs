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
