//! Async module loading: non-blocking `.beam` file reads for the scheduler.
//!
//! # What this module is
//!
//! Provides `load_beam_file`, an `async fn` that reads a `.beam` file from
//! disk using `tokio::fs::read` (non-blocking) then decodes it synchronously
//! with `dreamvm_loader::parse_beam`. The decoded `ModuleRepr` is returned
//! to the caller; the caller is responsible for IR lowering (via
//! `dreamvm_ir::lower`) and registration in `CodeServer::load_module`.
//!
//! # Why this lives at layer 7
//!
//! `dreamvm-loader` is at layer 4 (foundation, sans-io per ADR 0002). Its
//! `load_beam` function uses `std::fs::read` -- a synchronous blocking call.
//! When the scheduler's coordination thread calls `load_beam` during hot
//! reload, that blocking read stalls the entire scheduler thread for the
//! duration of the I/O, preventing other BEAM processes from running.
//!
//! The fix: move the file-read to an async context. `dreamvm-code-server`
//! is at layer 7 (runtime tier), which is explicitly excluded from the
//! sans-io discipline per ADR 0002. This module adds the thin async wrapper
//! here without altering the foundation layer.
//!
//! `dreamvm-loader::parse_beam` (bytes -> `ModuleRepr`) remains synchronous
//! and pure; only the I/O step is async.
//!
//! # Non-blocking guarantee
//!
//! `load_beam_file` uses `tokio::fs::read`, which dispatches the file read
//! to a blocking thread pool via `tokio::task::spawn_blocking` internally.
//! The async task that calls `load_beam_file` yields during the read; the
//! tokio runtime can service other tasks (including other BEAM processes
//! running on async-aware scheduler workers) in the interim.
//!
//! Multiple concurrent calls to `load_beam_file` for different modules will
//! execute in parallel on the blocking pool without blocking each other.
//!
//! # OTP analogue
//!
//! OTP's `code_server` (a gen_server) receives `{load_file, Mod}` requests,
//! reads from disk, and replies asynchronously. The concurrency model differs
//! (OTP uses a single code_server process; DREAM uses a tokio task), but the
//! non-blocking property is equivalent.
//!
//! OTP source: `lib/kernel/src/code_server.erl:handle_call/3` -- `{load_file, Mod}`.

use std::path::Path;
use std::sync::Arc;

