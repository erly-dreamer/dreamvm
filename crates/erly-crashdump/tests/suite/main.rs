//! Consolidated fast test suite for `erly-crashdump`.

#[cfg(all(feature = "reader", feature = "encode"))]
mod encode_builder_round_trip;
#[cfg(all(feature = "reader", feature = "encode"))]
mod encode_round_trip;
#[cfg(feature = "reader")]
mod format_regressions;
#[cfg(feature = "reader")]
mod frame_refs;
#[cfg(feature = "reader")]
mod oracle;
#[cfg(feature = "reader")]
mod probe;
#[cfg(feature = "reader")]
mod proptest_section_index;
#[cfg(feature = "reader")]
mod realfixture;
#[cfg(all(feature = "reader", feature = "serde"))]
mod serde_roundtrip;
#[cfg(feature = "reader")]
mod term_roundtrip;
#[cfg(feature = "reader")]
mod term_value_stack_safety;
#[cfg(feature = "reader")]
mod unit;
