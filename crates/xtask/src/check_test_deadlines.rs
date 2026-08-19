//! `cargo xtask check-test-deadlines` -- a test's own deadline must be able to
//! fire before the runner's cap kills it.
//!
//! ## The defect class
//!
//! A differential test that drives a child VM carries its own wall-clock
//! deadline, and when that deadline fires it panics with the child's captured
//! stdout and stderr: which leg timed out, what the engine printed, how far it
//! got. `cargo nextest` also bounds the test, from outside, with the
//! `slow-timeout` in `.config/nextest.toml` -- and its bound is a `SIGKILL`
//! followed by "test timed out".
//!
//! Whichever fires first decides what a wedge looks like. When the test's
//! internal budgets sum PAST the cap that applies to it, the cap always wins,
//! the internal deadline is unreachable code, and it is unreachable exactly
//! when it would be worth the most. `dream_rebar3_compile_and_eunit_matches_otp`
//! held 840 seconds of internal budget against 6.5 seconds of measured work,
//! under a 180-second cap; `dream_protocol_consolidation_matches_otp` summed to
//! exactly the cap, so its deadline could not fire even in principle.
//!
//! ## What the check reads
//!
//! Deliberately blunt: it sums the `Duration::from_secs` literals in each
//! `#[test]` body and compares that against the cap `.config/nextest.toml`
//! gives that test. It does not evaluate the test -- a budget expressed as a
//! computed value is invisible to it, and a `from_secs` that is not a deadline
//! at all counts anyway. Both are acceptable for the question being asked: the
//! interesting cases are tests that state their budgets as constants, which is
//! all of them today, and a false positive is one waiver line away.
//!
//! `#[ignore]`d tests are EXEMPT, not merely skipped. They do not run in the
//! default suite at all; the acceptance recipes run them through `cargo test
//! -- --ignored`, which is not nextest and applies no cap of any kind. There is
//! no ordering to invert.
//!
//! One recipe is the exception and worth knowing about: `just plt-check` runs
//! `dream_built_plt_matches_otp_analysis` under `cargo nextest --run-ignored
//! only`, which is why that test has a scoped override in
//! `.config/nextest.toml`. It states no internal budget at all, so exempting it
//! costs nothing today. An `#[ignore]`d test that both states a budget and is
//! run through nextest would need this exemption narrowed.
//!
//! Only `crates/*/tests/` is scanned, for two reasons. It is the workspace
//! nextest surface -- the example projects and `tests/external-consumers` are
//! separate Cargo workspaces driven by `cargo test` with no cap, so a budget
//! there has nothing to be inverted against. And the defect is specifically
//! about a deadline whose panic carries A CHILD PROCESS's output, which means
//! the test starts a child; the unit tests compiled into a crate's lib test
//! binary do not, and their `Duration::from_secs` literals are overwhelmingly
//! data rather than deadlines. Scanning `src/` too produced four false
//! positives on the first run, one of them a certificate validity window of
//! 1 783 166 400 seconds.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A test whose internal budget already exceeds its cap, with the measurement
/// that says so and where the fix is tracked.
///
/// These are not exceptions to the rule; they are the backlog this check was
/// written from. Each was found by the scan that motivated the check, measured
/// in a debug build, and queued in `docs/process/backlog.md`. The check fails
/// on a waiver that has become unnecessary, so the list cannot outlive the
/// work, and deleting a name is the last step of fixing one.
///
/// Eight of the original nine were already resized or given a scoped cap
/// before this check landed, and are deleted from here accordingly. The one
/// that remains wants a look rather than a constant: it returns in 0.4s
/// against a 245s budget because the acceptance fixture it needs is absent, its
/// 240s is spent on the two cheapest legs it has, and the leg that can actually
/// wedge -- booting the acceptance Phoenix app on DREAM's interpreter -- has no
/// deadline at all. Sizing the request legs down would clear the scan and leave
/// the real hazard exactly as unbounded.
const WAIVED: &[&str] = &["session_cookie_round_trip_returns_200"];

