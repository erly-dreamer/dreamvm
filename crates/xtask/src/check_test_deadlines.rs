//! `cargo xtask check-test-deadlines` -- a test's own deadline must be able to
//! fire before the runner's cap kills it.
//!
//! ## The defect class
//!
//! A differential test that drives a child VM carries its own wall-clock
//! deadline, and when that deadline fires it panics with the child's captured
//! stdout and stderr: which leg timed out, what the engine printed, how far it
//! got. `cargo nextest` also bounds the test, from outside, with the
//! `slow-timeout` in `.config/nextest.toml` -- at the threshold it terminates
//! the test (SIGTERM, then SIGKILL after a grace period) and reports "test
//! timed out".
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
//! It sums what each `#[test]` body spends and compares that against the cap
//! `.config/nextest.toml` gives that test. Four things count, and every one
//! after the first is there because summing literals alone reads a fixed test
//! as fixed when it is not:
//!
//! 1. Bare `Duration::from_secs` / `from_millis` literals.
//! 2. A NAMED budget, once per USE. `memsup_largest_process_spans_every_scheduler`
//!    declared one 60-second `CONTENDED_VM_TIMEOUT` and spent it on three
//!    sequential waits: 60 seconds of literal, 180 seconds of deadline, and a
//!    tie with the 180-second cap that a literal sum cannot see. Only a name a
//!    declaration binds to nothing but a duration resolves -- `let reference =
//!    run_bounded(cmd, Duration::from_secs(20));` binds a RESULT, and charging
//!    20 seconds for every later mention of `reference` invents budget that is
//!    not there.
//! 3. `scaled(..)` at its DEBUG value. `support::scaled` multiplies by ten under
//!    `debug_assertions`, and every ordinary nextest sweep is a debug build, so
//!    a leg written as `scaled(from_secs(8))` races the cap as 80 seconds.
//! 4. The wall-clock bound of a `support::run_bounded` / `output_bounded`
//!    call, charged once per call to the function or closure that runs it.
//!    Those helpers run the child in its own process group and kill the group
//!    when the child exits or at the bound, and the bound is written where the
//!    child is spawned: most of them are one function or one closure down from
//!    the test that pays, which is why this axis resolves calls where the
//!    `Duration` axis does not need to. The helper may be in the same file or
//!    in one of the crate's helper modules -- a `tests/` file that declares no
//!    test, such as `support/` -- which every test file in the crate can call.
//!    A bound this axis reads is blanked from the `Duration` axis so it is
//!    charged once.
//!
//! Still deliberately blunt about the rest: it does not evaluate the test, so a
//! budget computed at run time is invisible to it, a `from_secs` that is not a
//! deadline counts anyway, a name mentioned in a comment inside the body counts
//! as a use, and a `Duration` budget that lives entirely in a helper is not
//! seen. A false positive is one waiver line away; the sum is a lower bound,
//! so a clean run is weaker evidence than a finding.
//!
//! One thing it deliberately does NOT check is how TIGHT a bound is. The
//! sendfile differential that motivated the bounded-run axis was killed by a
//! 25s bound against 18s of measured debug work -- a 1.4x margin, not an
//! inversion, and 50s against a 180s cap. Sizing a bound to its work is
//! measurement, and this check has none.
//!
//! A bare-integer bound handed to some OTHER program is knowingly left out:
//! `--timeout-ms` on `dreamvm cluster global-converge` (all forwarding a
//! caller's `u64`) and `--max-time` on `curl`. Reading those needs a table of
//! which flag means wall-clock for which program, and none of them inverts:
//! their tests budget 8s, 8s and 10s against a 180s cap.
//!
//! The layer under a bounded PTY driver is invisible for a better reason.
//! Those drivers are Python programs embedded in raw string literals, and each
//! self-caps on its own `HARD_CAP` and PRINTS what it had reached. Reading it
//! would mean parsing another language out of a string literal. The bounded
//! run's wall bounds it from above, so charging that wall is a ceiling on both.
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
/// in a debug build, and queued in the project backlog. The check fails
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
///
/// Re-derive it against the CHECK, not only against the tree. What the check
/// counts is not fixed: teaching it to charge a named budget once per use, to
/// read `scaled(..)` at its debug value, and to read a bounded run's wall
/// through the helper that spawns it each moved tests across the cap without a
/// line of test source changing. The last of those found six, and their scoped
/// caps are in `.config/nextest.toml` rather than here, because a cap that the
/// measurement supports fixes the ordering where a waiver only records it.
const WAIVED: &[&str] = &[];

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
    let root = crate::workspace::workspace_root()?;
    let config = root.join(".config/nextest.toml");
    let caps = NextestCaps::parse(
        &fs::read_to_string(&config)
            .map_err(|error| format!("reading {}: {error}", config.display()))?,
    )?;

    let mut crates = Vec::new();
    let mut conflicts: Vec<String> = Vec::new();
    for crate_dir in fs::read_dir(root.join("crates"))
        .map_err(|error| format!("read crates directory: {error}"))?
    {
        let crate_dir = crate_dir.map_err(|error| format!("read a crates entry: {error}"))?;
        let tests = crate_dir.path().join("tests");
        if tests.is_dir() {
            let mut files = Vec::new();
            for file in crate::workspace::rust_files_where(&tests, |_| true)? {
                let source = fs::read_to_string(&file)
                    .map_err(|error| format!("reading {}: {error}", file.display()))?;
                files.push((file, source));
            }
            files.sort();
            for (file, source) in &files {
                for name in conflicting_consts(source) {
                    conflicts.push(format!(
                        "  {} declares const `{name}` more than once with different values; \
                         the check keeps one value per name per file, so rename one",
                        file.display()
                    ));
                }
            }
            for name in helper_const_conflicts(files.iter().map(|(_, source)| source.as_str())) {
                conflicts.push(format!(
                    "  the helper modules under {}/tests declare const `{name}` more than once \
                     with different values; rename one",
                    crate_dir.path().display()
                ));
            }
            crates.push(files);
        }
    }

    let mut inverted: BTreeMap<String, (TestBudget, Cap)> = BTreeMap::new();
    let mut scanned = 0usize;
    for files in &crates {
        let shared = shared_spawner_budgets(files.iter().map(|(_, source)| source.as_str()));
        for (file, source) in files {
            for budget in test_budgets(source, file, &shared) {
                scanned += 1;
                let cap = caps.for_test(&budget.name);
                // `>=`, not `>`. A budget that EQUALS the cap is inverted just
                // as completely: the two deadlines expire at the same instant
                // and the external termination is what the reporter sees.
                // Three of the tests this check was written from sum to
                // exactly 180s.
                if budget.budget >= cap.limit {
                    inverted.insert(budget.name.clone(), (budget, cap));
                }
            }
        }
    }

    let mut problems = conflicts;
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
             fire before its nextest cap, reading `scaled` budgets at the default debug \
             factor of {DEBUG_TIMEOUT_SCALE} ({} waived; see check_test_deadlines.rs)",
            WAIVED.len()
        );
        return Ok(());
    }
    Err(format!(
        "{} test(s) have an internal deadline their nextest cap can never let fire. The cap \
         terminates the test first, so a wedge reports \"test timed out\" instead of which leg \
         stopped and what the child printed.\n{}\nFix by sizing the budgets to measured work, or \
         raise the cap with a scoped `[[profile.default.overrides]]` in .config/nextest.toml \
         where measurement says the work needs it.",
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
///
/// `shared` is what one call to each helper in the crate's helper modules
/// spends (see [`shared_spawner_budgets`]); a function this file declares
/// under the same name takes its place.
pub(crate) fn test_budgets(
    source: &str,
    file: &Path,
    shared: &BTreeMap<String, u64>,
) -> Vec<TestBudget> {
    // File scope, not body scope, and deliberately: a `const` declared inside
    // one test body lands here too. Names are SCREAMING and a collision across
    // two tests in one file would have to be two different budgets under one
    // name, which is a source problem rather than a scanning one.
    let consts = file_consts(source).values;
    let spawners = spawner_budgets(source, &consts, shared);
    let mut found = Vec::new();
    let mut attributes: Vec<String> = Vec::new();
    // An attribute that spans lines is collected whole before it is read.
    let mut open_attribute: Option<(String, i32)> = None;
    let mut line_start = 0usize;

    for line in source.split_inclusive('\n') {
        let start = line_start;
        line_start += line.len();
        let trimmed = line.trim();

        if let Some((mut text, depth)) = open_attribute.take() {
            text.push(' ');
            text.push_str(trimmed);
            let depth = depth + bracket_balance(trimmed);
            if depth > 0 {
                open_attribute = Some((text, depth));
            } else {
                attributes.push(text);
            }
            continue;
        }
        if trimmed.starts_with("#[") || trimmed.starts_with("#!") {
            let depth = bracket_balance(trimmed);
            if depth > 0 {
                open_attribute = Some((trimmed.to_owned(), depth));
            } else {
                attributes.push(trimmed.to_owned());
            }
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }

        let is_test = attributes
            .iter()
            .any(|attribute| is_test_attribute(attribute));
        let is_ignored = attributes
            .iter()
            .any(|attribute| attribute_path(attribute) == "ignore");
        let name = trimmed
            .split_once("fn ")
            .and_then(|(_, tail)| tail.split(['(', '<', ' ']).next())
            .map(str::to_owned);
        attributes.clear();

        if !is_test || is_ignored {
            continue;
        }
        let (Some(name), Some(body)) = (name, body_after(source, start)) else {
            continue;
        };
        let budget = summed_budget(body, &consts, &spawners);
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

/// Opening minus closing square brackets on one attribute line.
fn bracket_balance(line: &str) -> i32 {
    blank_lexemes(line, true, true)
        .bytes()
        .fold(0, |depth, byte| match byte {
            b'[' => depth + 1,
            b']' => depth - 1,
            _ => depth,
        })
}

/// The path an attribute names: `test` for `#[test]`, `tokio::test` for
/// `#[tokio::test(flavor = "x")]`, `ignore` for `#[ignore = "why"]`.
fn attribute_path(attribute: &str) -> &str {
    let inner = attribute.strip_prefix("#[").unwrap_or(attribute);
    let end = inner
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_' || ch == ':'))
        .unwrap_or(inner.len());
    &inner[..end]
}

/// The attribute paths `attribute` can put on the item: its own, and for
/// `cfg_attr(pred, a, b)` the paths of `a` and `b`.
///
/// A conditional `ignore` is not read as an ignore, which errs toward charging
/// a test the check could have skipped. A conditional `test` is read as a test
/// whatever its predicate, for the same reason.
fn attribute_paths(attribute: &str) -> Vec<&str> {
    let path = attribute_path(attribute);
    if path != "cfg_attr" {
        return vec![path];
    }
    let masked = blank_lexemes(attribute, true, true);
    let Some(open) = masked.find('(') else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    let mut depth = 0i32;
    let mut piece = open + 1;
    let mut first = true;
    for (index, byte) in masked.bytes().enumerate().skip(open) {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        if (byte == b',' && depth == 1) || depth == 0 {
            if !first {
                paths.push(attribute_path(attribute[piece..index].trim_start()));
            }
            first = false;
            piece = index + 1;
            if depth == 0 {
                break;
            }
        }
    }
    paths
}

/// Whether `attribute` marks a test: `#[test]`, a path-qualified
/// `#[tokio::test]`, a parameterized `#[dreamvm::test(..)]`, or a conditional
/// `#[cfg_attr(.., test)]`.
fn is_test_attribute(attribute: &str) -> bool {
    attribute_paths(attribute)
        .iter()
        .any(|path| path.rsplit("::").next() == Some("test"))
}

/// The text between the first `{` at or after `from` and its matching `}`.
///
/// Braces inside strings, chars and comments are skipped: a test body that
/// prints `"{}"` would otherwise close itself early and hide every budget
/// below it.
fn body_after(source: &str, from: usize) -> Option<&str> {
    let (start, end) = block_at(source, from)?;
    Some(&source[start..end])
}

/// The same block as [`body_after`], as the byte range `(inner start, closing
/// brace)` instead of the text.
///
/// A closure declaration has to be blanked out of its enclosing body once its
/// budget has been charged, and blanking needs the offset of the brace that
/// ends it, not the text between the braces.
fn block_at(source: &str, from: usize) -> Option<(usize, usize)> {
    let bytes = source.as_bytes();
    let mut at = from;
    let mut depth = 0usize;
    let mut start = None;

    while at < bytes.len() {
        if let Some((_, end)) = lexeme_at(source, at) {
            at = end;
            continue;
        }
        match bytes[at] {
            b'{' => {
                if depth == 0 {
                    start = Some(at + 1);
                }
                depth += 1;
            }
            b'}' => {
                // A `}` before any `{` closes an enclosing block, not one that
                // starts here: a bodyless `fn` declaration in a trait, say,
                // whose scan runs on to the brace ending the trait. There is no
                // block at `from`, and pretending otherwise used to underflow.
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    return Some((start?, at));
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

/// What [`lexeme_at`] found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lexeme {
    Comment,
    Literal,
}

/// The comment, string, raw string or char literal that starts at byte `at`,
/// and the offset just past it.
///
/// This is the one place the scanners learn where Rust text is not code: block
/// comments nest, a raw string ends only at its own hash count, and a `'` opens
/// a char literal only when it is not a lifetime. `at` must be a char boundary
/// (every caller steps over whole lexemes or ASCII bytes). An unterminated
/// lexeme runs to the end of the text.
fn lexeme_at(text: &str, at: usize) -> Option<(Lexeme, usize)> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    match bytes[at] {
        b'/' if bytes.get(at + 1) == Some(&b'/') => {
            let end = text[at..].find('\n').map_or(len, |index| at + index);
            Some((Lexeme::Comment, end))
        }
        b'/' if bytes.get(at + 1) == Some(&b'*') => {
            let mut depth = 1usize;
            let mut index = at + 2;
            while index < len && depth > 0 {
                if bytes[index..].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else if bytes[index..].starts_with(b"*/") {
                    depth -= 1;
                    index += 2;
                } else {
                    index += 1;
                }
            }
            Some((Lexeme::Comment, index))
        }
        b'"' => {
            let mut index = at + 1;
            while index < len && bytes[index] != b'"' {
                index += if bytes[index] == b'\\' { 2 } else { 1 };
            }
            Some((Lexeme::Literal, (index + 1).min(len)))
        }
        b'r' if !preceded_by_identifier(bytes, at) => {
            let hashes = bytes[at + 1..]
                .iter()
                .take_while(|byte| **byte == b'#')
                .count();
            if bytes.get(at + 1 + hashes) != Some(&b'"') {
                return None;
            }
            let mut closing = vec![b'"'];
            closing.extend(std::iter::repeat_n(b'#', hashes));
            let body = at + 2 + hashes;
            let end = bytes[body..]
                .windows(closing.len())
                .position(|window| window == closing.as_slice())
                .map_or(len, |index| body + index + closing.len());
            Some((Lexeme::Literal, end))
        }
        b'\'' if opens_a_char_literal(&text[at + 1..].char_indices()) => {
            let mut index = at + 1;
            while index < len && bytes[index] != b'\'' {
                index += if bytes[index] == b'\\' { 2 } else { 1 };
            }
            Some((Lexeme::Literal, (index + 1).min(len)))
        }
        _ => None,
    }
}

/// Whether the byte before `at` continues an identifier, so an `r` there is
/// part of a name rather than a raw-string prefix. `br"..."` and `cr"..."` are raw strings
/// whose `b` or `c` is the prefix.
fn preceded_by_identifier(bytes: &[u8], at: usize) -> bool {
    match at.checked_sub(1).map(|index| bytes[index]) {
        Some(b'b' | b'c') => at >= 2 && is_ident_byte(bytes[at - 2]),
        Some(byte) => is_ident_byte(byte),
        None => false,
    }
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

/// The multiplier `support::scaled` applies in the build the cap actually
/// races.
///
/// `scaled` multiplies its base by `timeout_scale()`, which is ten under
/// `debug_assertions` and one otherwise. Every ordinary `cargo nextest` sweep
/// compiles its test binaries in debug, so ten is the number in play whenever
/// nextest's cap is. Reading a `scaled` budget at its base understates it by an
/// order of magnitude, and a test sized in `scaled` seconds then looks
/// comfortably inside a cap it is in fact tying.
const DEBUG_TIMEOUT_SCALE: u64 = 10;

/// The `const` durations declared anywhere in `source`, read from its code
/// alone: a declaration inside a comment or a string supplies no bound.
fn file_consts(source: &str) -> Declarations {
    declarations(
        &blank_lexemes(source, true, true),
        "const",
        &BTreeMap::new(),
    )
}

/// Constants `source` declares more than once with different values. The
/// file-wide table keeps one value per name, so a second meaning would be
/// charged at the first.
pub(crate) fn conflicting_consts(source: &str) -> Vec<String> {
    file_consts(source).conflicts
}

/// Named `Duration`s and the text their declarations have been blanked out of.
struct Declarations {
    values: BTreeMap<String, Duration>,
    remaining: String,
    /// Names declared again with a value different from the first.
    conflicts: Vec<String>,
}

/// Every `const NAME: Duration = ...;` or `let name = ...;` in `text` whose
/// right-hand side this check can evaluate.
///
/// `keyword` selects which: `const` takes SCREAMING names, `let` takes
/// lowercase ones, and a name in the wrong case for its keyword is skipped
/// rather than guessed at.
///
/// Each accepted declaration is blanked out of `remaining`, because a name is
/// charged once per USE below and a declaration is not a use. Leaving it in
/// would bill a test both for stating its budget and for spending it.
fn declarations(text: &str, keyword: &str, known: &BTreeMap<String, Duration>) -> Declarations {
    let mut values: BTreeMap<String, Duration> = BTreeMap::new();
    let mut conflicts = Vec::new();
    let mut remaining = text.to_owned();
    let mut cursor = 0usize;

    while let Some(offset) = remaining[cursor..].find(keyword) {
        let start = cursor + offset;
        cursor = start + keyword.len();
        if start > 0 && is_ident_byte(remaining.as_bytes()[start - 1]) {
            continue;
        }
        let mut after = skip_whitespace(&remaining, cursor);
        if keyword == "let" && remaining[after..].starts_with("mut ") {
            after = skip_whitespace(&remaining, after + "mut ".len());
        }
        let Some((name, after_name)) = identifier_at(&remaining, after) else {
            continue;
        };
        let screaming = name.starts_with(|ch: char| ch.is_ascii_uppercase());
        if (keyword == "const") != screaming {
            continue;
        }
        let Some(assigned) = assignment_at(&remaining, after_name) else {
            continue;
        };
        let Some(end) = remaining[assigned..]
            .find(';')
            .map(|offset| assigned + offset + 1)
        else {
            continue;
        };
        let Some(value) = evaluate(&remaining[assigned..end], known, &values) else {
            continue;
        };
        if values.get(&name).is_some_and(|first| *first != value) {
            conflicts.push(name.clone());
        }
        // A later binding of the same name replaces the earlier one, which is
        // how a shadowing `let` reads from its use onward. `conflicts` is only
        // consulted for `const`, where a second meaning cannot be told apart.
        values.insert(name, value);
        remaining.replace_range(start..end, &" ".repeat(end - start));
        cursor = end;
    }

    Declarations {
        values,
        remaining,
        conflicts,
    }
}

/// The `Duration` an expression IS, when this check can read it: a
/// `from_secs`/`from_millis` literal, or a name already resolved, either one
/// optionally wrapped in `scaled(..)`.
///
/// "Is", not "contains", and that distinction is the whole safety of resolving
/// names at all. `let reference = run_bounded(sys, Duration::from_secs(20));`
/// binds the RESULT of a bounded run, not a deadline, and reading it as a
/// 20-second binding then charges the test 20 seconds for every later mention
/// of `reference`. Requiring the right-hand side to be nothing but the duration
/// keeps the resolution to bindings that really are budgets.
///
/// Anything else is `None`, and the name it would have bound simply stays
/// unresolved -- which is what every name did before names were resolved at
/// all, so an expression this cannot read costs no more than it used to.
fn evaluate(
    expression: &str,
    consts: &BTreeMap<String, Duration>,
    locals: &BTreeMap<String, Duration>,
) -> Option<Duration> {
    let text = expression.trim().trim_end_matches(';').trim();
    let (inner, scale) = match sole_call_argument(text, "scaled") {
        Some(argument) => (argument, DEBUG_TIMEOUT_SCALE),
        None => (text, 1),
    };
    let millis = duration_literal(inner).or_else(|| {
        let name = inner.trim();
        locals
            .get(name)
            .or_else(|| consts.get(name))
            .map(|value| duration_millis(*value))
    })?;
    Some(Duration::from_millis(millis.saturating_mul(scale)))
}

/// The argument of a call to `name` that is the WHOLE of `text` -- a path
/// prefix such as `support::` allowed, nothing else before or after.
fn sole_call_argument<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let at = find_call(text, name)?;
    if !text[..at]
        .bytes()
        .all(|byte| is_ident_byte(byte) || byte == b':')
    {
        return None;
    }
    let open = at + name.len();
    let close = matching_paren(text, open)?;
    (close + 1 == text.len()).then(|| &text[open + 1..close])
}

/// The milliseconds `text` states, when `text` is a `Duration::from_secs` or
/// `Duration::from_millis` literal and nothing else.
fn duration_literal(text: &str) -> Option<u64> {
    let text = text.trim();
    for (marker, multiplier) in [("from_secs(", 1000u64), ("from_millis(", 1)] {
        let Some(at) = text.find(marker) else {
            continue;
        };
        if !text[..at]
            .bytes()
            .all(|byte| is_ident_byte(byte) || byte == b':')
        {
            continue;
        }
        let Some(digits) = text[at + marker.len()..].strip_suffix(')') else {
            continue;
        };
        // The argument has to be ONLY the number: `from_secs(budget + 1)` is
        // not a literal this check can read, and reading its leading `1` as
        // the budget would be worse than not reading it at all.
        if !digits
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'_')
        {
            continue;
        }
        if let Some(value) = leading_number(digits) {
            return Some(value.saturating_mul(multiplier));
        }
    }
    None
}

/// Every budget `body` asks for, in the units the cap is expressed in.
///
/// Two independent axes. The `Duration` axis runs three passes over the body,
/// in this order because each one blanks what it consumed: declarations (so a
/// name is not charged for being declared), then `scaled` calls (so their base
/// is not also counted bare), then the bare literals and the named uses that
/// remain. The bounded-run axis charges every wall it can read, once per call
/// of the helper or closure that runs it, so those walls are blanked from the
/// `Duration` axis's copy first.
fn summed_budget(
    body: &str,
    consts: &BTreeMap<String, Duration>,
    spawners: &BTreeMap<String, u64>,
) -> Duration {
    let code = without_bounded_walls(&without_string_literals(body), consts);
    let locals = declarations(&code, "let", consts);
    let mut named = consts.clone();
    named.extend(locals.values);
    let code = without_virtual_clock_advances(&locals.remaining, &named);
    // A `const` declared inside the body is already in `consts`, which was read
    // from the whole file; this pass only removes the declaration so its
    // literal and its name are not both charged.
    let mut remaining = declarations(&code, "const", consts).remaining;

    let mut total = 0u64;
    let mut cursor = 0usize;
    while let Some(offset) = find_call(&remaining[cursor..], "scaled") {
        let at = cursor + offset;
        let open = at + "scaled".len();
        let Some(close) = matching_paren(&remaining, open) else {
            break;
        };
        let inner = &remaining[open + 1..close];
        let value = duration_literal(inner)
            .or_else(|| named.get(inner.trim()).copied().map(duration_millis));
        cursor = close + 1;
        if let Some(value) = value {
            total = total.saturating_add(value.saturating_mul(DEBUG_TIMEOUT_SCALE));
            remaining.replace_range(at..=close, &" ".repeat(close + 1 - at));
        }
    }

    total = total.saturating_add(summed_duration_literals(&remaining));
    for (name, value) in &named {
        total = total
            .saturating_add(duration_millis(*value).saturating_mul(mentions(&remaining, name)));
    }
    total = total.saturating_add(call_resolved_bounded_millis(body, spawners, consts));
    Duration::from_millis(total)
}

/// A synchronous advance of an actual virtual-clock handle spends virtual
/// time, not wall clock. Recognize only direct enable_virtual_clock bindings;
/// an ambiguous shadowed binding remains charged conservatively.
fn without_virtual_clock_advances(text: &str, durations: &BTreeMap<String, Duration>) -> String {
    let mut handles = BTreeMap::new();
    let mut cursor = 0;
    while cursor < text.len() {
        cursor = skip_trivia(text, cursor);
        if cursor == text.len() {
            break;
        }
        let at = cursor;
        cursor += text[at..]
            .chars()
            .next()
            .expect("one code character")
            .len_utf8();
        if !text[at..].starts_with("let") {
            continue;
        }
        cursor = at + 3;
        if (at > 0 && is_ident_byte(text.as_bytes()[at - 1]))
            || text
                .as_bytes()
                .get(cursor)
                .is_some_and(|byte| is_ident_byte(*byte))
        {
            continue;
        }
        let mut start = skip_whitespace(text, cursor);
        if text[start..].starts_with("mut ") {
            start = skip_whitespace(text, start + 4);
        }
        let Some((name, after_name)) = identifier_at(text, start) else {
            continue;
        };
        let Some(assigned) = assignment_at(text, after_name) else {
            continue;
        };
        let Some(end) = text[assigned..].find(';').map(|offset| assigned + offset) else {
            continue;
        };
        let virtual_clock = text[assigned..end]
            .trim()
            .ends_with(".enable_virtual_clock()");
        handles
            .entry(name)
            .and_modify(|bound| *bound = None)
            .or_insert(virtual_clock.then_some(end + 1));
        cursor = end + 1;
    }
    let mut remaining = text.to_owned();
    for (handle, bound) in handles
        .into_iter()
        .filter_map(|(handle, bound)| bound.map(|bound| (handle, bound)))
    {
        let call = format!("{handle}.advance");
        let mut cursor = 0;
        while let Some(offset) = find_call(&remaining[cursor..], &call) {
            let at = cursor + offset;
            let open = at + call.len();
            let Some(close) = matching_paren(&remaining, open) else {
                break;
            };
            cursor = close + 1;
            if at < bound || (at > 0 && matches!(remaining.as_bytes()[at - 1], b'.' | b':')) {
                continue;
            }
            let operand = remaining[open + 1..close].trim();
            // Compound operands can perform real waits before producing a
            // duration. Leave them entirely charged instead of hiding work.
            if duration_literal(operand).is_some() || durations.contains_key(operand) {
                remaining.replace_range(open + 1..close, &" ".repeat(close - open - 1));
            }
        }
    }
    remaining
}

/// The sum of every `from_secs`/`from_millis` literal in `text`, in
/// milliseconds.
fn summed_duration_literals(text: &str) -> u64 {
    let mut total = 0u64;
    for (marker, multiplier) in [("from_secs(", 1000u64), ("from_millis(", 1)] {
        let mut rest = text;
        while let Some(at) = rest.find(marker) {
            rest = &rest[at + marker.len()..];
            if let Some(value) = leading_number(rest) {
                total = total.saturating_add(value.saturating_mul(multiplier));
            }
        }
    }
    total
}

/// Wall-clock-spending closures declared in one body, and that body with
/// their declarations blanked out.
struct ClosureBudgets {
    values: BTreeMap<String, u64>,
    remaining: String,
}

/// The support helpers that run a child under a wall-clock bound: the child
/// and every process it starts run in one process group, which is killed when
/// the child exits or at the bound. The bound is the call's last argument.
///
/// It is written where the child is spawned, which is usually one function or
/// one closure down from the test that pays for it, so this axis resolves
/// calls where the `Duration` axis does not need to.
const BOUNDED_RUNS: [&str; 2] = ["run_bounded", "output_bounded"];

/// How many rounds the call-resolution fixpoint runs before giving up.
///
/// A helper's budget can depend on another helper's -- `assert_edits_match`
/// spends nothing itself and calls `capture_edits` twice -- so one pass is not
/// enough. Chains that deep are two rounds; the bound only matters for MUTUAL
/// recursion, which this resolves to a floor rather than an answer. Direct
/// recursion is excluded outright: a function never charges itself.
const RESOLUTION_ROUNDS: usize = 8;

/// Milliseconds spent on bounded children by one call to `body`.
///
/// Its own bounded runs, plus one charge per call it makes to a function in
/// `spawners` (same-file or helper-module) or a local closure that runs one. Most bounded runs are inside a
/// helper or a closure rather than in a test body, so a body-local scan for
/// this shape misses them.
fn call_resolved_bounded_millis(
    body: &str,
    spawners: &BTreeMap<String, u64>,
    consts: &BTreeMap<String, Duration>,
) -> u64 {
    // Nothing to charge from either source, which is the case for almost every
    // body in the workspace. Worth short-circuiting rather than proving again:
    // the resolution below copies each body once per closure pass.
    if spawners.is_empty() && !has_bounded_run(body) {
        return 0;
    }
    let body = without_string_literals(body);
    let local = closure_budgets(&body, spawners, consts);
    let mut total = bounded_run_millis(&local.remaining, consts);
    for (name, value) in &local.values {
        total = total.saturating_add(value.saturating_mul(calls(&local.remaining, name)));
    }
    for (name, value) in spawners {
        if local.values.contains_key(name) {
            // A closure shadowing a function name owns the calls in this body.
            continue;
        }
        total = total.saturating_add(value.saturating_mul(calls(&local.remaining, name)));
    }
    total
}

/// What one call to each helper in a crate's helper modules spends, for every
/// test file in that crate to charge.
///
/// A helper module is a file under `tests/` that declares no test: `support/`
/// and a binary root such as `fixture_custody/main.rs`. Tests reach them as
/// `support::name(..)`, `super::name(..)` or a `use`d bare `name(..)`, and a
/// call is matched by name whatever the path, so a crate's helper modules
/// read as one scope. `assert_erl_eval_matches_otp` is why this exists: it
/// lives in `support/toolchain.rs`, runs two bounded legs through
/// `run_erl_eval`, and three dozen tests in other files call it. Read
/// file-locally, every one of them budgeted nothing.
///
/// Test files do not export their helpers. Their names are local by
/// convention -- `run`, `dream`, `oracle` -- and a crate-wide entry for one
/// would charge every unrelated call spelled the same.
fn shared_spawner_budgets<'a>(sources: impl Iterator<Item = &'a str>) -> BTreeMap<String, u64> {
    let helpers = helper_sources(sources);
    let consts = file_consts(&helpers).values;
    spawner_budgets(&helpers, &consts, &BTreeMap::new())
}

/// The helper modules among `sources` (those that declare no test) as one text.
fn helper_sources<'a>(sources: impl Iterator<Item = &'a str>) -> String {
    sources
        .filter(|source| {
            !source
                .lines()
                .map(str::trim)
                .any(|line| line.starts_with("#[") && is_test_attribute(line))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Constants the helper modules of one crate declare with different values.
/// They share one table, so a second meaning would be charged as the last.
pub(crate) fn helper_const_conflicts<'a>(sources: impl Iterator<Item = &'a str>) -> Vec<String> {
    file_consts(&helper_sources(sources)).conflicts
}

/// Every function `source` can call that spends wall clock through a bounded
/// run, and the milliseconds one call to it spends: the file's own functions,
/// plus the `inherited` helpers it does not shadow with a function of its own.
///
/// Functions with a budget of zero are deliberately absent rather than present
/// as zero: charging is by whole-word mention, so an entry for a short helper
/// name that is also an ordinary variable would be a live mis-attribution
/// waiting for the first helper that grows a budget. Only budget-bearing names
/// participate.
fn spawner_budgets(
    source: &str,
    consts: &BTreeMap<String, Duration>,
    inherited: &BTreeMap<String, u64>,
) -> BTreeMap<String, u64> {
    let functions = functions(source);
    let mut inherited = inherited.clone();
    for (name, _) in &functions {
        inherited.remove(name);
    }
    // A function's only way to spend is a bounded run or a call to a helper
    // that makes one. A file with neither has no budget-bearing function.
    if !has_bounded_run(source) && inherited.is_empty() {
        return BTreeMap::new();
    }
    let mut budgets: BTreeMap<String, u64> = BTreeMap::new();

    for _ in 0..RESOLUTION_ROUNDS {
        let mut next: BTreeMap<String, u64> = BTreeMap::new();
        for (name, body) in &functions {
            let mut visible = inherited.clone();
            visible.extend(budgets.clone());
            visible.remove(name);
            let value = call_resolved_bounded_millis(body, &visible, consts);
            if value > 0 {
                next.insert(name.clone(), value);
            }
        }
        if next == budgets {
            break;
        }
        budgets = next;
    }
    inherited.extend(budgets);
    inherited
}

/// Every `fn NAME(...) { ... }` in `source`, as `(name, body)`.
///
/// The `fn` keyword has to open its own line, modifiers aside. Raw string
/// literals in this suite carry whole Python and Erlang driver programs, and a
/// `fn` matched inside one would name a function that does not exist and claim
/// a body that is not one.
fn functions(source: &str) -> Vec<(String, &str)> {
    let mut found = Vec::new();
    let mut from = 0usize;

    while let Some(offset) = source[from..].find("fn ") {
        let at = from + offset;
        from = at + "fn ".len();
        let line_start = source[..at].rfind('\n').map_or(0, |index| index + 1);
        if !source[line_start..at]
            .split_whitespace()
            .all(is_fn_modifier)
        {
            continue;
        }
        let name_start = skip_whitespace(source, from);
        let Some((name, after_name)) = identifier_at(source, name_start) else {
            continue;
        };
        let Some(body) = body_after(source, after_name) else {
            continue;
        };
        found.push((name, body));
    }
    found
}

/// Whether `word` can legally precede `fn` on a function's own line.
///
/// `pub(crate)` and `pub(super)` are the ones worth naming: sixty helpers in
/// `crates/*/tests/` are declared that way, and a bare `MODIFIERS.contains`
/// rejects every one of them because the restriction is part of the token.
fn is_fn_modifier(word: &str) -> bool {
    matches!(
        word.split_once('(').map_or(word, |(head, _)| head),
        "pub" | "async" | "const" | "unsafe" | "extern"
    )
}

/// Closures declared in `text` that spend wall clock, and `text` with their
/// declarations blanked out.
///
/// Same rule as a named `Duration`: the declaration is not a use. Both remsh
/// differentials define a `run_client` closure that bounds one PTY leg at 90
/// seconds and then call it twice, so counting the bound where it is written
/// reads 90 seconds where the test can spend 180.
///
/// Only block-bodied closures are read. An expression-bodied closure has no
/// brace to delimit it, and guessing where its declaration ends is how a
/// scanner starts blanking the statement after it.
fn closure_budgets(
    text: &str,
    spawners: &BTreeMap<String, u64>,
    consts: &BTreeMap<String, Duration>,
) -> ClosureBudgets {
    let mut values: BTreeMap<String, u64> = BTreeMap::new();
    let mut remaining = text.to_owned();
    let mut cursor = 0usize;

    while let Some(offset) = remaining[cursor..].find("let ") {
        let start = cursor + offset;
        cursor = start + "let ".len();
        if start > 0 && is_ident_byte(remaining.as_bytes()[start - 1]) {
            continue;
        }
        let after = skip_whitespace(&remaining, cursor);
        let Some((name, after_name)) = identifier_at(&remaining, after) else {
            continue;
        };
        let Some(assigned) = assignment_at(&remaining, after_name) else {
            continue;
        };
        let mut at = skip_whitespace(&remaining, assigned);
        if remaining[at..].starts_with("move") {
            at = skip_whitespace(&remaining, at + "move".len());
        }
        if remaining.as_bytes().get(at) != Some(&b'|') {
            continue;
        }
        let Some(close_pipe) = remaining[at + 1..].find('|').map(|index| at + 1 + index) else {
            continue;
        };
        let mut after_parameters = skip_whitespace(&remaining, close_pipe + 1);
        // `|dream: bool| -> String { .. }`: a return type sits between the
        // parameters and the block, and a type has no brace of its own.
        if remaining[after_parameters..].starts_with("->") {
            let Some(brace) = remaining[after_parameters..].find(['{', ';']) else {
                continue;
            };
            after_parameters += brace;
        }
        if remaining.as_bytes().get(after_parameters) != Some(&b'{') {
            continue;
        }
        let Some((body_start, brace)) = block_at(&remaining, after_parameters) else {
            continue;
        };
        let value = call_resolved_bounded_millis(&remaining[body_start..brace], spawners, consts);
        cursor = brace + 1;
        if value == 0 {
            continue;
        }
        let semicolon = skip_whitespace(&remaining, brace + 1);
        let end = if remaining.as_bytes().get(semicolon) == Some(&b';') {
            semicolon + 1
        } else {
            brace + 1
        };
        values.insert(name, value);
        remaining.replace_range(start..end, &" ".repeat(end - start));
        cursor = end;
    }

    ClosureBudgets { values, remaining }
}

/// Whether `text` calls one of the [`BOUNDED_RUNS`] helpers.
fn has_bounded_run(text: &str) -> bool {
    BOUNDED_RUNS
        .iter()
        .any(|name| find_call(text, name).is_some())
}

/// The byte range of the wall-clock operand of every bounded run called
/// directly in `text`: the call's last top-level argument.
fn bounded_walls(text: &str) -> Vec<(usize, usize)> {
    // Commas and brackets inside comments and literals are not argument
    // structure. Blanking keeps every offset.
    let masked = blank_lexemes(text, true, true);
    let mut walls = Vec::new();
    for name in BOUNDED_RUNS {
        let mut cursor = 0usize;
        while let Some(offset) = find_call(&text[cursor..], name) {
            let open = cursor + offset + name.len();
            let Some(close) = matching_paren(text, open) else {
                break;
            };
            cursor = close + 1;
            let arguments = &masked[open + 1..close];
            if let Some(comma) = last_top_level_comma(arguments) {
                let wall = arguments[comma + 1..].trim_end();
                let wall = wall.strip_suffix(',').unwrap_or(wall).trim_end();
                walls.push((open + 1 + comma + 1, open + 1 + comma + 1 + wall.len()));
            }
        }
    }
    walls
}

/// The offset of the last comma in `arguments` outside any nested brackets.
fn last_top_level_comma(arguments: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut last = None;
    let mut before_last = None;
    for (index, byte) in arguments.bytes().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                before_last = last;
                last = Some(index);
            }
            _ => {}
        }
    }
    // A trailing separator ends the argument list; the last argument is the one
    // before it.
    match last {
        Some(index) if arguments[index + 1..].trim().is_empty() => before_last,
        other => other,
    }
}

/// The milliseconds every bounded run called directly in `text` allows.
///
/// A wall this check cannot read counts for nothing here, and that is the
/// RIGHT answer rather than a blind spot: a helper that takes `limit: Duration`
/// and passes it on is charged at its caller, where the `Duration` axis reads
/// the bound the caller states, and reading the forwarded name again would
/// bill one bound twice.
fn bounded_run_millis(text: &str, consts: &BTreeMap<String, Duration>) -> u64 {
    bounded_walls(text)
        .into_iter()
        .filter_map(|(start, end)| evaluate(&text[start..end], consts, &BTreeMap::new()))
        .map(duration_millis)
        .fold(0u64, u64::saturating_add)
}

/// `text` with every wall this axis reads blanked out, so the `Duration` axis
/// does not also charge it where it is written.
fn without_bounded_walls(text: &str, consts: &BTreeMap<String, Duration>) -> String {
    let mut remaining = text.to_owned();
    for (start, end) in bounded_walls(text) {
        if evaluate(&text[start..end], consts, &BTreeMap::new()).is_some() {
            remaining.replace_range(start..end, &" ".repeat(end - start));
        }
    }
    remaining
}

/// The offset of the next thing in `text` at or after `from` that is neither
/// whitespace nor a comment.
fn skip_trivia(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let mut at = from;
    loop {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        match lexeme_at_checked(text, at) {
            Some((Lexeme::Comment, end)) => at = end,
            _ => return at,
        }
    }
}

fn lexeme_at_checked(text: &str, at: usize) -> Option<(Lexeme, usize)> {
    (at < text.len()).then(|| lexeme_at(text, at)).flatten()
}

/// Blank Rust string and char literals, so code quoted inside one (an
/// embedded driver program, a message) is not read as a budget.
fn without_string_literals(text: &str) -> String {
    blank_lexemes(text, true, false)
}

/// `text` with every literal (`literals`) and every comment (`comments`)
/// replaced by spaces of the same byte width.
fn blank_lexemes(text: &str, literals: bool, comments: bool) -> String {
    let mut result = text.as_bytes().to_vec();
    let mut at = 0;
    while at < result.len() {
        let Some((kind, end)) = lexeme_at(text, at) else {
            at += 1;
            continue;
        };
        if (kind == Lexeme::Literal && literals) || (kind == Lexeme::Comment && comments) {
            result[at..end].fill(b' ');
        }
        at = end;
    }
    String::from_utf8(result).expect("blanking whole lexemes preserves UTF-8")
}

/// How many times `name` appears in `text` as a whole word.
fn mentions(text: &str, name: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut count = 0u64;
    let mut from = 0usize;
    while let Some(offset) = text[from..].find(name) {
        let at = from + offset;
        let end = at + name.len();
        let bounded = (at == 0 || !is_ident_byte(bytes[at - 1]))
            && (end == bytes.len() || !is_ident_byte(bytes[end]));
        if bounded {
            count += 1;
        }
        from = end;
    }
    count
}

/// How many times `text` calls `name`: the name as a whole word, immediately
/// followed by `(`, as a function, a method (`.name(`) or a closure call.
///
/// A helper or closure spends only when called, and its name is often an
/// ordinary word: `dream_erts_debug_internal_state_diff.rs` bounds its runs in
/// methods named `run`, `oracle` and `dream`, and a `dream: bool` parameter or
/// a `let dream = ...` is not a call. Its own `fn name(` declaration is not one
/// either.
fn calls(text: &str, name: &str) -> u64 {
    let mut count = 0u64;
    let mut from = 0usize;
    while let Some(offset) = find_call(&text[from..], name) {
        let at = from + offset;
        from = at + name.len();
        if !text[..at].trim_end().ends_with("fn") {
            count += 1;
        }
    }
    count
}

/// The offset of a call to `name` -- the name as a whole word, immediately
/// followed by `(`. A path prefix such as `support::` is not part of the match
/// and does not have to be.
fn find_call(text: &str, name: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut from = 0usize;
    while let Some(offset) = text[from..].find(name) {
        let at = from + offset;
        let end = at + name.len();
        if (at == 0 || !is_ident_byte(bytes[at - 1])) && bytes.get(end) == Some(&b'(') {
            return Some(at);
        }
        from = end;
    }
    None
}

/// The `)` closing the `(` at `open`.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (index, ch) in text[open..].char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(open + index);
                }
            }
            _ => {}
        }
    }
    None
}

