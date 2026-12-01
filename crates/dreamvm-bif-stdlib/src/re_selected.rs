//! Pure regex execution helpers for `re` (`core_bifs`).

use std::borrow::Cow;
#[cfg(test)]
use std::sync::Arc;

#[cfg(test)]
use super::CompileFlags;
use super::{CaptureKey, CaptureSpec, CaptureType, Engine, RegexError, RunOptions};

#[derive(Debug, Clone, Copy)]
pub(crate) enum WorkerFailure {
    Badarg,
    #[cfg_attr(not(feature = "c-pcre2"), allow(dead_code))]
    Badopt,
    SystemLimit,
    #[allow(dead_code)]
    WorkerUnavailable,
}

pub(crate) struct Capture {
    pub(crate) span: Option<(usize, usize)>,
    pub(crate) ty: CaptureType,
    pub(crate) list_failure: Option<ListFailure>,
}

#[derive(Clone, Copy)]
pub(crate) struct ListFailure {
    pub(crate) valid_end: usize,
    pub(crate) incomplete: bool,
}

pub(crate) enum RunResult {
    Nomatch,
    Match {
        end: usize,
    },
    MatchLimit,
    MatchLimitRecursion,
    Captures {
        #[cfg(test)]
        global: bool,
        matches: Vec<Vec<Capture>>,
    },
}

/// OTP's Unicode list conversion reports a valid prefix and the unconverted
/// binary suffix for captures ending inside a scalar.
pub(crate) fn annotate_list_conversion(result: &mut RunResult, subject: &[u8], unicode: bool) {
    if !unicode {
        return;
    }
    let RunResult::Captures { matches, .. } = result else {
        return;
    };
    for capture in matches.iter_mut().flatten() {
        if !matches!(capture.ty, CaptureType::List) {
            continue;
        }
        if let Some((start, end)) = capture.span
            && let Err(error) = std::str::from_utf8(&subject[start..end])
        {
            capture.list_failure = Some(ListFailure {
                valid_end: start + error.valid_up_to(),
                incomplete: error.error_len().is_none(),
            });
        }
    }
}

pub(crate) fn decode_pattern(bytes: &[u8], unicode: bool) -> Result<String, WorkerFailure> {
    let mut text = String::new();
    text.try_reserve(
        bytes
            .len()
            .checked_mul(if unicode { 1 } else { 2 })
            .ok_or(WorkerFailure::SystemLimit)?,
    )
    .map_err(|_| WorkerFailure::SystemLimit)?;
    if unicode {
        text.push_str(std::str::from_utf8(bytes).map_err(|_| WorkerFailure::Badarg)?)
    } else {
        text.extend(bytes.iter().copied().map(char::from))
    }
    Ok(text)
}

pub(crate) fn error_message(error: &RegexError) -> (String, i64) {
    match error {
        #[cfg(feature = "c-pcre2")]
        RegexError::Allocation => {
            unreachable!("allocation failures settle before compile error formatting")
        }
        RegexError::Fancy(fancy_regex::Error::ParseError(position, error)) => {
            (error.to_string(), *position as i64)
        }
        RegexError::Fancy(error) => (error.to_string(), 0),
        RegexError::Unsupported(message, position) => ((*message).to_owned(), *position as i64),
        RegexError::Utf8(position) => ("UTF-8 error in pattern".to_owned(), *position as i64),
        #[cfg(feature = "c-pcre2")]
        RegexError::Pcre2(message, position) => (message.clone(), *position as i64),
    }
}

pub(super) fn capture_capacity(count: Option<i64>) -> Option<usize> {
    count.map(|count| (count as u32).wrapping_add(1).clamp(1, u32::from(u16::MAX)) as usize)
}

pub(crate) fn run_engine(
    engine: &Engine,
    nonempty: Option<&Engine>,
    subject: &[u8],
    unicode: bool,
    options: &RunOptions,
    count: Option<i64>,
) -> Result<RunResult, WorkerFailure> {
    match engine {
        Engine::Fancy(regex) => run_fancy(
            regex,
            nonempty.map(|engine| match engine {
                Engine::Fancy(regex) => regex,
                #[cfg(feature = "c-pcre2")]
                Engine::Pcre2(_) => unreachable!("nonempty flags preserve the regex backend"),
            }),
            subject,
            unicode,
            options,
            count,
        ),
        #[cfg(feature = "c-pcre2")]
        Engine::Pcre2(program) => {
            let nonempty = nonempty.map(|engine| match engine {
                Engine::Pcre2(program) => program,
                Engine::Fancy(_) => unreachable!("nonempty flags preserve the regex backend"),
            });
            super::re_pcre2::run_selected(program, nonempty, subject, options, count)
        }
    }
}

