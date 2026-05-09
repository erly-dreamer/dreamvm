//! Shared diagnostic data model for the rizer toolbox.
//!
//! Every analysis-flavoured rizer crate emits findings as [`Diagnostic`]
//! values. The shape is rizer-native (not LSP) -- byte-range spans, opaque
//! file identity, four severity levels, and a two-part stable
//! [`DiagnosticCode`] that consumers route on. A compact plain-text
//! renderer is provided for CLI output.
//!
//! See `docs/crates/rizer-diagnostics.md` for scope, design rationale, and
//! open questions. The roadmap's open question about `rizer-diagnostics` vs
//! LSP types is resolved in the scope doc: rizer-native shape, LSP projection
//! deferred to a future bridge crate.
//!
//! Layer 2 per ADR 0001. Sans-io per ADR 0002. No `unsafe`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod code;
mod diagnostic;
mod render;
mod resolver;
mod severity;
mod span;

pub use code::DiagnosticCode;
pub use diagnostic::{Diagnostic, DiagnosticNote};
pub use render::render_compact;
pub use resolver::{FileResolver, NoSourceResolver};
pub use severity::Severity;
pub use span::{ByteRange, FileId, Span};
