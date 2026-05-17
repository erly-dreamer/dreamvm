//! Core types: `Lockfile`, `LockedPackage`, `PackageSource`.
//!
//! Both parsers (`rebar.rs` and `mix.rs`) produce these shared types.
//! Fields are documented in the scope doc; this module carries only
//! the Rust-side doc comments.

/// A parsed project lock file (rebar.lock or mix.lock).
///
/// Both formats encode the same fundamental information: a set of pinned
/// dependencies with versions and checksums for reproducible builds. Fields
/// that are format-specific are typed as `Option` and carry `None` when
/// the format does not encode them.
#[derive(Debug, Clone, PartialEq)]
pub struct Lockfile {
    /// The lock-format version string declared in the file.
    ///
    /// rebar3 writes this as the first element of its top-level 2-tuple
    /// (e.g. `"1.2.0"`). mix.lock has no per-file version declaration;
    /// this field is `None` for mix.lock input.
    pub format_version: Option<String>,

    /// Locked packages in source order.
    ///
    /// Both parsers preserve the order the entries appear in the file.
    pub packages: Vec<LockedPackage>,
}

/// A single pinned dependency entry.
#[derive(Debug, Clone, PartialEq)]
pub struct LockedPackage {
    /// Package name as it appears in the lock file (e.g. `"phoenix"`).
    ///
    /// Stored as a `String` rather than `rizer_symbols::Atom` because
    /// package names are user-facing identifiers and atom interning costs
    /// without benefit at this tier. See the scope doc notes on design
    /// choices.
    pub name: String,

    /// Where the package comes from.
    pub source: PackageSource,

    /// rebar3-only: the dependency level (0 = direct, 1+ = transitive).
    ///
    /// mix.lock does not encode level per entry; this field is `None`
    /// for mix.lock input.
    pub level: Option<u32>,

    /// SHA-256 checksum of the package archive (the "outer" hash).
    ///
    /// rebar3 writes these uppercase; mix writes them lowercase. This
    /// crate preserves the source-file casing without normalising.
    /// Consumers needing a uniform form uppercase / lowercase before
    /// comparing.
    ///
    /// `None` when the rebar.lock second term (`pkg_hash` / `pkg_hash_ext`)
    /// is absent or malformed, and for git-sourced entries in both formats.
    pub checksum_outer: Option<String>,

    /// SHA-256 checksum of the package contents (the "inner" hash).
    ///
    /// Same casing notes as `checksum_outer`. `None` when the format
    /// does not supply it.
    pub checksum_inner: Option<String>,
}

/// Where a locked package comes from.
#[derive(Debug, Clone, PartialEq)]
pub enum PackageSource {
    /// Hex.pm or a configured hex-format mirror.
    Hex {
        /// Package name as recorded in the source field.
        ///
        /// May differ from `LockedPackage::name` when the entry is locked
        /// under an alias; preserved verbatim.
        package: String,

        /// Pinned version string (e.g. `"1.7.10"`).
        version: String,

        /// mix only: build-tool identifiers (e.g. `["mix"]`, `["rebar3"]`).
        ///
        /// Parsed from the `[:mix]` / `[:rebar3]` list in the mix.lock
        /// tuple. Stored as strings (atom names). `None` for rebar3 (rebar3
        /// stores this information in rebar.config, not the lock file).
        build_tools: Vec<String>,

        /// mix only: the repository identifier (typically `"hexpm"`).
        ///
        /// `None` for rebar3.
        repo: Option<String>,
    },

    /// Git-sourced dependency.
    Git {
        /// Clone URL.
        url: String,

        /// The pinned ref (commit SHA, tag, or branch name).
        reference: String,

        /// Optional sub-directory within the cloned repository.
        ///
        /// Set for rebar3 `git_subdir` entries; `None` for plain `git`
        /// and for mix git entries (mix has no analogue at v0.1).
        sub_dir: Option<String>,
    },

    /// A source kind whose tag is recognised but not modelled in detail.
    ///
    /// Used as a forward-compat catch-all: new source kinds added by
    /// either tool surface here rather than causing a parse error. Consumers
    /// needing typed access to a specific unrecognised kind should file a
    /// request; a dedicated variant is added when there is a consumer.
    Unrecognised {
        /// The source-tag atom preserved verbatim (e.g. `"path"`, `"hg"`).
        tag: String,

        /// The remainder of the source tuple formatted as a human-readable
        /// string. For mix.lock entries this is the raw source text; for
        /// rebar.lock entries it is a Debug-formatted representation of the
        /// parsed ETF terms. Lossy; consumers needing structured access
        /// prompt this crate to add a dedicated variant.
        payload: String,
    },
}