fn run_fancy(
    regex: &fancy_regex::Regex,
    nonempty: Option<&fancy_regex::Regex>,
    bytes: &[u8],
    unicode: bool,
    options: &RunOptions,
    count: Option<i64>,
) -> Result<RunResult, WorkerFailure> {
    let raw = bytes;
    let (text, remap) = if unicode {
        // fancy-regex matches a `str`, so the whole subject must be UTF-8.
        let text = std::str::from_utf8(raw).map_err(|_| WorkerFailure::Badarg)?;
        text.get(options.offset..).ok_or(WorkerFailure::Badarg)?;
        (Cow::Borrowed(text), None)
    } else if raw.is_ascii() {
        let text = Cow::Borrowed(std::str::from_utf8(raw).expect("ascii is valid utf-8"));
        (text, None)
    } else {
        let text = decode_pattern(raw, false)?;
        let mut remap = Vec::new();
        remap
            .try_reserve_exact(
                text.len()
                    .checked_add(1)
                    .ok_or(WorkerFailure::SystemLimit)?,
            )
            .map_err(|_| WorkerFailure::SystemLimit)?;
        for (index, byte) in raw.iter().copied().enumerate() {
            for _ in 0..char::from(byte).len_utf8() {
                remap.push(index)
            }
        }
        remap.push(raw.len());
        (Cow::Owned(text), Some(remap))
    };
    let start = remap.as_ref().map_or(options.offset, |remap| {
        remap
            .iter()
            .position(|&offset| offset == options.offset)
            .expect("a validated byte offset has a translated position")
    });
    let subject = super::Subject {
        text,
        remap,
        base: 0,
    };
    let spec = super::resolve_capture_spec(&options.capture_spec, regex);
    let has_named_keys = match spec.as_ref() {
        CaptureSpec::Named(keys) => keys.iter().any(|k| matches!(k, CaptureKey::Name(_))),
        _ => false,
    };
    let names = if has_named_keys {
        super::pattern_group_names(regex.as_str())
    } else {
        Vec::new()
    };
    let make_captures = |caps: &fancy_regex::Captures<'_>| -> Result<Vec<Capture>, WorkerFailure> {
        let participating = super::participating_group_count(caps);
        let size = match spec.as_ref() {
            CaptureSpec::All | CaptureSpec::AllNames => participating,
            CaptureSpec::AllButFirst => participating.saturating_sub(1),
            CaptureSpec::First => 1,
            CaptureSpec::None => 0,
            CaptureSpec::Named(keys) => keys.len(),
        };
        let mut captures = Vec::new();
        captures
            .try_reserve_exact(size)
            .map_err(|_| WorkerFailure::SystemLimit)?;
        let capture = |matched: Option<fancy_regex::Match<'_>>| Capture {
            span: matched.map(|matched| {
                (
                    subject.orig_offset(matched.start()),
                    subject.orig_offset(matched.end()),
                )
            }),
            ty: options.capture_type,
            list_failure: None,
        };
        match spec.as_ref() {
            CaptureSpec::All | CaptureSpec::AllNames => {
                for index in 0..participating {
                    captures.push(capture(caps.get(index)))
                }
            }
            CaptureSpec::AllButFirst => {
                for index in 1..participating {
                    captures.push(capture(caps.get(index)))
                }
            }
            CaptureSpec::First => captures.push(capture(caps.get(0))),
            CaptureSpec::None => {}
            CaptureSpec::Named(keys) => {
                for key in keys {
                    let matched = match key {
                        CaptureKey::Name(name) => super::resolve_named_capture(caps, &names, name),
                        CaptureKey::Index(index) => {
                            (*index < caps.len()).then(|| caps.get(*index)).flatten()
                        }
                    };
                    captures.push(capture(matched));
                }
            }
        }
        Ok(captures)
    };
    if options.match_limit == Some(0) {
        return Ok(RunResult::MatchLimit);
    }
    if options.match_limit_recursion == Some(0) {
        return Ok(RunResult::MatchLimitRecursion);
    }
    #[cfg(test)]
    if options.global {
        assert!(
            !options.notempty && !options.notempty_atstart,
            "global nonempty modes require the real re:grun helper"
        );
        let mut output = Vec::new();
        let mut matched = false;
        let mut last_end = options.offset;
        let mut position = start;
        loop {
            let caps = regex
                .captures_from_pos(&subject.text, position)
                .ok()
                .flatten();
            let Some(caps) = caps else { break };
            let Some(full) = caps.get(0) else { break };
            if capture_capacity(count)
                .is_some_and(|capacity| super::participating_group_count(&caps) > capacity)
            {
                break;
            }
            let empty = full.start() == full.end();
            matched = true;
            last_end = subject.orig_offset(full.end());
            if !super::captures_nothing(&spec) {
                output
                    .try_reserve(1)
                    .map_err(|_| WorkerFailure::SystemLimit)?;
                output.push(make_captures(&caps)?);
            }
            if empty {
                let Some(next) = subject.text[full.end()..].chars().next() else {
                    break;
                };
                position = full.end() + next.len_utf8();
            } else {
                position = full.end();
            }
        }
        return Ok(if !matched {
            RunResult::Nomatch
        } else if super::captures_nothing(&spec) {
            RunResult::Match { end: last_end }
        } else {
            RunResult::Captures {
                global: true,
                matches: output,
            }
        });
    }
    let caps = match super::find_match(regex, nonempty, &subject.text, start, options) {
        Ok(Some(caps))
            if options.firstline_limit.is_some_and(|limit| {
                caps.get(0)
                    .is_some_and(|matched| subject.orig_offset(matched.start()) > limit)
            }) =>
        {
            return Ok(RunResult::Nomatch);
        }
        Ok(Some(caps)) => caps,
        Ok(None) => return Ok(RunResult::Nomatch),
        Err(fancy_regex::Error::RuntimeError(
            fancy_regex::RuntimeError::BacktrackLimitExceeded,
        )) => return Ok(RunResult::MatchLimit),
        Err(_) => return Ok(RunResult::Nomatch),
    };
    if capture_capacity(count)
        .is_some_and(|capacity| super::participating_group_count(&caps) > capacity)
    {
        return Ok(RunResult::Nomatch);
    }
    if super::captures_nothing(&spec) {
        let end = caps
            .get(0)
            .map_or(options.offset, |m| subject.orig_offset(m.end()));
        return Ok(RunResult::Match { end });
    }
    let mut matches = Vec::new();
    matches
        .try_reserve_exact(1)
        .map_err(|_| WorkerFailure::SystemLimit)?;
    matches.push(make_captures(&caps)?);
    Ok(RunResult::Captures {
        #[cfg(test)]
        global: false,
        matches,
    })
}

