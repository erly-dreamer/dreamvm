//! ExDoc fixtures (erly-exdoc source corpus)
//!
//! All erly-exdoc fixtures are hand-rolled and committed directly under
//! `crates/erly-exdoc/tests/fixtures/`:
//!
//!   - `simple_exdoc.ex`: minimal happy-path fixture with one of each
//!     recognised attribute name; maintain manually.
//!   - `comprehensive_exdoc.ex`: broad coverage across all four names,
//!     all three AttributeBody variants, heredoc indentation stripping,
//!     charlist bodies, sigil fall-through, keyword-list bodies, nested
//!     defmodule scanning, and non-ASCII content; maintain manually.
//!
//! No OTP or Elixir toolchain is needed -- both fixtures are hand-written
//! Elixir source files maintained by the erly team.

/// Report that all erly-exdoc fixtures are hand-maintained and exit cleanly.
///
/// All erly-exdoc fixtures are hand-rolled and committed; there is nothing
/// to auto-regenerate. This command is kept for symmetry with other `gen-*`
/// xtask commands.
pub fn gen_exdoc_fixtures() -> Result<(), String> {
    eprintln!("erly-exdoc: no auto-regenerated fixtures.");
    eprintln!(
        "All erly-exdoc fixtures are hand-rolled and committed: \
         simple_exdoc.ex, comprehensive_exdoc.ex."
    );
    eprintln!("Edit them directly under crates/erly-exdoc/tests/fixtures/.");
    Ok(())
}