/// One `#[test]` and what it asks for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TestBudget {
    pub(crate) name: String,
    pub(crate) budget: Duration,
    pub(crate) file: PathBuf,
}

/// The nextest cap that applies to a test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Cap {
    pub(crate) limit: Duration,
    /// The override that set it, for the message. `None` is the profile
    /// default.
    pub(crate) from: Option<String>,
}

pub(crate) fn cmd_check_test_deadlines() -> Result<(), String> {
    let root = crate::oracle::workspace_root()?;
    let config = root.join(".config/nextest.toml");
    let caps = NextestCaps::parse(
        &fs::read_to_string(&config)
            .map_err(|error| format!("reading {}: {error}", config.display()))?,
    )?;

    let mut files = Vec::new();
    for crate_dir in fs::read_dir(root.join("crates"))
        .map_err(|error| format!("read crates directory: {error}"))?
    {
        let crate_dir = crate_dir.map_err(|error| format!("read a crates entry: {error}"))?;
        let tests = crate_dir.path().join("tests");
        if tests.is_dir() {
            collect_rust_files(&tests, &mut files)?;
        }
    }
    files.sort();

    let mut inverted: BTreeMap<String, (TestBudget, Cap)> = BTreeMap::new();
    let mut scanned = 0usize;
    for file in &files {
        let source = fs::read_to_string(file)
            .map_err(|error| format!("reading {}: {error}", file.display()))?;
        for budget in test_budgets(&source, file) {
            scanned += 1;
            let cap = caps.for_test(&budget.name);
            // `>=`, not `>`. A budget that EQUALS the cap is inverted just as
            // completely: the two deadlines expire at the same instant and the
            // external `SIGKILL` is what the reporter sees. Three of the tests
            // this check was written from sum to exactly 180s.
            if budget.budget >= cap.limit {
                inverted.insert(budget.name.clone(), (budget, cap));
            }
        }
    }

    let mut problems = Vec::new();
    for (name, (budget, cap)) in &inverted {
        if WAIVED.contains(&name.as_str()) {
            continue;
        }
        let source = cap
            .from
            .as_deref()
            .map_or_else(|| "the profile default".to_owned(), |f| format!("`{f}`"));
        problems.push(format!(
            "  {name} ({}) budgets {}s against a {}s cap from {source}",
            budget.file.display(),
            budget.budget.as_secs(),
            cap.limit.as_secs(),
        ));
    }

    // A waiver that no longer describes anything is worse than no waiver: it
    // reads as a known problem while the problem is gone, and it silently
    // covers the next test that takes the name.
    for waived in WAIVED {
        if !inverted.contains_key(*waived) {
            problems.push(format!(
                "  {waived} no longer exceeds its cap; delete it from WAIVED in \
                 crates/xtask/src/check_test_deadlines.rs"
            ));
        }
    }

    if problems.is_empty() {
        eprintln!(
            "check-test-deadlines: {scanned} runnable test(s); every internal deadline can \
             fire before its nextest cap ({} waived, see docs/process/backlog.md)",
            WAIVED.len()
        );
        return Ok(());
    }
    Err(format!(
        "{} test(s) have an internal deadline their nextest cap can never let fire. The cap \
         SIGKILLs first, so a wedge reports \"test timed out\" instead of which leg stopped and \
         what the child printed.\n{}\nFix by sizing the budgets to measured work, or raise the \
         cap with a scoped `[[profile.default.overrides]]` in .config/nextest.toml where \
         measurement says the work needs it.",
        problems.len(),
        problems.join("\n")
    ))
}

