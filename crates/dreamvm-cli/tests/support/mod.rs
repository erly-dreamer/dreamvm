//! Shared fixtures and oracle helpers for `dreamvm-cli` integration tests.
//!
//! Tests opt in with `mod support;`. Toolchain helpers honor explicit DREAM
//! root overrides, then discover the active reference tools from `PATH`.
//! `toolchain` selects them, `process` runs bounded children, and `projection`
//! reduces captured output; this file keeps the temporary-file helpers.
//!
//! ## Bindings-aware oracle comparison
//!
//! escript compiles its script into a module whose name embeds
//! non-deterministic bits (pid, random suffix) that differ between the OTP
//! and DREAM run of the SAME script -- e.g.
//! `probe_escript__escript__1783__114380__530258__37` one run,
//! `..._932199__37` the next. A raw full-text oracle diff would spuriously
//! fail on this alone. [`normalize_escript_module_names`] replaces every such
//! generated module name with a fixed placeholder so two escript runs of the
//! same source compare equal on everything that actually matters -- the
//! stdout/stderr CONTENT, not the compiler's incidental naming.

#![allow(dead_code)] // Not every consuming test file uses every helper.

pub mod cli;
mod process;
mod projection;
mod toolchain;

#[allow(unused_imports)] // each test binary uses a different subset
pub use process::*;
#[allow(unused_imports)]
pub use projection::*;
#[allow(unused_imports)]
pub use toolchain::*;

use std::path::Path;

/// A temporary test directory removed when its owner leaves scope.
#[derive(Debug)]
pub struct TempDir(tempfile::TempDir);

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.0.path()
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<std::ffi::OsStr> for TempDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.path().as_os_str()
    }
}

/// Create a labelled temporary directory for a CLI integration test.
pub fn tempdir(label: &str) -> TempDir {
    let directory = tempfile::Builder::new()
        .prefix(&format!("dream-{label}-"))
        .tempdir()
        .expect("create tempdir");
    TempDir(directory)
}

/// A temporary test file removed when its owner leaves scope.
#[derive(Debug)]
pub struct TempFile(tempfile::TempPath);

impl std::ops::Deref for TempFile {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl AsRef<Path> for TempFile {
    fn as_ref(&self) -> &Path {
        self.0.as_ref()
    }
}

impl AsRef<std::ffi::OsStr> for TempFile {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.0.as_os_str()
    }
}

/// Create a labelled temporary file with the requested filename suffix.
pub fn tempfile(label: &str, suffix: &str, contents: impl AsRef<[u8]>) -> TempFile {
    use std::io::Write;

    let mut file = tempfile::Builder::new()
        .prefix(&format!("dream-{label}-"))
        .suffix(suffix)
        .tempfile()
        .expect("create tempfile");
    file.write_all(contents.as_ref()).expect("write tempfile");
    file.flush().expect("flush tempfile");
    TempFile(file.into_temp_path())
}

/// Create a labelled temporary file which can be launched directly on Unix.
pub fn executable_tempfile(label: &str, suffix: &str, contents: impl AsRef<[u8]>) -> TempFile {
    let file = tempfile(label, suffix, contents);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = std::fs::metadata(&file)
            .expect("stat temporary executable")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&file, permissions).expect("chmod temporary executable");
    }
    file
}

/// Wrap a multi-step source-free `-eval` expression so runtime exceptions print
/// Class:Reason:Stack to stderr and exit 1 instead of failing silently or crashing
/// without diagnostics.
pub fn wrap_eval_diagnostics(expression: &str) -> String {
    let trimmed = expression.trim();
    let body = trimmed.strip_suffix('.').unwrap_or(trimmed);
    format!(
        "try {body} catch Class:Reason:Stack -> io:format(standard_error, \"unhandled -eval exception: ~tp:~tp~n~tp~n\", [Class, Reason, Stack]), erlang:halt(1) end."
    )
}
