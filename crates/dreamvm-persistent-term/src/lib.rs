//! Global K-V store with heap-scan-on-write coordination; BIFs `persistent_term:get/1-2`, `put/2`, `erase/1`.
//!
//! See `docs/crates/dreamvm-persistent-term.md` for the canonical scope doc.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