/// Every runnable `#[test]` in `source` and the seconds it budgets itself.
///
/// Attribute-driven rather than syntax-tree driven: the question is only "is
/// this a test, is it ignored, and what constants does its body name", and a
/// line scan answers all three without making the check depend on parsing
/// every macro in the workspace.
pub(crate) fn test_budgets(source: &str, file: &Path) -> Vec<TestBudget> {
    let mut found = Vec::new();
    let bytes: Vec<&str> = source.lines().collect();
    let mut attributes: Vec<&str> = Vec::new();
    let mut offset = 0usize;

    for line in &bytes {
        let trimmed = line.trim();
        let line_start = offset;
        offset += line.len() + 1;

        if trimmed.starts_with("#[") || trimmed.starts_with("#!") {
            attributes.push(trimmed);
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }

        let is_test = attributes
            .iter()
            .any(|attribute| attribute.contains("[test]") || attribute.contains("::test]"));
        let is_ignored = attributes
            .iter()
            .any(|attribute| attribute.starts_with("#[ignore"));
        let name = trimmed
            .split_once("fn ")
            .and_then(|(_, tail)| tail.split(['(', '<', ' ']).next())
            .map(str::to_owned);
        attributes.clear();

        if !is_test || is_ignored {
            continue;
        }
        let (Some(name), Some(body)) = (name, body_after(source, line_start)) else {
            continue;
        };
        let budget = summed_from_secs(body);
        if budget > Duration::ZERO {
            found.push(TestBudget {
                name,
                budget,
                file: file.to_path_buf(),
            });
        }
    }
    found
}

/// The text between the first `{` at or after `from` and its matching `}`.
///
/// Braces inside strings, chars and comments are skipped: a test body that
/// prints `"{}"` would otherwise close itself early and hide every budget
/// below it.
fn body_after(source: &str, from: usize) -> Option<&str> {
    let mut chars = source[from..].char_indices();
    let mut depth = 0usize;
    let mut start = None;
    let mut in_string = false;
    let mut in_char = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut escaped = false;
    let mut previous = '\0';

    while let Some((index, ch)) = chars.next() {
        if in_line_comment {
            if ch == '\n' {
                in_line_comment = false;
            }
            previous = ch;
            continue;
        }
        if in_block_comment {
            if previous == '*' && ch == '/' {
                in_block_comment = false;
                previous = '\0';
                continue;
            }
            previous = ch;
            continue;
        }
        if in_string || in_char {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if (in_string && ch == '"') || (in_char && ch == '\'') {
                in_string = false;
                in_char = false;
            }
            previous = ch;
            continue;
        }
        match ch {
            '/' if previous == '/' => in_line_comment = true,
            '*' if previous == '/' => in_block_comment = true,
            '"' => in_string = true,
            '\'' if opens_a_char_literal(&chars) => in_char = true,
            '{' => {
                if depth == 0 {
                    start = Some(index + 1);
                }
                depth += 1;
            }
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&source[from + start?..from + index]);
                }
            }
            _ => {}
        }
        previous = ch;
    }
    None
}

/// Whether a `'` just consumed opens a char literal rather than a lifetime.
///
/// A char literal is `'X'` or `'\...'`; a lifetime is `'` followed by an
/// identifier and no closing quote. Getting this wrong is not cosmetic: read
/// `<'a>` as an unterminated char literal and the scanner swallows the rest of
/// the function, silently reporting a budget of zero for a test that has one.
fn opens_a_char_literal(rest: &std::str::CharIndices<'_>) -> bool {
    let mut lookahead = rest.clone();
    match lookahead.next().map(|(_, ch)| ch) {
        // An escape is always a char literal: no lifetime starts with `\`.
        Some('\\') => true,
        Some(_) => lookahead.next().is_some_and(|(_, ch)| ch == '\''),
        None => false,
    }
}

/// The sum of every `from_secs(<literal>)` in `body`.
fn summed_from_secs(body: &str) -> Duration {
    let mut total = 0u64;
    let mut rest = body;
    while let Some(at) = rest.find("from_secs(") {
        rest = &rest[at + "from_secs(".len()..];
        let digits: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_digit() || *ch == '_')
            .filter(char::is_ascii_digit)
            .collect();
        if let Ok(seconds) = digits.parse::<u64>() {
            total = total.saturating_add(seconds);
        }
    }
    Duration::from_secs(total)
}