#[cfg(test)]
mod oracle_tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Oracle {
        provenance: Provenance,
        entries: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Provenance {
        otp_version: String,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
        subject: String,
        pattern: String,
        capture: Selection,
        capture_type: String,
        #[serde(default)]
        global: bool,
        expected: Expected,
    }
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Selection {
        Keyword(String),
        Names(Vec<String>),
    }
    #[derive(serde::Deserialize)]
    #[serde(tag = "kind")]
    enum Expected {
        #[serde(rename = "nomatch")]
        Nomatch,
        #[serde(rename = "match_groups")]
        Groups { groups: Vec<Span> },
        #[serde(rename = "match_binaries")]
        Binaries { binaries: Vec<String> },
        #[serde(rename = "match_lists")]
        Lists { lists: Vec<String> },
        #[serde(rename = "match_global_index")]
        Global { matches: Vec<Vec<Span>> },
    }
    #[derive(Debug, serde::Deserialize)]
    struct Span {
        start: i64,
        len: i64,
    }

    fn spans(captures: &[Capture]) -> Vec<(i64, i64)> {
        captures
            .iter()
            .map(|capture| {
                capture
                    .span
                    .map_or((-1, 0), |(start, end)| (start as i64, (end - start) as i64))
            })
            .collect()
    }
    fn expected_spans(captures: &[Span]) -> Vec<(i64, i64)> {
        captures
            .iter()
            .map(|capture| (capture.start, capture.len))
            .collect()
    }

