//! Hot-code-reload safety analyzer for the rizer toolbox.
//!
//! The entry point is [`analyze`]: accepts a typed [`HcrSafetyInput`] and
//! returns a typed [`SafetyReport`] enumerating every finding the analysis
//! surfaced, classified by severity and source.
//!
//! This is the first non-trivial application built on the rizer foundation
//! (phase 7, second crate). It consumes [`rizer_beam_format::ParsedBeam`]
//! pairs plus optional upgrade artefacts
//! ([`rizer_appup::Appup`], [`rizer_relup::Relup`],
//! [`rizer_release::Release`], [`rizer_code_server_model::Snapshot`])
//! and produces a policy judgement over them.
//!
//! See `docs/crates/rizer-hcr-safety.md` for scope, trust model,
//! performance budget, test strategy, and open questions.
//!
//! Layer 7 per ADR 0001. Sans-io per ADR 0002. No `unsafe`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod analyze;
mod detect;
mod input;
mod report;
mod to_diagnostic;

pub use analyze::{aggregate_verdict, analyze};
pub use input::{HcrSafetyInput, SupervisorModuleSpecs, UpgradeDirection};
pub use report::{
    ChangeConfidence, ChildSpecRef, Finding, FindingKind, SafetyReport, Severity, Verdict,
};
