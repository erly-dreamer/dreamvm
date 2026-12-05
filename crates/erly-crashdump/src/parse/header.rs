//! Parser for the `=erl_crash_dump` header section.

use crate::error::CrashDumpError;
use crate::index::SectionRef;
use crate::types::CrashDumpHeader;

use super::binary::BinaryEncoding;

const MAX_DUMP_VERSION: &str = "0.5";

/// Select the payload codec for a version already admitted by the header parser.
pub(crate) fn binary_encoding(version: &str) -> BinaryEncoding {
    if matches!(version.split_once('.'), Some((_, minor)) if minor.parse::<u32>() == Ok(5)) {
        BinaryEncoding::Base64
    } else {
        BinaryEncoding::Hex
    }
}

/// Extract header fields from the `=erl_crash_dump` section body.
///
/// The body starts with the creation-time line, then has `Key: Value`
/// pairs for the remaining required fields.
pub fn parse_header(
    section: &SectionRef,
    body: &str,
    truncated: bool,
) -> Result<CrashDumpHeader, CrashDumpError> {
    let dump_version = validate_dump_version(section.id)?;

    let mut lines = body.lines();

    // First line is the creation timestamp.
    let created = lines
        .next()
        .map(|l| l.trim_end().to_string())
        .filter(|l| !l.is_empty())
        .ok_or(if truncated {
            CrashDumpError::TruncatedAtRequiredField { field: "created" }
        } else {
            CrashDumpError::MissingHeaderField { field: "created" }
        })?;

    let mut slogan_parts: Vec<&str> = Vec::new();
    let mut system_version: Option<String> = None;
    let mut atom_count_str: Option<String> = None;
    let mut triggering_thread: Option<String> = None;
    let mut taints: Option<String> = None;

    for line in lines {
        if let Some(val) = line.strip_prefix("System version: ") {
            system_version = Some(val.trim_end().to_string());
        } else if slogan_parts.is_empty()
            && let Some(val) = line.strip_prefix("Slogan: ")
        {
            slogan_parts.push(val);
        } else if let Some(val) = line.strip_prefix("Taints: ") {
            taints = Some(val.trim_end().to_string());
        } else if line.starts_with("Compiled: ") {
            // Older OTP field; skip.
        } else if let Some(val) = line.strip_prefix("Atoms: ") {
            atom_count_str = Some(val.trim_end().to_string());
        } else if let Some(val) = line.strip_prefix("Calling Thread: ") {
            triggering_thread = Some(val.trim_end().to_string());
        } else if line.starts_with('=') {
            break;
        } else if system_version.is_none() && !slogan_parts.is_empty() {
            // Continuation of a multi-line slogan.
            slogan_parts.push(line);
        }
    }

    // `erlang:halt("")` writes a present but empty `Slogan: ` line, so only an
    // absent line is missing.
    if slogan_parts.is_empty() {
        return Err(if truncated {
            CrashDumpError::TruncatedAtRequiredField { field: "slogan" }
        } else {
            CrashDumpError::MissingHeaderField { field: "slogan" }
        });
    }
    let slogan = slogan_parts.join("\n");

    let system_version = system_version.ok_or(if truncated {
        CrashDumpError::TruncatedAtRequiredField {
            field: "system_version",
        }
    } else {
        CrashDumpError::MissingHeaderField {
            field: "system_version",
        }
    })?;

    // `crashdump_viewer` reads a dump without `Atoms:` as an unknown count,
    // so absence is not an error here either.
    let atom_count = atom_count_str
        .map(|s| {
            s.parse::<u32>().map_err(|_| CrashDumpError::SectionShape {
                tag: "erl_crash_dump",
                line: 0,
                detail: format!("Atoms field is not a valid u32: {s}"),
            })
        })
        .transpose()?;

    let triggering_thread = triggering_thread.ok_or(if truncated {
        CrashDumpError::TruncatedAtRequiredField {
            field: "triggering_thread",
        }
    } else {
        CrashDumpError::MissingHeaderField {
            field: "triggering_thread",
        }
    })?;

    Ok(CrashDumpHeader {
        dump_version,
        created,
        slogan,
        system_version,
        atom_count,
        triggering_thread,
        taints,
    })
}

fn validate_dump_version(version: Option<&str>) -> Result<String, CrashDumpError> {
    let Some(version) = version.filter(|v| !v.is_empty()) else {
        return Err(CrashDumpError::MissingHeader);
    };

    let parsed = parse_version(version)?;
    let max = parse_version(MAX_DUMP_VERSION).expect("hard-coded max crashdump version parses");
    if parsed > max {
        return Err(CrashDumpError::UnsupportedVersion {
            version: version.to_string(),
            max_supported: MAX_DUMP_VERSION,
        });
    }

    Ok(version.to_string())
}

fn parse_version(version: &str) -> Result<Vec<u32>, CrashDumpError> {
    version
        .split('.')
        .map(|part| {
            part.parse::<u32>()
                .map_err(|_| CrashDumpError::SectionShape {
                    tag: "erl_crash_dump",
                    line: 0,
                    detail: format!("version field is not numeric: {version}"),
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slogan_prefix_only_consumed_once() {
        let section = SectionRef {
            tag: "erl_crash_dump",
            id: Some("0.5"),
            body_offset: 0,
            body_len: 0,
        };
        let body = "Tue Dec  1 20:00:00 2026\n\
                    Slogan: first line\n\
                    Slogan: continuation with prefix\n\
                    System version: Erlang/OTP 29\n\
                    Slogan: stray after system version\n\
                    Atoms: 10\n\
                    Calling Thread: scheduler:1\n";
        let hdr = parse_header(&section, body, false).expect("header parses");
        assert_eq!(hdr.slogan, "first line\nSlogan: continuation with prefix");
    }
}