/// The `slow-timeout` ladder from `.config/nextest.toml`.
#[derive(Debug)]
pub(crate) struct NextestCaps {
    default: Duration,
    /// In file order, because nextest takes the FIRST override that both
    /// matches and sets the setting being looked up.
    overrides: Vec<CapOverride>,
}

#[derive(Debug)]
struct CapOverride {
    /// Substrings from the filter's `test(...)` predicates.
    names: Vec<String>,
    limit: Duration,
    filter: String,
}

impl NextestCaps {
    /// Read the default cap and every override that sets one.
    ///
    /// Hand-parsed rather than deserialised into nextest's own types: xtask
    /// does not depend on nextest, and the shape needed here is two keys and a
    /// filter string.
    ///
    /// # Errors
    ///
    /// Returns an error when an override that sets a cap uses a filter
    /// predicate this check cannot evaluate. Guessing would silently pick the
    /// wrong cap for some test, so the check asks to be taught instead.
    pub(crate) fn parse(config: &str) -> Result<Self, String> {
        let mut default = None;
        let mut overrides = Vec::new();
        let mut section = String::new();
        let mut filter: Option<String> = None;
        let mut collecting_filter = false;
        let mut limit: Option<Duration> = None;

        let flush = |filter: &mut Option<String>,
                     limit: &mut Option<Duration>,
                     overrides: &mut Vec<CapOverride>|
         -> Result<(), String> {
            match (filter.clone(), *limit) {
                (Some(text), Some(limit)) => overrides.push(CapOverride {
                    names: test_predicates(&text)?,
                    limit,
                    filter: text.split_whitespace().collect::<Vec<_>>().join(" "),
                }),
                // An unfiltered override applies to EVERY test, so reading it
                // as "no override" would silently under-report the cap for the
                // whole workspace. There is no such block today; if one
                // appears it has to be understood, not ignored.
                (None, Some(_)) => {
                    return Err(
                        "`.config/nextest.toml` sets a slow-timeout on an override with no \
                         filter, which caps every test; teach `NextestCaps::parse` in \
                         crates/xtask/src/check_test_deadlines.rs what that means"
                            .to_owned(),
                    );
                }
                _ => {}
            }
            *filter = None;
            *limit = None;
            Ok(())
        };

        for line in config.lines() {
            let trimmed = line.trim();
            if collecting_filter {
                if let Some(end) = trimmed.strip_suffix("'''") {
                    filter.get_or_insert_default().push_str(end);
                    collecting_filter = false;
                } else {
                    filter.get_or_insert_default().push_str(trimmed);
                    filter.get_or_insert_default().push(' ');
                }
                continue;
            }
            if trimmed.starts_with('[') {
                flush(&mut filter, &mut limit, &mut overrides)?;
                section = trimmed.to_owned();
                continue;
            }
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            if let Some(value) = trimmed.strip_prefix("filter") {
                let value = value.trim_start_matches([' ', '=']).trim();
                if let Some(start) = value.strip_prefix("'''") {
                    collecting_filter = true;
                    filter = Some(format!("{start} "));
                } else {
                    filter = Some(value.trim_matches(['\'', '"']).to_owned());
                }
                continue;
            }
            if let Some(value) = trimmed.strip_prefix("slow-timeout") {
                let parsed = slow_timeout(value)?;
                if section == "[profile.default]" {
                    default = Some(parsed);
                } else {
                    limit = Some(parsed);
                }
            }
        }
        flush(&mut filter, &mut limit, &mut overrides)?;

        Ok(Self {
            default: default
                .ok_or("`.config/nextest.toml` has no [profile.default] slow-timeout")?,
            overrides,
        })
    }

    /// The cap that applies to `name`.
    pub(crate) fn for_test(&self, name: &str) -> Cap {
        for candidate in &self.overrides {
            if candidate
                .names
                .iter()
                .any(|needle| name.contains(needle.as_str()))
            {
                return Cap {
                    limit: candidate.limit,
                    from: Some(candidate.filter.clone()),
                };
            }
        }
        Cap {
            limit: self.default,
            from: None,
        }
    }
}

