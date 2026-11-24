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
//! - each dot-separated pre-release identifier is `[0-9A-Za-z-]`, non-empty,
//!   and numeric only when it has no leading zero -- `1.0.0-01` is rejected
//!   rather than read as `1.0.0-1`,
//! - build metadata is `[0-9A-Za-z.]`, non-empty, and appears at most once.
//!
//! Those are hexpm's rules, from `hexpm/src/version/lexer.rs` (`component`
//! splits a leading-zero run out as its own token, which only build metadata
//! accepts) and `parser.rs` (`plus_build_metadata` accumulates alphanumerics
//! and dots and errors on anything else, including a hyphen or a second `+`).
//! Matching them matters in both directions: a string erly accepts but hexpm
//! does not is a [`Version`] that serialises into a cache the Gleam compiler
//! then refuses to read, and a numeric identifier with a leading zero would
//! additionally round-trip to a *different* string.
//!
//! Two deliberate divergences, both erly being stricter:
//!
//! - hexpm skips leading and trailing whitespace. erly does not; Gleam writes
//!   `Version::to_string()` output, which never has any, and accepting padding
//!   at a format boundary is coercion.
//! - hexpm's lexer tokenises `or` and `and` wherever they appear, so it
//!   rejects an otherwise-valid pre-release identifier that starts with either
//!   (`1.0.0-orange`). That is an upstream defect, not a rule of the format,
//!   and replicating it would reject strings semver and Hex's own
//!   documentation allow. erly accepts them.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A pre-release identifier: either numeric or alphanumeric.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Identifier {
    /// A purely numeric identifier, compared numerically.
    Numeric(u32),
    /// An alphanumeric identifier, compared lexically.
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
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    /// Major version.
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Patch version.
    pub patch: u32,
    /// Pre-release identifiers, in order (the `-alpha.3` tail).
    pub pre: Vec<Identifier>,
    /// Build metadata (the `+20130417` tail), ignored for ordering.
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
    /// carries a leading zero on an otherwise-numeric identifier, or uses a
    /// character outside `[0-9A-Za-z-]`, or when build metadata is empty or
    /// uses a character outside `[0-9A-Za-z.]`.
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
                    if part.is_empty()
                        || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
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
                        identifiers
                            .push(Identifier::Numeric(part.parse().map_err(|_| malformed())?));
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

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Build metadata is excluded from ordering, matching hexpm's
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
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Version::parse(&raw).map_err(serde::de::Error::custom)
    }
}
