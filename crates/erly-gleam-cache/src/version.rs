//! Hex-flavoured semantic version, wire-compatible with `hexpm`'s
//! `Version` serde representation.
//!
//! Gleam's `ModuleInterface::minimum_required_version` is a
//! `hexpm::version::Version`, whose `Serialize` impl writes
//! `serializer.serialize_str(&self.to_string())` and whose `Deserialize`
//! impl parses that string back (`hexpm/src/version.rs`). So on the wire the
//! field is a plain length-prefixed string such as `"1.1.0"` or
//! `"1.2.0-rc1+build"`, not a struct of three integers.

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
    /// # Errors
    ///
    /// Returns the offending input when the string is not `major.minor.patch`
    /// optionally followed by `-pre` and/or `+build`.
    pub fn parse(input: &str) -> Result<Self, VersionParseError> {
        let malformed = || VersionParseError {
            input: input.to_string(),
        };

        // Split off build metadata first: `+` may appear only once and
        // everything after it is opaque.
        let (rest, build) = match input.split_once('+') {
            Some((rest, build)) if !build.is_empty() => (rest, Some(build.to_string())),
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
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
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
                    if part.is_empty() {
                        return Err(malformed());
                    }
                    if part.bytes().all(|b| b.is_ascii_digit()) {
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
