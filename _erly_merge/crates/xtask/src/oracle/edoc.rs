//! EDoc fixtures (rizer-edoc source corpus)
//!
//! All rizer-edoc fixtures are hand-rolled and committed directly under
//! `crates/rizer-edoc/tests/fixtures/`:
//!
//!   - `simple_edoc.erl`: covers the full tag vocabulary; maintain manually.
//!   - `comprehensive_edoc.erl`: broad tag coverage across ~38 sections;
//!     includes @doc, @deprecated, @equiv, @private, @todo, @spec, @type,
//!     @param, @returns/@return, @author, @since, @see, @throws, @hidden,
//!     @version, one @made_up Unknown, and a bare TODO: shorthand.
//!     Maintain manually.
//!
//! The former third-party fixture (recon_recon.erl from ferd/recon) was
//! replaced with the hand-rolled comprehensive_edoc.erl. External ~/github/
//! directory deps are not acceptable for example fixtures.
//!
//! The former OTP stdlib fixtures (lists.erl, gen_server.erl) were dropped:
//! OTP 27+ migrated those files to `-doc` attributes, so the scanner returns
//! 0 sections for them -- no tag content to assert against.

/// Copy third-party `.erl` fixtures into the rizer-edoc test fixtures
/// directory.
///
/// All rizer-edoc fixtures are now hand-rolled and committed; there is nothing
/// to auto-regenerate. This command is kept for symmetry with other `gen-*`
/// xtask commands.
pub fn gen_edoc_fixtures() -> Result<(), String> {
    eprintln!("rizer-edoc: no auto-regenerated fixtures.");
    eprintln!(
        "All rizer-edoc fixtures are hand-rolled and committed: \
         simple_edoc.erl, comprehensive_edoc.erl."
    );
    eprintln!("Edit them directly under crates/rizer-edoc/tests/fixtures/.");
    Ok(())
}