    #[test]
    fn re_run_matches_c_beam_pcre2_oracle() {
        let oracle: Oracle = toml::from_str(include_str!("../tests/oracles/re_oracle.toml"))
            .expect("committed oracle parses");
        assert_eq!(oracle.provenance.otp_version, "29.1.2");
        assert!(!oracle.entries.is_empty(), "re_oracle.toml has no entries");
        let total_entries = oracle.entries.len();
        let mut dispatched = 0usize;
        for entry in oracle.entries {
            let capture_spec = match entry.capture {
                Selection::Names(names) => {
                    CaptureSpec::Named(names.into_iter().map(CaptureKey::Name).collect())
                }
                Selection::Keyword(keyword) => match keyword.as_str() {
                    "all" => CaptureSpec::All,
                    "first" => CaptureSpec::First,
                    "none" => CaptureSpec::None,
                    "all_but_first" => CaptureSpec::AllButFirst,
                    "all_names" => CaptureSpec::AllNames,
                    other => panic!("unknown oracle capture {other}"),
                },
            };
            let capture_type = match entry.capture_type.as_str() {
                "index" => CaptureType::Index,
                "binary" => CaptureType::Binary,
                "list" => CaptureType::List,
                other => panic!("unknown oracle type {other}"),
            };
            let options = RunOptions {
                capture_spec,
                capture_type,
                global: entry.global,
                ..RunOptions::default()
            };
            let flags = CompileFlags::default();
            let pattern =
                decode_pattern(entry.pattern.as_bytes(), false).expect("oracle source projects");
            let engine = super::super::compile_engine(&pattern, &flags)
                .unwrap_or_else(|_| panic!("{} failed to compile", entry.name));
            let subject: Arc<[u8]> = entry.subject.into_bytes().into();
            let result = run_engine(&engine, None, &subject, false, &options, None)
                .expect("oracle matching completes");
            match (entry.expected, result) {
                (Expected::Nomatch, RunResult::Nomatch) => {}
                (
                    Expected::Groups { groups },
                    RunResult::Captures {
                        global: false,
                        matches,
                    },
                ) => {
                    assert_eq!(
                        spans(&matches[0]),
                        expected_spans(&groups),
                        "{}",
                        entry.name
                    );
                }
                (
                    Expected::Global { matches: expected },
                    RunResult::Captures {
                        global: true,
                        matches,
                    },
                ) => {
                    assert_eq!(
                        matches
                            .iter()
                            .map(|captures| spans(captures))
                            .collect::<Vec<_>>(),
                        expected
                            .iter()
                            .map(|captures| expected_spans(captures))
                            .collect::<Vec<_>>(),
                        "{}",
                        entry.name
                    );
                }
                (
                    Expected::Binaries { binaries },
                    RunResult::Captures {
                        global: false,
                        matches,
                    },
                ) => {
                    let actual: Vec<_> = matches[0]
                        .iter()
                        .map(|capture| {
                            capture
                                .span
                                .map_or_else(Vec::new, |(start, end)| subject[start..end].to_vec())
                        })
                        .collect();
                    assert_eq!(
                        actual,
                        binaries
                            .into_iter()
                            .map(String::into_bytes)
                            .collect::<Vec<_>>(),
                        "{}",
                        entry.name
                    );
                }
                (
                    Expected::Lists { lists },
                    RunResult::Captures {
                        global: false,
                        matches,
                    },
                ) => {
                    let actual: Vec<String> = matches[0]
                        .iter()
                        .map(|capture| {
                            capture.span.map_or_else(String::new, |(start, end)| {
                                subject[start..end]
                                    .iter()
                                    .copied()
                                    .map(char::from)
                                    .collect()
                            })
                        })
                        .collect();
                    assert_eq!(actual, lists, "{}", entry.name);
                }
                _ => panic!("{} produced a different oracle result shape", entry.name),
            }
            dispatched += 1;
        }
        assert_eq!(
            dispatched, total_entries,
            "every re_oracle.toml entry must be dispatched"
        );
    }
}
