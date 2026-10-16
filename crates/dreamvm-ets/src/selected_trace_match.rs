//! Selected trace match-spec compilation over one retained owned source.
//!
//! This module is deliberately separate from the legacy `Term` compiler. The
//! selected compiler consumes no process word and retains no Fragment locus.
//! Its program owns one immutable [`OwnedTerm`] source plus a qualified syntax
//! index whose node ordinals carry no storage authority.

use std::sync::atomic::AtomicU64;

mod compile;
pub use compile::*;
mod evaluate;
pub use evaluate::*;
mod program;
pub use program::*;
mod object_match;
pub use object_match::*;
mod opcodes;
pub use opcodes::*;
#[path = "selected_source_normalization.rs"]
mod selected_source_normalization;
use selected_source_normalization::{SourceNormalization, SourceNormalizationProgress};

pub(crate) use compile::SelectedTraceExpressionScope;
pub(crate) use opcodes::{
    selected_table_call_allowed, selected_trace_call_allowed_in_scope, selected_trace_call_opcode,
};
pub(crate) use program::{
    EventSlot, SourceIndexBuilder, SourceNodeId, SourceNodeKind, bounded_event_begins_node,
    parse_ets_dollar_var,
};

#[path = "selected_match_spec_test.rs"]
mod selected_match_spec_test;
pub use selected_match_spec_test::{
    SelectedMatchSpecTestFailure, SelectedMatchSpecTestProgress, SelectedMatchSpecTestWorkspace,
};

#[path = "selected_match_spec_lint.rs"]
mod selected_match_spec_lint;
pub use selected_match_spec_lint::{
    SelectedMatchSpecDiagnosticNodeCursor, SelectedMatchSpecDiagnosticNodeProgress,
    SelectedMatchSpecDiagnosticNodeRejection, SelectedMatchSpecLintDiagnostic,
    SelectedMatchSpecLintDialect, SelectedMatchSpecLintIndexedDiagnostics,
    SelectedMatchSpecLintProgress, SelectedMatchSpecLintReport, SelectedMatchSpecLintSeverity,
    SelectedMatchSpecLintWorkspace,
};

/// Maximum selected trace-pattern syntax nodes admitted by one program.
///
/// The bound is a correctness limit for the program index and every later
/// source-node cache. OTP independently reports system-limit for excessive
/// match-program compiler demand.
pub const MAX_SELECTED_TRACE_PATTERN_NODES: usize = 65_536;
pub(crate) const MAX_SELECTED_TRACE_VARIABLES: usize = 256;
pub(crate) static NEXT_SELECTED_TRACE_PROGRAM_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) static NEXT_SELECTED_TRACE_EVALUATION_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(test)]
mod tests;
