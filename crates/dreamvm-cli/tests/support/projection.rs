//! Projections of captured output and fixture-tree copies.

use std::path::Path;

/// Replace every escript-generated module name (the compiler's synthetic
/// `<scriptstem>_escript__escript__<pid>__<a>__<b>__<c>` identifier, which
/// embeds non-deterministic pid/random bits) with a fixed placeholder, so a
/// bindings-aware oracle comparison of two escript runs -- OTP vs DREAM, or
/// the same engine run twice -- does not spuriously fail on the compiler's
/// incidental naming.
///
/// The generated name always has the shape `<stem>__escript__N__N__N__N`
/// (four `_`-joined numeric groups after the literal `__escript__` marker);
/// this walks the string once, replacing each occurrence.
pub fn normalize_escript_module_names(s: &str) -> String {
    const MARKER: &str = "__escript__";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(marker_pos) = rest.find(MARKER) {
        // Find the start of the synthetic identifier: walk back from the
        // marker over identifier characters (alnum + '_') to the stem start.
        let before_marker = &rest[..marker_pos];
        let stem_start = before_marker
            .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map(|i| i + before_marker[i..].chars().next().map_or(1, char::len_utf8))
            .unwrap_or(0);
        // Walk forward from just after the marker over four `N__`-shaped
        // numeric groups (the pid + three counters).
        let after_marker = &rest[marker_pos + MARKER.len()..];
        let mut end = 0;
        for _ in 0..4 {
            let group_end = after_marker[end..]
                .find(|c: char| !c.is_ascii_digit())
                .map(|i| end + i)
                .unwrap_or(after_marker.len());
            if group_end == end {
                break; // Not a digit group after all; stop consuming.
            }
            end = group_end;
            if after_marker[end..].starts_with("__") {
                end += 2;
            } else {
                break;
            }
        }
        out.push_str(&rest[..stem_start]);
        out.push_str("SCRIPT_MODULE");
        rest = &after_marker[end..];
    }
    out.push_str(rest);
    out
}

/// Keep only the `tag|value` result lines an escript battery emits, in order.
///
/// The escript runtime prints `%`-prefixed warnings and a script's own
/// diagnostics to the group leader; a *result* line is exactly `<tag>|<value>`
/// where `<tag>` is a non-empty token of ascii lowercase / digit / underscore.
/// This is the same projection the `xmerl` / crypto-package differentials use
/// so an OTP-vs-DREAM comparison sees only the load-bearing output, never the
/// runtime's incidental chatter.
pub fn result_lines(output: &str) -> Vec<String> {
    tagged_lines(output, '|')
}

/// Assert two batteries of `tag|value` result lines match, but report a SHORTER
/// DREAM side as a *truncation* (naming the cut point + printing the captured
/// stderr) rather than an unreadable bare list diff.
///
/// A line-list differential can fail two very different ways: a genuine semantic
/// divergence (same row count, different content) or a truncated DREAM
/// transcript -- an internal timeout aborting mid-battery, the driver crashing
/// on a strict match, or the process being killed under load. The second is the
/// env-fragile self-truncation signature (see `.config/nextest.toml`); rendered
/// as a plain `assert_eq!` it
/// looks like an N-way list diff with no hint of the cause. This distinguishes
/// them: when DREAM produced fewer rows, it names how many matched before the
/// cut and prints DREAM's stderr, so a saturated-box failure is diagnosable at a
/// glance instead of mistaken for a real divergence.
pub fn assert_result_lines_match(
    dream: &[String],
    otp: &[String],
    dream_stderr: &str,
    context: &str,
) {
    if dream.len() < otp.len() {
        let matched = dream.iter().zip(otp).take_while(|(d, o)| d == o).count();
        let tail: Vec<&str> = {
            let start = dream.len().saturating_sub(3);
            dream[start..].iter().map(String::as_str).collect()
        };
        panic!(
            "{context}: DREAM run truncated -- produced {} of {} result rows \
             ({matched} matched before the cut). This is the env-fragile \
             self-truncation signature, not necessarily a semantic divergence.\n\
             --- last DREAM rows ---\n{}\n\
             --- expected next OTP row ---\n{}\n\
             --- DREAM stderr ---\n{}",
            dream.len(),
            otp.len(),
            tail.join("\n"),
            otp.get(dream.len()).map(String::as_str).unwrap_or("<none>"),
            dream_stderr.trim(),
        );
    }
    assert_eq!(
        dream, otp,
        "{context}: DREAM result diverged from OTP (equal-or-greater row count, \
         so a genuine per-row divergence, not truncation)"
    );
}

/// Trimmed lines containing `marker`, joined with `\n`.
pub fn verdicts(text: &str, marker: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| line.contains(marker))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Keep lines shaped `<tag><separator><value>` whose tag is a non-empty token
/// of ascii lowercase, digits and underscore. `result_lines(s)` is
/// `tagged_lines(s, '|')`.
pub fn tagged_lines(output: &str, separator: char) -> Vec<String> {
    output
        .lines()
        .filter(|l| {
            l.split_once(separator).is_some_and(|(tag, _)| {
                !tag.is_empty()
                    && tag
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
        })
        .map(str::to_string)
        .collect()
}

/// Recursively copy `src` into `dst`, skipping any entry named in `skip`.
pub fn copy_tree(src: &Path, dst: &Path, skip: &[&str]) {
    std::fs::create_dir_all(dst).expect("create dst dir");
    for entry in std::fs::read_dir(src).expect("read_dir src") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        if skip.iter().any(|skipped| name == *skipped) {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_tree(&from, &to, skip);
        } else {
            std::fs::copy(&from, &to).expect("copy file");
        }
    }
}
