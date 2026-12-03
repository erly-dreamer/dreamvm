//! Hex-flavoured semantic version, wire-compatible with `hexpm`'s
//! `Version` serde representation.
//!
//! Gleam's `ModuleInterface::minimum_required_version` is a
//! `hexpm::version::Version`, whose `Serialize` impl writes
//! `serializer.serialize_str(&self.to_string())` and whose `Deserialize`
//! impl parses that string back (`hexpm/src/version.rs`). So on the wire the
//! field is a plain length-prefixed string such as `"1.1.0"` or
//! `"1.2.0-rc1+build"`, not a struct of three integers.
//!
//! ## The grammar [`Version::parse`] accepts
//!
//! `major.minor.patch` with optional `-pre` and `+build` tails, where:
//!
//! - each of `major`, `minor`, and `patch` is ASCII digits with no leading
//!   zero (`01.0.0` is rejected),
//! - each dot-separated pre-release identifier is alphanumeric runs joined
//!   by single hyphens (no leading, trailing, or doubled hyphen) and
//!   numeric only when it has no leading zero: `1.0.0-01` and `1.0.0--a`
//!   are rejected rather than mis-read; a digit run that overflows `u32`
//!   parses as neither numeric nor leading-zero and is alphanumeric,
//!   matching hexpm's lexer fallback (`component()` in
//!   `version/lexer.rs`),
//! - build metadata is `[0-9A-Za-z.]`, non-empty, and appears at most once.
//!
//! Those are hexpm's rules, from `hexpm/src/version/lexer.rs` (`component`
//! splits a leading-zero run out as its own token, which only build metadata
//! accepts) and `parser.rs` (`identifier` concatenates alphanumeric or
//! numeric tokens through single hyphens; `plus_build_metadata` accumulates
//! alphanumerics and dots and errors on anything else, including a hyphen
//! or a second `+`). Matching them matters in both directions: a string
//! erly accepts but hexpm does not is a [`Version`] that serialises into a
//! cache the Gleam compiler then refuses to read, and a numeric identifier
//! with a leading zero would additionally round-trip to a *different*
//! string.
//!
//! Two deliberate divergences, both erly being stricter or broader in ways
//! hexpm cannot defend:
//!
//! - hexpm skips leading and trailing whitespace. erly does not; Gleam writes
//!   `Version::to_string()` output, which never has any, and accepting padding
//!   at a format boundary is coercion.
//! - hexpm's lexer tokenises `or` and `and` wherever a component would start
//!   with them, so it rejects an otherwise-valid pre-release identifier or
//!   build-metadata run beginning with either (`1.0.0-orange`,
//!   `1.0.0+original`). That is an upstream lexer defect, not a rule of the
//!   format, and replicating it would reject strings semver and Hex's own
//!   documentation allow. erly accepts them.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A pre-release identifier: either numeric or alphanumeric.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Identifier {
    /// A purely numeric identifier, compared numerically.
    Numeric(u32),
    /// An alphanumeric identifier, compared lexically.
    ///
    /// Hand-built values must satisfy the grammar [`Version::parse`]
    /// accepts: alphanumeric runs joined by single hyphens (no leading,
    /// trailing, or doubled hyphen) and not an all-digit canonical
    /// number. An all-digit run is semver-numeric, so a
    /// hand-built `AlphaNumeric` carrying canonical numeric text
    /// serialises to a string that reparses as
    /// [`Identifier::Numeric`] -- the wire form cannot tell the two
    /// spellings apart, and semver says the digits-only one is numeric.
    AlphaNumeric(String),
}

impl std::fmt::Display for Identifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Identifier::Numeric(value) => write!(f, "{value}"),
            Identifier::AlphaNumeric(value) => f.write_str(value),
        }
    }
}

/// A semantic version as Hex (and therefore Gleam) writes it.
///
/// Identity is precedence: build metadata does not take part in
/// equality, hashing, or ordering, so `1.0.0` and `1.0.0+build` are the
/// same value in collections. The text is retained and rendered, so the
/// wire form never loses it.
#[derive(Debug, Clone)]
pub struct Version {
    /// Major version.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Patch version.
    pub patch: u32,
    /// Pre-release identifiers, in order (the `-alpha.3` tail).
    pub pre: Vec<Identifier>,
    /// Build metadata (the `+20130417` tail): kept for display and the
    /// wire, ignored by equality, hashing, and ordering.
    ///
    /// Hand-built values must satisfy the grammar [`Version::parse`]
    /// accepts -- a nonempty run of `[0-9A-Za-z.]`. A value outside it
    /// (an empty string, say) serialises to text the parser rejects, so
    /// it cannot round-trip through the wire form.
    pub build: Option<String>,
}