/// `period` times `terminate-after` -- the point at which nextest SIGKILLs.
fn slow_timeout(value: &str) -> Result<Duration, String> {
    let period = value
        .split_once("period")
        .and_then(|(_, tail)| tail.split('"').nth(1))
        .ok_or_else(|| format!("slow-timeout without a period: {value}"))?;
    let seconds: u64 = period
        .trim_end_matches('s')
        .parse()
        .map_err(|_| format!("slow-timeout period is not whole seconds: {period}"))?;
    let terminate_after: u64 = value
        .split_once("terminate-after")
        .and_then(|(_, tail)| {
            tail.trim_start_matches([' ', '='])
                .split([' ', ',', '}'])
                .next()
        })
        .ok_or_else(|| format!("slow-timeout without a terminate-after: {value}"))?
        .parse()
        .map_err(|_| format!("slow-timeout terminate-after is not a count: {value}"))?;
    Ok(Duration::from_secs(seconds * terminate_after))
}

/// The `test(...)` needles in a nextest filter expression.
///
/// # Errors
///
/// Returns an error for any other predicate. A cap-setting override filtered
/// by `binary(...)` or `package(...)` would silently apply to tests this check
/// cannot identify, and a check that quietly uses the wrong cap is worse than
/// one that asks to be extended.
fn test_predicates(filter: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    let mut rest = filter;
    while let Some(at) = rest.find('(') {
        let predicate = rest[..at]
            .rsplit(['|', '&', '!', '(', ')', ' '])
            .find(|word| !word.is_empty())
            .unwrap_or("");
        let close = rest[at..]
            .find(')')
            .ok_or_else(|| format!("unbalanced filter expression: {filter}"))?;
        let argument = &rest[at + 1..at + close];
        match predicate {
            "test" => {
                if argument.starts_with('/') {
                    return Err(format!(
                        "`{filter}` filters by regex, which this check does not evaluate; teach \
                         `test_predicates` in crates/xtask/src/check_test_deadlines.rs how to \
                         match it"
                    ));
                }
                names.push(argument.to_owned());
            }
            other => {
                return Err(format!(
                    "`{filter}` sets a slow-timeout using the `{other}(...)` predicate, which \
                     this check cannot evaluate; teach `test_predicates` in \
                     crates/xtask/src/check_test_deadlines.rs how to match it"
                ));
            }
        }
        rest = &rest[at + close + 1..];
    }
    Ok(names)
}

