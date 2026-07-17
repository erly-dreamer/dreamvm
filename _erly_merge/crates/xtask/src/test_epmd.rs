//! Thin `xtask` wrappers over the [`erly_test_epmd`] coordinator crate.
//!
//! The coordinator logic (spawn one `epmd -daemon`, write / read the port
//! file, kill on stop) lives in the internal `erly-test-epmd` crate so
//! `xtask` and `erly-otp-harness` share one implementation. This module
//! only adapts it to `xtask`'s `Result<(), String>` command convention and
//! adds the [`PreflightEpmd`] stack guard used to bracket `cmd_preflight`.
//!
//! See the "cross-binary EPMD port contention" bug under "Known bugs
//! (latent)" in `docs/process/backlog.md`.

/// Dispatch for `xtask test-epmd <start|stop>`.
pub(crate) fn cmd(sub: Option<&str>) -> Result<(), String> {
    match sub {
        Some("start") => {
            let port = erly_test_epmd::start().map_err(|e| format!("test-epmd start: {e}"))?;
            eprintln!(
                "test-epmd: coordinator epmd listening on port {port}; wrote {}",
                erly_test_epmd::port_file_path().display()
            );
            Ok(())
        }
        Some("stop") => {
            erly_test_epmd::stop().map_err(|e| format!("test-epmd stop: {e}"))?;
            eprintln!("test-epmd: coordinator stopped");
            Ok(())
        }
        Some(other) => Err(format!(
            "unknown test-epmd subcommand `{other}` (expected `start` or `stop`)"
        )),
        None => Err("test-epmd requires a subcommand: `start` or `stop`".into()),
    }
}

/// Stack guard bracketing `xtask preflight` with the coordinator lifecycle.
///
/// `start` is best-effort: a failure logs a warning and leaves no port
/// file, so the test binaries fall back to spawning their own EPMD (the
/// pre-coordinator behaviour). A coordinator problem must never fail
/// preflight. `Drop` runs `stop` on every exit path -- an ok return, an
/// early `Err(...)` from a failed stage, or an unwinding panic -- because
/// it is a stack local, not the leaking `SHARED_EPMD` static.
pub(crate) struct PreflightEpmd;

impl PreflightEpmd {
    pub(crate) fn start() -> Self {
        match erly_test_epmd::start() {
            Ok(port) => eprintln!("test-epmd: coordinator epmd listening on port {port}"),
            Err(e) => eprintln!(
                "test-epmd: coordinator start failed ({e}); \
                 test binaries will each spawn their own EPMD"
            ),
        }
        PreflightEpmd
    }
}

impl Drop for PreflightEpmd {
    fn drop(&mut self) {
        if let Err(e) = erly_test_epmd::stop() {
            eprintln!("test-epmd: coordinator stop failed: {e}");
        }
    }
}
