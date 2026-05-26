//! Two-version module model; soft/hard purge with process-stack scanning; on_load hook; boot-script interpreter; erts_code_purger equivalent.
//!
//! See `docs/crates/dreamvm-code-server.md` for the canonical scope doc.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