impl Version {
    /// A release version with no pre-release identifiers or build metadata.
    #[must_use]
    pub fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
            pre: Vec::new(),
            build: None,
        }
    }

    /// Parse a version string.
    ///
    /// The accepted grammar is hexpm's; see the module docs for the exact
    /// rules and the two places erly is deliberately stricter.
    ///
    /// # Errors
    ///
    /// Returns the offending input when the string is not `major.minor.patch`
    /// optionally followed by `-pre` and/or `+build`, when any of the three
    /// numbers carries a leading zero, when a pre-release identifier is empty,
    /// carries a leading zero on an otherwise-numeric run that fits
    /// `u32`, starts,
    /// ends, or doubles a hyphen, or uses a character outside
    /// `[0-9A-Za-z-]`, or when build metadata is empty or uses a character
    /// outside `[0-9A-Za-z.]`.
    pub fn parse(input: &str) -> Result<Self, VersionParseError> {
        let malformed = || VersionParseError {
            input: input.to_string(),
        };

        // Split off build metadata first: `+` may appear only once and
        // everything after it is a run of alphanumerics and dots
        // (`plus_build_metadata` in hexpm's parser accepts exactly those and
        // errors on any other token, a second `+` and a hyphen included).
        let (rest, build) = match input.split_once('+') {
            Some((rest, build))
                if !build.is_empty()
                    && build
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.') =>
            {
                (rest, Some(build.to_string()))
            }
            Some(_) => return Err(malformed()),
            None => (input, None),
        };

        // Then the pre-release tail. The core is `major.minor.patch`, all
        // numeric, so the first `-` after the patch digits starts the
        // pre-release.
        let (core, pre) = match rest.split_once('-') {
            Some((core, pre)) if !pre.is_empty() => (core, Some(pre)),
            Some(_) => return Err(malformed()),
            None => (rest, None),
        };

        let mut parts = core.split('.');
        let mut number = || -> Result<u32, VersionParseError> {
            let part = parts.next().ok_or_else(malformed)?;
            if !is_canonical_number(part) {
                return Err(malformed());
            }
            part.parse::<u32>().map_err(|_| malformed())
        };
        let major = number()?;
        let minor = number()?;
        let patch = number()?;
        if parts.next().is_some() {
            return Err(malformed());
        }

        let pre = match pre {
            None => Vec::new(),
            Some(pre) => {
                let mut identifiers = Vec::new();
                for part in pre.split('.') {
                    // hexpm's `identifier()` builds each dot-separated
                    // identifier from alphanumeric or numeric tokens joined
                    // by single hyphens: a leading, trailing, or doubled
                    // hyphen has no token to start with and errors, and a
                    // hyphen-separated run with a leading zero lexes as a
                    // `LeadingZero` token, which is not a valid identifier
                    // start (`1.0.0-a-01` is rejected).
                    if part.is_empty()
                        || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        || part.split('-').any(|run| {
                            // A run is alphanumeric (always valid) or a
                            // canonical number. A leading-zero digit run
                            // that still parses as `u32` lexes as hexpm's
                            // `LeadingZero` token and is not a valid
                            // identifier start; an overflowing run parses
                            // as neither and falls back to alphanumeric
                            // (`component()` in `version/lexer.rs`), so
                            // `1.0.0-a-04294967296` is accepted.
                            run.is_empty()
                                || (run.bytes().all(|b| b.is_ascii_digit())
                                    && !is_canonical_number(run)
                                    && run.parse::<u32>().is_ok())
                        })
                    {
                        return Err(malformed());
                    }
                    if part.bytes().all(|b| b.is_ascii_digit()) {
                        // A numeric identifier with a leading zero is not
                        // numeric to hexpm, and reading it as one here would
                        // round-trip `-01` back out as `-1`.
                        if !is_canonical_number(part) {
                            return Err(malformed());
                        }
                        match part.parse::<u32>() {
                            Ok(value) => identifiers.push(Identifier::Numeric(value)),
                            Err(_) => {
                                // hexpm's lexer falls back to
                                // `AlphaNumeric` when a numeric token does
                                // not fit `u32` (`component()` in
                                // `version/lexer.rs`), and its serialiser
                                // writes the identifier back as text. A
                                // digit run beyond u32 is therefore
                                // alphanumeric, not malformed.
                                identifiers.push(Identifier::AlphaNumeric(part.to_string()));
                            }
                        }
                    } else {
                        identifiers.push(Identifier::AlphaNumeric(part.to_string()));
                    }
                }
                identifiers
            }
        };

        Ok(Self {
            major,
            minor,
            patch,
            pre,
            build,
        })
    }
}

/// ASCII digits with no leading zero, which is hexpm's `Numeric` token.
///
/// A bare `0` is numeric; `01` is not (hexpm's lexer splits it out as a
/// `LeadingZero` token, which only build metadata accepts).
fn is_canonical_number(part: &str) -> bool {
    !part.is_empty()
        && part.bytes().all(|b| b.is_ascii_digit())
        && (part.len() == 1 || !part.starts_with('0'))
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (index, identifier) in self.pre.iter().enumerate() {
                if index != 0 {
                    f.write_str(".")?;
                }
                write!(f, "{identifier}")?;
            }
        }
        if let Some(build) = &self.build {
            write!(f, "+{build}")?;
        }
        Ok(())
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for Version {}

impl std::hash::Hash for Version {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // Identity is precedence: hash exactly what `cmp` compares, so
        // versions that differ only in build metadata are one value in
        // both ordered and hashed collections.
        (self.major, self.minor, self.patch).hash(state);
        self.pre.hash(state);
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Build metadata is excluded from precedence, matching hexpm's
        // `Version::tuple`.
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                // A release outranks any of its pre-releases.
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                _ => self.pre.cmp(&other.pre),
            })
    }
}

/// A version string that is not `major.minor.patch[-pre][+build]`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("malformed version string: {input}")]
pub struct VersionParseError {
    /// The string that failed to parse.
    pub input: String,
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let rendered = self.to_string();
        // The wire form is the rendered text, and the reader reparses it
        // through [`Version::parse`]'s grammar. A hand-built value
        // outside that grammar (an empty build string, or an
        // alphanumeric identifier carrying canonical numeric text) would
        // encode fine and then fail or change identity on the way back,
        // breaking the documented encode/decode round trip; refuse at
        // the serializer instead.
        let reparsed = Version::parse(&rendered).map_err(serde::ser::Error::custom)?;
        if reparsed.pre != self.pre || reparsed.build != self.build {
            return Err(serde::ser::Error::custom(
                "version identifier does not round-trip",
            ));
        }
        serializer.serialize_str(&rendered)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Version::parse(&raw).map_err(serde::de::Error::custom)
    }
}