fn collect_rust_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in
        fs::read_dir(dir).map_err(|error| format!("read directory {}: {error}", dir.display()))?
    {
        let entry = entry.map_err(|error| format!("read {} entry: {error}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            // A crate's own build output, when someone has built inside the
            // worktree. Nothing under it is a source file this check owns.
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            collect_rust_files(&path, files)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
[profile.default]
slow-timeout = { period = "60s", terminate-after = 3 }
fail-fast = false

[test-groups.cli-subprocesses]
max-threads = 8

[[profile.default.overrides]]
filter = 'package(dreamvm-cli)'
test-group = 'cli-subprocesses'

[[profile.default.overrides]]
filter = 'test(heart_watchdog_matches_otp)'
slow-timeout = { period = "60s", terminate-after = 4 }

[[profile.default.overrides]]
filter = 'test(one_thing) | test(another_thing)'
slow-timeout = { period = "60s", terminate-after = 6 }
"#;

    /// The default is what almost every test runs under, and an override that
    /// sets no cap must not be mistaken for one that does -- the
    /// `package(dreamvm-cli)` entry above sets only a test group.
    #[test]
    fn a_test_with_no_override_gets_the_profile_default() {
        let caps = NextestCaps::parse(CONFIG).expect("parse");
        assert_eq!(
            caps.for_test("some_ordinary_test").limit,
            Duration::from_secs(180)
        );
    }

    /// `period * terminate-after` is the kill boundary; the period alone is
    /// only when nextest starts WARNING, and reading it as the cap would make
    /// every override look three times tighter than it is.
    #[test]
    fn an_override_caps_at_period_times_terminate_after() {
        let caps = NextestCaps::parse(CONFIG).expect("parse");
        assert_eq!(
            caps.for_test("heart_watchdog_matches_otp").limit,
            Duration::from_secs(240)
        );
        assert_eq!(
            caps.for_test("prefix_another_thing_suffix").limit,
            Duration::from_secs(360),
            "nextest's `test(...)` is a substring match, not an exact one"
        );
    }

    /// The real config has to parse, or the check is measuring a fiction.
    #[test]
    fn the_committed_nextest_config_parses() {
        let root = crate::oracle::workspace_root().expect("workspace root");
        let config = fs::read_to_string(root.join(".config/nextest.toml")).expect("nextest config");
        let caps = NextestCaps::parse(&config).expect("the committed config must parse");
        assert_eq!(
            caps.for_test("anything_unmatched").limit,
            Duration::from_secs(180)
        );
        assert_eq!(
            caps.for_test("dream_built_plt_matches_otp_analysis").limit,
            Duration::from_secs(720)
        );
    }

    /// An override with a cap and no filter applies to everything. Reading it
    /// as "no override" would under-report the cap for the whole workspace.
    #[test]
    fn an_unfiltered_cap_setting_override_is_an_error() {
        let config = r#"
[profile.default]
slow-timeout = { period = "60s", terminate-after = 3 }

[[profile.default.overrides]]
slow-timeout = { period = "60s", terminate-after = 99 }
"#;
        let error = NextestCaps::parse(config).expect_err("an unfiltered cap is ambiguous");
        assert!(error.contains("no filter"), "{error}");
    }

    /// A cap-setting override this check cannot evaluate must stop the check
    /// rather than silently fall through to the default.
    #[test]
    fn an_unknown_predicate_on_a_cap_setting_override_is_an_error() {
        let config = r#"
[profile.default]
slow-timeout = { period = "60s", terminate-after = 3 }

[[profile.default.overrides]]
filter = 'binary(embedded_application_boot)'
slow-timeout = { period = "60s", terminate-after = 6 }
"#;
        let error = NextestCaps::parse(config).expect_err("binary() is not evaluated");
        assert!(error.contains("binary(...)"), "{error}");
    }

    /// The scan's whole job: sum the constants, and leave `#[ignore]`d tests
    /// alone because the acceptance suite runs those under no cap at all.
    #[test]
    fn budgets_are_summed_per_test_and_ignored_tests_are_exempt() {
        let source = r#"
#[test]
fn a_bounded_test() {
    let first = Duration::from_secs(60);
    let second = Duration::from_secs(120);
    assert!(first < second);
}

#[test]
#[ignore = "acceptance only"]
fn an_ignored_test() {
    let generous = Duration::from_secs(900);
}

#[test]
fn a_test_with_no_deadline() {
    assert_eq!(1, 1);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "a_bounded_test");
        assert_eq!(found[0].budget, Duration::from_secs(180));
    }

    /// A brace inside a string literal used to close the body early, which
    /// hid every budget below it -- a silent under-count is the one failure
    /// mode a check like this cannot afford.
    #[test]
    fn a_brace_in_a_string_does_not_end_the_body() {
        let source = r#"
#[test]
fn prints_a_brace() {
    println!("{}", "}");
    let budget = Duration::from_secs(300);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(300));
    }

    /// A lifetime is not a char literal. Reading `'a` as one swallows the rest
    /// of the function and, again, under-counts silently.
    #[test]
    fn a_lifetime_does_not_open_a_char_literal() {
        let source = r#"
#[test]
fn borrows_with_a_lifetime() {
    fn helper<'a>(text: &'a str) -> &'a str { text }
    let budget = Duration::from_secs(240);
    assert_eq!(helper("x"), "x");
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(240));
    }
}