/// The offset just past the `=` that assigns a declaration's value, searched
/// only as far as the statement's `;` so a declaration with no initialiser
/// cannot capture the next statement's.
fn assignment_at(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let stop = text[from..]
        .find(';')
        .map_or(bytes.len(), |offset| from + offset);
    (from..stop)
        .find(|at| {
            bytes[*at] == b'='
                && bytes.get(at + 1) != Some(&b'=')
                && (*at == 0 || !matches!(bytes[at - 1], b'=' | b'!' | b'<' | b'>'))
        })
        .map(|at| at + 1)
}

/// The identifier at `from`, and the offset just past it.
fn identifier_at(text: &str, from: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut end = from;
    while end < bytes.len() && is_ident_byte(bytes[end]) {
        end += 1;
    }
    (end > from).then(|| (text[from..end].to_owned(), end))
}

fn skip_whitespace(text: &str, from: usize) -> usize {
    let bytes = text.as_bytes();
    let mut at = from;
    while at < bytes.len() && bytes[at].is_ascii_whitespace() {
        at += 1;
    }
    at
}

/// The digits at the start of `text`, with `_` separators allowed.
fn leading_number(text: &str) -> Option<u64> {
    let digits: String = text
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '_')
        .filter(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn duration_millis(value: Duration) -> u64 {
    u64::try_from(value.as_millis()).unwrap_or(u64::MAX)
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

/// `period` times `terminate-after` -- the point at which nextest terminates
/// the test (SIGTERM, then SIGKILL after a grace period).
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
        let head = rest[..at].trim_end();
        let predicate = head
            .rsplit(['|', '&', '!', '(', ')', ' '])
            .find(|word| !word.is_empty())
            .unwrap_or("");
        only_unions(&head[..head.len() - predicate.len()], filter)?;
        let close = rest[at..]
            .find(')')
            .ok_or_else(|| format!("unbalanced filter expression: {filter}"))?;
        let argument = rest[at + 1..at + close].trim();
        match predicate {
            "test" => {
                // `test(x)` is a substring match. Exact (`=`), regex (`/`) and
                // glob (`#`) matchers select differently, so a cap read through
                // substring matching would land on the wrong tests.
                if argument.starts_with(['/', '=', '#']) {
                    return Err(format!(
                        "`{filter}` uses a `test(..)` matcher other than a plain substring, \
                         which this check does not evaluate; teach `test_predicates` in \
                         crates/xtask/src/check_test_deadlines.rs how to match it"
                    ));
                }
                let needle = argument.strip_prefix('~').unwrap_or(argument).trim();
                // A qualified needle selects through the module path, which
                // this check does not have: it knows a test by its bare name.
                if needle.contains("::") {
                    return Err(format!(
                        "`{filter}` names a module-qualified test, which this check cannot \
                         match against bare test names; teach `test_predicates` in \
                         crates/xtask/src/check_test_deadlines.rs about module paths"
                    ));
                }
                names.push(needle.to_owned());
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
    only_unions(rest, filter)?;
    Ok(names)
}

/// Accepts only `|` and `or` between predicates. `&`, `!`, `and`, `not` and
/// `-` select a different set than the union of the needles collected from the
/// expression, so they are errors rather than silently flattened.
fn only_unions(connector: &str, filter: &str) -> Result<(), String> {
    let unsupported = connector
        .split(|ch: char| matches!(ch, '|' | '(' | ')') || ch.is_whitespace())
        .find(|token| !token.is_empty() && *token != "or");
    match unsupported {
        None => Ok(()),
        Some(token) => Err(format!(
            "`{filter}` combines predicates with `{token}`, which this check does not evaluate \
             (only `|` and `or`); teach `test_predicates` in \
             crates/xtask/src/check_test_deadlines.rs how to combine them"
        )),
    }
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
    fn diagnostic_strings_do_not_spend_named_duration_budgets() {
        let consts = BTreeMap::from([("WALL".to_owned(), Duration::from_secs(120))]);
        let body = r###"// An unmatched quote must not hide executable code: "
            run(WALL); run(WALL);
            assert!(done, "bound {WALL:?}, \"WALL\"");
            eprintln!(r##"raw "WALL" {WALL:?}"##);
            let quote = '"';
        "###;
        assert_eq!(
            summed_budget(body, &consts, &BTreeMap::new()),
            Duration::from_secs(240)
        );
    }

    #[test]
    fn virtual_clock_advances_do_not_spend_wall_clock_budgets() {
        let body = r#"
            let clock = scheduler.enable_virtual_clock();
            clock.freeze();
            clock.advance(Duration::from_secs(3_600));
            let jump = Duration::from_secs(7_200);
            clock.advance(jump);
            tokio::time::sleep(Duration::from_secs(5)).await;
            unrelated.advance(Duration::from_secs(11));
            object.clock.advance(Duration::from_secs(13));
        "#;
        assert_eq!(
            summed_budget(body, &BTreeMap::new(), &BTreeMap::new()),
            Duration::from_secs(29)
        );
    }

    #[test]
    fn a_real_wait_nested_in_an_advance_operand_stays_charged() {
        let body = r#"
            let clock = scheduler.enable_virtual_clock();
            clock.advance({
                tokio::time::sleep(Duration::from_secs(20)).await;
                Duration::ZERO
            });
        "#;
        assert_eq!(
            summed_budget(body, &BTreeMap::new(), &BTreeMap::new()),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn an_advance_before_the_virtual_binding_stays_charged() {
        let body = r#"
            clock.advance(Duration::from_secs(20));
            let clock = scheduler.enable_virtual_clock();
            clock.advance(Duration::from_secs(3_600));
        "#;
        assert_eq!(
            summed_budget(body, &BTreeMap::new(), &BTreeMap::new()),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn commented_clock_bindings_do_not_exempt_real_advances() {
        let body = r#"
            // let clock = scheduler.enable_virtual_clock();
            clock.advance(Duration::from_secs(20));
        "#;
        assert_eq!(
            summed_budget(body, &BTreeMap::new(), &BTreeMap::new()),
            Duration::from_secs(20)
        );
    }

    #[test]
    fn ambiguous_clock_shadowing_keeps_the_wall_budget() {
        let body = r#"
            let clock = scheduler.enable_virtual_clock();
            let clock = real_clock();
            clock.advance(Duration::from_secs(20));
        "#;
        assert_eq!(
            summed_budget(body, &BTreeMap::new(), &BTreeMap::new()),
            Duration::from_secs(20)
        );
    }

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
        let root = crate::workspace::workspace_root().expect("workspace root");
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
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "a_bounded_test");
        assert_eq!(found[0].budget, Duration::from_secs(180));
    }

    /// The defect that a literal sum cannot see: ONE declared budget, spent on
    /// three sequential waits. This is `memsup_largest_process_spans_every_scheduler`
    /// as it stood -- 60s of literal, 180s of deadline, and a tie with the cap.
    #[test]
    fn a_named_budget_is_charged_once_per_use() {
        let source = r#"
#[test]
fn spends_one_constant_three_times() {
    const CONTENDED_VM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    let vm = boot(Config::new().shutdown_timeout(CONTENDED_VM_TIMEOUT));
    admitted.recv_timeout(CONTENDED_VM_TIMEOUT).expect("admitted");
    vm.eval_blocking("m", "f", &[], CONTENDED_VM_TIMEOUT).expect("probe");
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(180));
    }

    /// A `let` bound to a CALL that happens to take a deadline is not a budget.
    /// Reading it as one charged `binary_construct_errors_match_otp` 820s for
    /// the 140s it actually declares, and did the same to forty-six others.
    #[test]
    fn a_binding_to_a_call_result_is_not_a_budget() {
        let source = r#"
#[test]
fn bounds_two_runs() {
    let reference = run_bounded(sys, Duration::from_secs(20));
    let actual = run_bounded(dream, Duration::from_secs(120));
    assert_eq!(reference.stdout, actual.stdout);
    assert_eq!(reference.status, actual.status);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(140));
    }

    /// `scaled` is ten in the build that races the cap. Read at its base, a
    /// test sized in `scaled` seconds looks an order of magnitude safer than it
    /// is -- which is how eight already-sized tests read as fixed.
    #[test]
    fn a_scaled_budget_counts_at_its_debug_value() {
        let source = r#"
#[test]
fn scales_its_dream_legs() {
    let dream_timeout = support::scaled(Duration::from_secs(8));
    let oracle_timeout = Duration::from_secs(30);
    run(oracle_cmd, oracle_timeout);
    run(dream_cmd, dream_timeout);
    run(dream_again, support::scaled(std::time::Duration::from_secs(2)));
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        // 8*10 for the named scaled binding, 30 flat, 2*10 for the inline one.
        assert_eq!(found[0].budget, Duration::from_secs(130));
    }

    /// A `scaled` wrapper around a NAMED budget, which is how a test reuses one
    /// measured base across legs that pay the debug penalty.
    #[test]
    fn a_scaled_constant_counts_at_its_debug_value() {
        let source = r#"
const COLD_MIX_TEST_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

#[test]
fn scales_a_named_base() {
    run(cmd, support::scaled(COLD_MIX_TEST_BUDGET));
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(150));
    }

    /// Milliseconds are budget too. Not usually enough to invert anything on
    /// their own, but a poll loop written in `from_millis` is invisible to a
    /// seconds-only sum and the units cost nothing to carry.
    #[test]
    fn sub_second_budgets_count() {
        let source = r#"
#[test]
fn waits_in_millis() {
    let settle = Duration::from_millis(1500);
    std::thread::sleep(settle);
    assert!(ready(Duration::from_millis(500)));
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_millis(2000));
    }

    /// A budget a test declares and never spends costs nothing, so it is worth
    /// nothing. The point of counting per use is that the count is of USES;
    /// this is the other end of that rule, and it is load-bearing -- if the
    /// body scan ever truncates before the uses, this is the shape the failure
    /// takes, which is why the two scans below spend theirs.
    #[test]
    fn a_declared_but_unspent_budget_counts_for_nothing() {
        let source = r#"
#[test]
fn declares_and_forgets() {
    let budget = Duration::from_secs(300);
    assert_eq!(1, 1);
}
"#;
        assert!(test_budgets(source, Path::new("probe.rs"), &BTreeMap::new()).is_empty());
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
    run_bounded(cmd, Duration::from_secs(300));
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(300));
    }

    /// A bound written in a helper is charged once per call to the helper:
    /// the sendfile differential's `run_driver` bounds each leg at 25 seconds
    /// and runs twice, so the test can spend 50.
    #[test]
    fn a_helper_bound_is_charged_once_per_call() {
        let source = r#"
fn run_driver(bin: &Path, script: &Path) -> Vec<String> {
    let mut command = Command::new(bin);
    command.arg(script).env("RUST_LOG", "off");
    let out = support::output_bounded(&mut command, Duration::from_secs(25));
    lines(&out.stdout)
}

#[test]
fn dream_socket_sendfile_matches_otp() {
    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &script);
    let dream_lines = run_driver(&dream_bin(), &script);
    assert_eq!(dream_lines, otp_lines);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(50));
    }

    /// A bound the CALLER states and the helper only forwards is charged once:
    /// the `Duration` axis charges the caller, so reading the forwarded name as
    /// well would bill one bound twice.
    #[test]
    fn a_forwarded_duration_bound_is_charged_once() {
        let source = r#"
const OTP_LEG: Duration = Duration::from_secs(30);
const DREAM_LEG_BASE: Duration = Duration::from_secs(6);

fn run_driver(bin: &Path, script: &Path, limit: Duration) -> Vec<String> {
    let mut command = Command::new(bin);
    command.arg(script);
    let run = support::run_bounded(command, limit);
    lines(&run.stdout)
}

#[test]
fn dream_socket_sendfile_matches_otp() {
    let otp_lines = run_driver(&otp, &script, OTP_LEG);
    let dream_lines = run_driver(&dream_bin(), &script, scaled(DREAM_LEG_BASE));
    assert_eq!(dream_lines, otp_lines);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(90));
    }

    /// A closure is a name like any other, and both remsh differentials define
    /// one that bounds a PTY leg and then call it twice. Counting the bound
    /// where it is written reads 90 seconds where the test can spend 180 -- and
    /// 180 is a tie with the cap, which is an inversion.
    #[test]
    fn a_bounded_closure_is_charged_once_per_call() {
        let source = r#"
#[test]
fn drives_two_clients() {
    let run_client = |argv: &[&str]| {
        let mut command = Command::new(&python);
        command.args(argv).env("PATH", &reference_path);
        let out = support::output_bounded(&mut command, Duration::from_secs(90));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let oracle = run_client(&["--engine", "otp"]);
    let dream = run_client(&["--engine", "dream"]);
    assert_eq!(dream, oracle);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(180));
    }

    /// A closure with a return type is a closure like any other: the httpd
    /// differential declares `|dream: bool| -> String { .. }` and calls it
    /// once per engine.
    #[test]
    fn a_closure_with_a_return_type_is_charged_once_per_call() {
        let source = r#"
#[test]
fn serves_files_twice() {
    let run = |dream: bool| -> String {
        let out = support::run_bounded(command(dream), Duration::from_secs(40));
        out.stdout
    };
    let oracle = run(false);
    assert_eq!(run(true), oracle);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(80));
    }

    /// Two helpers deep, which is `dream_erl_lineedit_diff.rs`:
    /// `assert_edits_match` spends nothing itself and calls `capture_edits`
    /// twice. One resolution pass reads zero for every test in that file.
    #[test]
    fn a_bounded_budget_resolves_through_a_helper_chain() {
        let source = r#"
fn capture_edits(target: &Path, scenario: &str) -> String {
    let mut command = Command::new(py);
    command.arg(driver).arg(target);
    let out = support::output_bounded(&mut command, Duration::from_secs(70));
    hex(&out.stdout)
}

fn assert_edits_match(scenario: &str) {
    let otp = capture_edits(&otp_erl, scenario);
    let dream = capture_edits(&dream_bin(), scenario);
    assert_eq!(dream, otp);
}

#[test]
fn history_recall_ctrl_p_matches_otp() {
    assert_edits_match("history");
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(140));
    }

    /// A helper spends only when called. Its name is often an ordinary word,
    /// and a parameter or a binding spelled the same is not a call.
    #[test]
    fn a_helper_is_charged_per_call_not_per_mention() {
        let source = r#"
const WALL: Duration = Duration::from_secs(30);

impl Fixture {
    fn run(&self, dream: bool) -> Run {
        support::run_bounded(command(dream), WALL)
    }
    fn dream(&self) -> Run {
        self.run(true)
    }
}

#[test]
fn compares_one_run_each() {
    let fixture = Fixture::compile();
    let dream = fixture.dream();
    let oracle = fixture.run(false);
    let run = dream.stdout == oracle.stdout;
    assert!(run, "dream {dream:?} run {oracle:?}");
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(60));
    }

    /// A bound written in the test body is charged once, by this axis, not
    /// also by the `Duration` axis that reads every literal in the body; and
    /// `scaled(..)` and a file `const` read as they do on that axis.
    #[test]
    fn a_body_bound_is_charged_once() {
        let source = r#"
const LEG: Duration = Duration::from_secs(12);

#[test]
fn runs_three_legs() {
    let first = run_bounded(cmd(), Duration::from_secs(20));
    let second = support::output_bounded(&mut cmd(), scaled(Duration::from_secs(3)));
    let third = run_bounded(cmd(), LEG);
    assert!(first.status.success() && second.status.success() && third.status.success());
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(62));
    }

    /// `support/toolchain.rs` is the shape this axis first missed: a helper in
    /// a shared module, two levels deep, reached through `super::` paths, and
    /// called from a test in another file. One call there spends both legs.
    #[test]
    fn a_support_helper_is_charged_in_the_file_that_calls_it() {
        let support = r#"
pub fn run_erl_eval(dream: bool, eval: &str) -> super::Run {
    let command = erl(dream, eval);
    super::run_bounded(command, super::scaled(std::time::Duration::from_secs(9)))
}

pub fn assert_erl_eval_matches_otp(label: &str, eval: &str) {
    let oracle = run_erl_eval(false, eval);
    let dream = run_erl_eval(true, eval);
    assert_eq!(dream.stdout, oracle.stdout, "{label}");
}
"#;
        let shared = shared_spawner_budgets([support].into_iter());
        let caller = r#"
fn probe_twice(eval: &str) {
    support::assert_erl_eval_matches_otp("first", eval);
    assert_erl_eval_matches_otp("second", eval);
}

#[test]
fn trace_wrappers_match_pinned_otp() {
    support::assert_erl_eval_matches_otp("wrappers", WRAPPERS);
}

#[test]
fn twice_through_a_local_wrapper() {
    probe_twice(PROBE);
}
"#;
        let found = test_budgets(caller, Path::new("probe.rs"), &shared);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(180));
        assert_eq!(found[1].budget, Duration::from_secs(360));

        // A function the test file declares itself owns the name there.
        let shadowing = r#"
fn assert_erl_eval_matches_otp(label: &str, eval: &str) {
    compare(label, eval);
}

#[test]
fn uses_its_own_helper() {
    assert_erl_eval_matches_otp("local", PROBE);
}
"#;
        assert!(test_budgets(shadowing, Path::new("probe.rs"), &shared).is_empty());
    }

    /// Only helper modules export. A test file's helper names are local by
    /// convention, and a crate-wide entry for one would charge every unrelated
    /// call spelled the same.
    #[test]
    fn a_test_file_does_not_export_its_helpers() {
        let test_file = r#"
fn run(dream: bool) -> Run {
    support::run_bounded(command(dream), Duration::from_secs(30))
}

#[test]
fn compares_one_run_each() {
    assert_eq!(run(true).stdout, run(false).stdout);
}
"#;
        assert!(shared_spawner_budgets([test_file].into_iter()).is_empty());
    }

    /// A lifetime is not a char literal. Reading `'a` as one swallows the rest
    /// of the function and, again, under-counts silently.
    #[test]
    fn a_lifetime_does_not_open_a_char_literal() {
        let source = r#"
#[test]
fn borrows_with_a_lifetime() {
    fn helper<'a>(text: &'a str) -> &'a str { text }
    run_bounded(cmd, Duration::from_secs(240));
    assert_eq!(helper("x"), "x");
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(240));
    }

    #[test]
    fn parameterized_dreamvm_test_attributes_are_scanned() {
        let source = r#"
#[dreamvm_test::test(otp)]
fn otp_case(vm: &mut Vm) {
    let _ = vm.call_with_timeout("m", "f", &[], Duration::from_secs(45));
}

#[dreamvm_test::test(sim, schedulers = 4, seeds = 8)]
fn sim_case(sim: &mut SimVm) {
    let _ = (sim, Duration::from_secs(12));
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"), &BTreeMap::new());
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].name, "otp_case");
        assert_eq!(found[0].budget, Duration::from_secs(45));
        assert_eq!(found[1].name, "sim_case");
        assert_eq!(found[1].budget, Duration::from_secs(12));
    }

    fn budgets_of(source: &str) -> Vec<TestBudget> {
        test_budgets(source, Path::new("probe.rs"), &BTreeMap::new())
    }

    #[test]
    fn crlf_sources_find_the_same_bodies() {
        // Twelve earlier lines: an offset that counts one byte per line ending
        // lands inside them and would read an earlier, empty block.
        let source = format!(
            "{}#[test]\r\nfn café() {{\r\n    wait(Duration::from_secs(7));\r\n}}\r\n",
            "fn pad() {}\r\n".repeat(12)
        );
        let found = budgets_of(&source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(7));
    }

    #[test]
    fn a_multiline_test_attribute_still_marks_the_test() {
        let source = "#[dreamvm_test::test(\n    otp,\n    seeds = 8\n)]\nfn wide() {\n    wait(Duration::from_secs(9));\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "wide");
    }

    #[test]
    fn an_attribute_that_only_mentions_test_is_not_a_test() {
        let source =
            "#[doc = \"a #[test] example\"]\nfn helper() {\n    wait(Duration::from_secs(9));\n}\n";
        assert!(budgets_of(source).is_empty());
    }

    #[test]
    fn nested_block_comments_hide_their_braces() {
        let source = "#[test]\nfn nested() {\n    /* outer /* inner */ } still comment */\n    wait(Duration::from_secs(3));\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(3));
    }

    #[test]
    fn raw_strings_hide_quotes_and_braces() {
        let source = "#[test]\nfn raw() {\n    let _ = r#\"say \"}\" now\"#;\n    wait(Duration::from_secs(4));\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(4));
    }

    #[test]
    fn a_commented_const_supplies_no_bound() {
        let source = "// const LIMIT: Duration = Duration::from_secs(500);\n#[test]\nfn uses() {\n    wait(LIMIT);\n}\n";
        assert!(budgets_of(source).is_empty());
    }

    #[test]
    fn a_repeated_const_with_a_different_value_is_reported() {
        let source = "const A: Duration = Duration::from_secs(1);\nfn f() { const A: Duration = Duration::from_secs(2); }\n";
        assert_eq!(conflicting_consts(source), ["A"]);
        let same = "const A: Duration = Duration::from_secs(1);\nfn f() { const A: Duration = Duration::from_secs(1); }\n";
        assert!(conflicting_consts(same).is_empty());
    }

    #[test]
    fn a_trailing_comma_keeps_the_bounded_wall() {
        let source = "fn helper(cmd: Cmd) {\n    run_bounded(\n        cmd,\n        Duration::from_secs(30),\n    );\n}\n\n#[test]\nfn caller() {\n    helper(cmd);\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(30));
    }

    #[test]
    fn only_substring_unions_of_test_predicates_are_accepted() {
        assert_eq!(
            test_predicates("test(a) | test(~b) or test(c)").unwrap(),
            ["a", "b", "c"]
        );
        for filter in [
            "test(=a)",
            "test(a) & test(b)",
            "not test(a)",
            "test(a) and test(b)",
            "test(#a*)",
        ] {
            assert!(test_predicates(filter).is_err(), "{filter}");
        }
    }

    #[test]
    fn brackets_inside_attribute_literals_do_not_swallow_the_test() {
        let source =
            "#[test]\n#[doc = \"[\"]\nfn quoted() {\n    wait(Duration::from_secs(8));\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[test]
    fn a_conditional_test_attribute_marks_the_test() {
        let source =
            "#[cfg_attr(unix, test)]\nfn maybe() {\n    wait(Duration::from_secs(8));\n}\n";
        assert_eq!(budgets_of(source).len(), 1);
        let ignored = "#[cfg_attr(unix, derive(Debug))]\nfn plain() {\n    wait(Duration::from_secs(8));\n}\n";
        assert!(budgets_of(ignored).is_empty());
    }

    #[test]
    fn c_string_raw_literals_hide_braces() {
        let source = "#[test]\nfn raw() {\n    let _ = cr#\"say \"}\" now\"#;\n    wait(Duration::from_secs(4));\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(4));
    }

    #[test]
    fn a_comment_after_the_wall_does_not_replace_it() {
        let source = "fn helper(cmd: Cmd) {\n    run_bounded(cmd, Duration::from_secs(200), // bound\n    );\n}\n\n#[test]\nfn caller() {\n    helper(cmd);\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(200));
    }

    #[test]
    fn helper_modules_that_disagree_on_a_const_are_reported() {
        let a = "const LIMIT: Duration = Duration::from_secs(1);\n";
        let b = "const LIMIT: Duration = Duration::from_secs(200);\n";
        assert_eq!(helper_const_conflicts([a, b].into_iter()), ["LIMIT"]);
    }

    #[test]
    fn a_shadowing_let_keeps_the_latest_binding() {
        let source = "#[test]\nfn shadow() {\n    let wait_for = Duration::from_secs(1);\n    wait(wait_for);\n    let wait_for = Duration::from_secs(200);\n    wait(wait_for);\n}\n";
        let found = budgets_of(source);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].budget >= Duration::from_secs(200));
    }

    #[test]
    fn matcher_whitespace_and_qualified_needles_are_handled() {
        assert_eq!(test_predicates("test( ~sample )").unwrap(), ["sample"]);
        assert!(test_predicates("test( =module::sample)").is_err());
        assert!(test_predicates("test(module::sample)").is_err());
    }
}