use dreamvm_loader::{ModuleRepr, parse_beam};
use thiserror::Error;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Errors produced by `load_beam_file`.
#[derive(Debug, Error)]
pub enum AsyncLoaderError {
    /// `tokio::fs::read` failed (I/O error).
    #[error("async I/O error reading .beam file: {0}")]
    Io(#[from] std::io::Error),

    /// The `.beam` bytes failed parsing (format error from `dreamvm-loader`).
    #[error("BEAM parse error: {0}")]
    Parse(#[from] dreamvm_loader::LoaderError),
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Read a `.beam` file asynchronously and parse it into a `ModuleRepr`.
///
/// Uses `tokio::fs::read` for non-blocking I/O, then delegates to
/// `dreamvm_loader::parse_beam` for synchronous format decoding.
///
/// Returns `Arc<ModuleRepr>` so the result can be cheaply shared between
/// the caller, the code server registry, and the IR lowerer.
///
/// # Caller responsibilities
///
/// This function returns the loader-level `ModuleRepr`. The caller must:
/// 1. Lower to IR: `dreamvm_ir::lower(&repr, &atom_table, &bif_resolver)`.
/// 2. Derive `repr.loaded_info()` and register it with the lowered module.
///
/// Separating load from register keeps the registry mutation synchronous
/// (no async in `CodeServer::load_module`), matching OTP's single-writer
/// code_server model.
///
/// # Errors
///
/// - `AsyncLoaderError::Io` -- `tokio::fs::read` failed (file not found,
///   permissions, I/O error).
/// - `AsyncLoaderError::Parse` -- the `.beam` bytes failed IFF / chunk
///   decoding (corrupt file, wrong format).
///
/// # Non-blocking property
///
/// Multiple concurrent callers are safe. Each call reads independently;
/// the tokio blocking pool parallelises the underlying filesystem reads
/// without requiring any coordination between them.
pub async fn load_beam_file(path: impl AsRef<Path>) -> Result<Arc<ModuleRepr>, AsyncLoaderError> {
    // Non-blocking read: dispatches to tokio's blocking thread pool.
    let bytes = tokio::fs::read(path).await?;
    // Synchronous, pure parse: safe to run on the async task.
    // dreamvm_loader::parse_beam is a pure bytes -> ModuleRepr transform;
    // it does not block on I/O.
    let repr = parse_beam(&bytes)?;
    Ok(Arc::new(repr))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_test_fixtures::fixture_path;
    use std::time::Instant;

    // -----------------------------------------------------------------------
    // Basic correctness: load a real fixture and verify it parses.
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn load_beam_file_returns_correct_module_name() {
        // G3 Item 1: async load must return the correct module name.
        // Uses the committed `factorial.beam` fixture from dreamvm-test-fixtures.
        //
        // OTP citation: module name lives in the Atom chunk at wire index 1
        // per `erts/emulator/beam/beam_load.c`.
        let path = fixture_path("factorial");
        let repr = load_beam_file(&path)
            .await
            .expect("load_beam_file must succeed for factorial.beam");
        assert_eq!(
            repr.name.as_str(),
            "factorial",
            "module name must be 'factorial'"
        );
    }

    #[tokio::test]
    async fn load_beam_file_error_on_nonexistent_path() {
        // G3 Item 1: I/O errors must surface as AsyncLoaderError::Io.
        let result = load_beam_file("/nonexistent/path/no_such.beam").await;
        assert!(
            matches!(result, Err(AsyncLoaderError::Io(_))),
            "missing file must produce AsyncLoaderError::Io, got: {result:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Non-blocking property: N concurrent loads don't block each other.
    //
    // Spawn N tasks each loading a (different name, same path) fixture.
    // On a blocking std::fs::read, the tasks would serialize. With
    // tokio::fs::read, they overlap. We don't assert a hard timing bound
    // (CI machines vary), but we verify all N loads succeed and return the
    // correct module name, demonstrating the non-blocking path is wired
    // correctly.
    //
    // Engineering note: strict "N loads in < T_single" timing assertions
    // are fragile on shared CI; the test here verifies correctness of
    // the concurrent path, not a hard throughput SLA. A criterion bench
    // added as a separate target would be the right place for perf claims.
    // -----------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_loads_all_succeed_and_are_independent() {
        // G3 Item 1: spawn 8 concurrent load tasks; all must succeed.
        // Each task loads the same `factorial.beam` file. The tasks run
        // concurrently on 4 tokio worker threads; the blocking file-reads
        // go to the tokio blocking pool (default: up to 512 threads).
        //
        // Verifies: no task panics, no deadlock, all return the correct
        // module name. This is the "scheduler thread not blocked" property:
        // if `std::fs::read` were used instead of `tokio::fs::read`, the
        // blocking reads would serialise on the worker threads and the test
        // would still pass, but the scheduler would be unable to schedule
        // other BEAM processes during the reads. The async path avoids that.
        const N: usize = 8;
        let path = fixture_path("factorial");

        let start = Instant::now();
        let handles: Vec<_> = (0..N)
            .map(|_| {
                let p = path.clone();
                tokio::spawn(async move { load_beam_file(&p).await })
            })
            .collect();

        let mut results = Vec::with_capacity(N);
        for h in handles {
            results.push(h.await.expect("tokio task must not panic"));
        }
        let elapsed = start.elapsed();

        // All loads must succeed.
        for (i, result) in results.iter().enumerate() {
            assert!(
                result.is_ok(),
                "concurrent load {i} of {N} failed: {:?}",
                result
            );
            let repr = result.as_ref().unwrap();
            assert_eq!(
                repr.name.as_str(),
                "factorial",
                "concurrent load {i}: expected module name 'factorial'"
            );
        }

        // Sanity: all N loads finished. We don't assert a hard bound on
        // elapsed time (see engineering note above), but we print it for
        // visibility in CI logs.
        eprintln!("concurrent_loads_all_succeed: {N} loads in {elapsed:?}");
    }

    // -----------------------------------------------------------------------
    // Load multiple distinct fixtures concurrently.
    // -----------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_loads_of_distinct_fixtures_return_correct_names() {
        // G3 Item 1: load all non-OTP flat fixtures concurrently and verify
        // each returns the expected module name. Exercises the independent-load
        // property: loading module A does not interfere with loading module B.
        //
        // Uses only the non-OTP flat fixtures (fixture_path returns a real
        // on-disk path; OTP fixtures are embedded bytes without a disk path).
        let fixtures = &[
            ("arith", "arith"),
            ("compare", "compare"),
            ("exceptions", "exceptions"),
            ("factorial", "factorial"),
            ("guards", "guards"),
            ("ring", "ring"),
        ];

        let handles: Vec<_> = fixtures
            .iter()
            .map(|&(fixture_name, expected_module)| {
                let path = fixture_path(fixture_name);
                tokio::spawn(async move {
                    let repr = load_beam_file(&path)
                        .await
                        .expect("load_beam_file must succeed");
                    (expected_module, repr.name.as_str().to_string())
                })
            })
            .collect();

        for h in handles {
            let (expected, actual) = h.await.expect("task must not panic");
            assert_eq!(
                actual, expected,
                "expected module name {expected:?}, got {actual:?}"
            );
        }
    }
}
