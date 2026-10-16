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
//! 4. The DURATION operand of a coreutils `timeout(1)` spawn, charged once per
//!    call to the function or closure that spawns it. A `Duration` is not the
//!    only way this workspace spells a wall-clock bound, and it is not the
//!    worst one: `timeout` `SIGTERM`s the child, so a leg that crosses it dies
//!    with no output and the test fails on an empty left side instead of on a
//!    deadline. Seventeen spawns across eleven `crates/dreamvm-cli/tests`
//!    files, and only ONE of them sits in a test body; the rest are one
//!    function or one closure down, which is why this axis resolves calls
//!    where the `Duration` axis does not need to.
//!
//! Still deliberately blunt about the rest: it does not evaluate the test, so a
//! budget computed at run time is invisible to it, a `from_secs` that is not a
//! deadline counts anyway, a name mentioned in a comment inside the body counts
//! as a use, and a `Duration` budget that lives entirely in a helper is not
//! seen. A false positive is one waiver line away; the sum is a lower bound,
//! so a clean run is weaker evidence than a finding.
//!
//! One thing it deliberately does NOT check is how TIGHT a bound is. The
//! sendfile differential that motivated the `timeout` axis was killed by a 25s
//! bound against 18s of measured debug work -- a 1.4x margin, not an inversion,
//! and 50s against a 180s cap. Sizing a bound to its work is measurement, and
//! this check has none.
//!
//! Two other shapes bound a child and are knowingly left out, with the count
//! that says why. `timeout(1)` is spawned 17 times; a bare-integer bound handed
//! to some OTHER program is spawned 4 times -- `--timeout-ms` on `dreamvm
//! cluster global-converge` (3, all forwarding a caller's `u64`) and
//! `--max-time` on `curl` (1). Reading those needs a table of which flag means
//! wall-clock for which program, one entry per program, where `timeout` is the
//! program whose ENTIRE interface is the bound. None of the four inverts today:
//! their tests budget 8s, 8s and 10s against a 180s cap.
//!
//! The third layer under a `timeout` is invisible for a better reason. These
//! drivers are Python programs embedded in raw string literals, and each
//! self-caps on its own `HARD_CAP` and PRINTS what it had reached -- which is
//! the diagnostic the `SIGTERM` above it does not give. Reading it would mean
//! parsing another language out of a string literal. The `timeout` operand
//! bounds it from above, so charging the operand is a ceiling on both.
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
///
/// Re-derive it against the CHECK, not only against the tree. What the check
/// counts is not fixed: teaching it to charge a named budget once per use, to
/// read `scaled(..)` at its debug value, and to read a `timeout(1)` operand
/// through the helper that spawns it each moved tests across the cap without a
/// line of test source changing. The last of those found six, and their scoped
/// caps are in `.config/nextest.toml` rather than here, because a cap that the
/// measurement supports fixes the ordering where a waiver only records it.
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
    let root = crate::workspace::workspace_root()?;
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
    // File scope, not body scope, and deliberately: a `const` declared inside
    // one test body lands here too. Names are SCREAMING and a collision across
    // two tests in one file would have to be two different budgets under one
    // name, which is a source problem rather than a scanning one.
    let consts = declarations(source, "const", &BTreeMap::new()).values;
    let spawners = spawner_budgets(source);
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
                // A `}` before any `{` closes an enclosing block, not one that
                // starts here: a bodyless `fn` declaration in a trait, say,
                // whose scan runs on to the brace ending the trait. There is no
                // block at `from`, and pretending otherwise used to underflow.
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    return Some((from + start?, from + index));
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

/// Named `Duration`s and the text their declarations have been blanked out of.
struct Declarations {
    values: BTreeMap<String, Duration>,
    remaining: String,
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
        values.insert(name, value);
        remaining.replace_range(start..end, &" ".repeat(end - start));
        cursor = end;
    }

    Declarations { values, remaining }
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
/// remain. The `timeout`-command axis runs on its own copy, because the two
/// blank different things and neither one's bookkeeping is the other's.
fn summed_budget(
    body: &str,
    consts: &BTreeMap<String, Duration>,
    spawners: &BTreeMap<String, u64>,
) -> Duration {
    let code = without_string_literals(body);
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
    total = total.saturating_add(call_resolved_timeout_millis(body, spawners));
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

/// The spawn that starts an externally bounded leg.
///
/// A `Duration` is not the only way this workspace spells a wall-clock bound.
/// Eleven `crates/dreamvm-cli/tests` files wrap a child in coreutils
/// `timeout(1)` instead, and that bound is the harsher one: `timeout` sends the
/// child a `SIGTERM`, so a leg that crosses it dies with NO output at all and
/// the test fails on an empty left side rather than on a deadline naming which
/// leg stopped.
const TIMEOUT_SPAWN: &str = "Command::new(\"timeout\")";

/// How many rounds the call-resolution fixpoint runs before giving up.
///
/// A helper's budget can depend on another helper's -- `assert_edits_match`
/// spends nothing itself and calls `capture_edits` twice -- so one pass is not
/// enough. Chains that deep are two rounds; the bound only matters for MUTUAL
/// recursion, which this resolves to a floor rather than an answer. Direct
/// recursion is excluded outright: a function never charges itself.
const RESOLUTION_ROUNDS: usize = 8;

/// Milliseconds spent on `timeout`-bounded children by one call to `body`.
///
/// Its own spawns, plus one charge per call it makes to a same-file function
/// or a local closure that spawns one. That call resolution is the difference
/// between seeing this axis and not seeing it: sixteen of the workspace's
/// seventeen `timeout` spawns are inside a helper or a closure rather than in
/// a test body, so a body-local scan for this shape finds nothing at all.
///
/// The `Duration` axis stays body-local because a `Duration` constant is
/// written where it is spent. A `timeout` bound is written where the child is
/// spawned, which is one function down from the test that pays for it.
fn call_resolved_timeout_millis(body: &str, spawners: &BTreeMap<String, u64>) -> u64 {
    // Nothing to charge from either source, which is the case for almost every
    // body in the workspace. Worth short-circuiting rather than proving again:
    // the resolution below copies each body once per closure pass, and paying
    // that for the ~450 tests that spawn no `timeout` at all doubled the
    // check's wall time.
    if spawners.is_empty() && !body.contains(TIMEOUT_SPAWN) {
        return 0;
    }
    let local = closure_budgets(body, spawners);
    let mut total = timeout_spawn_millis(&local.remaining);
    for (name, value) in &local.values {
        total = total.saturating_add(value.saturating_mul(mentions(&local.remaining, name)));
    }
    for (name, value) in spawners {
        if local.values.contains_key(name) {
            // A closure shadowing a function name owns the calls in this body.
            continue;
        }
        total = total.saturating_add(value.saturating_mul(mentions(&local.remaining, name)));
    }
    total
}

/// Every same-file function that spends wall clock through `timeout`, and the
/// milliseconds one call to it spends.
///
/// Functions with a budget of zero are deliberately absent rather than present
/// as zero: charging is by whole-word mention, so an entry for a short helper
/// name that is also an ordinary variable would be a live mis-attribution
/// waiting for the first helper that grows a budget. Only budget-bearing names
/// participate.
fn spawner_budgets(source: &str) -> BTreeMap<String, u64> {
    // Budgets on this axis are file-local by construction: a function's only
    // way to spend is a `timeout` spawn or a call to another function in the
    // same file. A file without the spawn has no budget-bearing function in it.
    if !source.contains(TIMEOUT_SPAWN) {
        return BTreeMap::new();
    }
    let functions = functions(source);
    let mut budgets: BTreeMap<String, u64> = BTreeMap::new();

    for _ in 0..RESOLUTION_ROUNDS {
        let mut next: BTreeMap<String, u64> = BTreeMap::new();
        for (name, body) in &functions {
            let mut visible = budgets.clone();
            visible.remove(name);
            let value = call_resolved_timeout_millis(body, &visible);
            if value > 0 {
                next.insert(name.clone(), value);
            }
        }
        if next == budgets {
            return budgets;
        }
        budgets = next;
    }
    budgets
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
/// differentials define a `run_client` closure that wraps one PTY leg in
/// `timeout 90` and then call it twice, so counting the literal where it is
/// written reads 90 seconds where the test can spend 180.
///
/// Only block-bodied closures are read. An expression-bodied closure has no
/// brace to delimit it, and guessing where its declaration ends is how a
/// scanner starts blanking the statement after it.
fn closure_budgets(text: &str, spawners: &BTreeMap<String, u64>) -> ClosureBudgets {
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
        let after_parameters = skip_whitespace(&remaining, close_pipe + 1);
        if remaining.as_bytes().get(after_parameters) != Some(&b'{') {
            continue;
        }
        let Some((body_start, brace)) = block_at(&remaining, after_parameters) else {
            continue;
        };
        let value = call_resolved_timeout_millis(&remaining[body_start..brace], spawners);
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

/// The milliseconds every `timeout` command spawned directly in `text` allows.
fn timeout_spawn_millis(text: &str) -> u64 {
    let mut total = 0u64;
    let mut from = 0usize;
    while let Some(offset) = text[from..].find(TIMEOUT_SPAWN) {
        let after = from + offset + TIMEOUT_SPAWN.len();
        from = after;
        if let Some(millis) = timeout_duration_millis(&command_arguments(&text[after..])) {
            total = total.saturating_add(millis);
        }
    }
    total
}

/// The positional arguments of a `Command` builder chain, in order.
///
/// Walks the chain rather than scanning for string literals, because `.env(
/// "PATH", reference_path)` and `.env("RUST_LOG", "off")` sit between the
/// `.arg` calls in most of these tests and a literal scan would read `PATH` as
/// the duration.
fn command_arguments(chain: &str) -> Vec<&str> {
    let mut arguments = Vec::new();
    let mut at = 0usize;

    loop {
        at = skip_trivia(chain, at);
        if chain.as_bytes().get(at) != Some(&b'.') {
            return arguments;
        }
        let after_dot = skip_trivia(chain, at + 1);
        let Some((method, after_name)) = identifier_at(chain, after_dot) else {
            return arguments;
        };
        let open = skip_trivia(chain, after_name);
        if chain.as_bytes().get(open) != Some(&b'(') {
            return arguments;
        }
        let Some(close) = matching_paren(chain, open) else {
            return arguments;
        };
        match method.as_str() {
            "arg" => arguments.push(&chain[open + 1..close]),
            "args" => arguments.extend(list_elements(&chain[open + 1..close])),
            _ => {}
        }
        at = close + 1;
    }
}

/// The top-level elements of an array or slice expression.
fn list_elements(text: &str) -> Vec<&str> {
    let inner = text
        .trim()
        .trim_start_matches('&')
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let bytes = inner.as_bytes();
    let mut elements = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                elements.push(&inner[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    elements.push(&inner[start..]);
    elements
}

/// The milliseconds a `timeout` invocation with these arguments allows.
///
/// `None` when the duration is not a literal this check can read, and that is
/// the RIGHT answer rather than a blind spot: `run_driver` in
/// `dream_socket_sendfile_diff.rs` passes `limit.as_secs().to_string()` from a
/// `Duration` its caller states, so the `Duration` axis has already charged
/// that caller and reading the argument again would bill the same bound twice.
fn timeout_duration_millis(arguments: &[&str]) -> Option<u64> {
    let mut index = 0usize;
    while let Some(argument) = arguments.get(index) {
        index += 1;
        // A positional argument this check cannot read could be the duration,
        // so there is nothing safe to skip past.
        let literal = string_literal(argument)?;
        if let Some(long) = literal.strip_prefix("--") {
            if matches!(long, "kill-after" | "signal") {
                index += 1;
            }
            continue;
        }
        if literal.len() > 1 && literal.starts_with('-') {
            if matches!(literal, "-k" | "-s") {
                index += 1;
            }
            continue;
        }
        return gnu_timeout_millis(literal);
    }
    None
}

/// The contents of `text` when `text` is a plain string literal.
///
/// Escapes disqualify it: nothing that spells a duration needs one, and
/// decoding them here would only widen what this can be wrong about.
fn string_literal(text: &str) -> Option<&str> {
    let inner = text.trim().strip_prefix('"')?.strip_suffix('"')?;
    (!inner.contains(['"', '\\'])).then_some(inner)
}

/// The milliseconds a coreutils `timeout` DURATION operand means.
///
/// Whole units only, with `s`/`m`/`h`/`d` as coreutils defines them and bare
/// digits meaning seconds. A fractional duration returns `None` and so counts
/// for nothing, which is a floor rather than a guess -- and a bound small
/// enough to be worth writing as a fraction cannot invert a 180-second cap.
fn gnu_timeout_millis(text: &str) -> Option<u64> {
    let split = text
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(text.len());
    let (digits, suffix) = text.split_at(split);
    let multiplier = match suffix {
        "" | "s" => 1_000u64,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    digits
        .parse::<u64>()
        .ok()
        .map(|value| value.saturating_mul(multiplier))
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
        if text[at..].starts_with("//") {
            at = text[at..]
                .find('\n')
                .map_or(bytes.len(), |end| at + end + 1);
            continue;
        }
        if text[at..].starts_with("/*") {
            at = text[at..]
                .find("*/")
                .map_or(bytes.len(), |end| at + end + "*/".len());
            continue;
        }
        return at;
    }
}

/// Blank Rust string literals on the Duration axis. The timeout-command
/// axis reads the original text because its duration operand is a string.
fn without_string_literals(text: &str) -> String {
    let mut result = text.as_bytes().to_vec();
    let mut at = 0;
    while at < result.len() {
        if result[at] == b'/' {
            let next = skip_trivia(text, at);
            if next > at {
                at = next;
                continue;
            }
        }
        if result[at] == b'\'' && opens_a_char_literal(&text[at + 1..].char_indices()) {
            at += 1;
            while at < result.len() {
                if result[at] == b'\\' {
                    at = (at + 2).min(result.len());
                } else if result[at] == b'\'' {
                    at += 1;
                    break;
                } else {
                    at += 1;
                }
            }
            continue;
        }
        if result[at] != b'"' {
            at += 1;
            continue;
        }
        let start = at;
        let mut prefix = start;
        while prefix > 0 && result[prefix - 1] == b'#' {
            prefix -= 1;
        }
        let raw = prefix > 0 && result[prefix - 1] == b'r';
        let hashes = start - prefix;
        at += 1;
        while at < result.len() {
            if !raw && result[at] == b'\\' {
                at = (at + 2).min(result.len());
                continue;
            }
            if result[at] == b'"'
                && (!raw
                    || result
                        .get(at + 1..at + 1 + hashes)
                        .is_some_and(|suffix| suffix.iter().all(|byte| *byte == b'#')))
            {
                at += 1 + if raw { hashes } else { 0 };
                break;
            }
            at += 1;
        }
        result[start..at].fill(b' ');
    }
    String::from_utf8(result).expect("blanking whole literals preserves UTF-8")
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
        let found = test_budgets(source, Path::new("probe.rs"));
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
        let found = test_budgets(source, Path::new("probe.rs"));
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
        let found = test_budgets(source, Path::new("probe.rs"));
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
        let found = test_budgets(source, Path::new("probe.rs"));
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
        let found = test_budgets(source, Path::new("probe.rs"));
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
        let found = test_budgets(source, Path::new("probe.rs"));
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
        assert!(test_budgets(source, Path::new("probe.rs")).is_empty());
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
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(300));
    }

    /// The shape that motivated this axis, verbatim from
    /// `dream_socket_sendfile_diff.rs` as it stood before its legs were sized.
    /// A `timeout 25` per leg, two legs per test, and a scan for `from_secs`
    /// that reads the whole file as stating no budget at all.
    ///
    /// Note what the number is and is not evidence of. Fifty seconds is a real
    /// bound and it is now visible, but it is under the 180s cap, so an
    /// ORDERING check does not fail on it -- and the defect there was that 25s
    /// sat 1.4x over 18s of measured debug work. Tightness is measurement; this
    /// check has none.
    #[test]
    fn a_timeout_command_argument_is_a_budget() {
        let source = r#"
fn run_driver(bin: &Path, script: &Path) -> Vec<String> {
    let out = Command::new("timeout")
        .arg("25")
        .arg(bin)
        .arg(script)
        .env("RUST_LOG", "off")
        .output()
        .expect("spawn driver");
    lines(&out.stdout)
}

#[test]
fn dream_socket_sendfile_matches_otp() {
    let otp_lines = run_driver(&tool_bin(&otp_root, "escript"), &script);
    let dream_lines = run_driver(&dream_bin(), &script);
    assert_eq!(dream_lines, otp_lines);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(50));
    }

    /// The same file after the fix: the bound is a `Duration` the CALLER
    /// states and the helper only forwards. The `Duration` axis charges the
    /// caller, so reading the forwarded argument as well would bill one bound
    /// twice and make a sized test look inverted.
    #[test]
    fn a_forwarded_duration_bound_is_charged_once() {
        let source = r#"
const OTP_LEG: Duration = Duration::from_secs(30);
const DREAM_LEG_BASE: Duration = Duration::from_secs(6);

fn run_driver(bin: &Path, script: &Path, limit: Duration) -> Vec<String> {
    let out = Command::new("timeout")
        .arg(limit.as_secs().to_string())
        .arg(bin)
        .arg(script)
        .output()
        .expect("spawn driver");
    lines(&out.stdout)
}

#[test]
fn dream_socket_sendfile_matches_otp() {
    let otp_lines = run_driver(&otp, &script, OTP_LEG);
    let dream_lines = run_driver(&dream_bin(), &script, scaled(DREAM_LEG_BASE));
    assert_eq!(dream_lines, otp_lines);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(90));
    }

    /// A closure is a name like any other, and both remsh differentials define
    /// one that wraps a PTY leg and then call it twice. Counting the literal
    /// where it is written reads 90 seconds where the test can spend 180 -- and
    /// 180 is a tie with the cap, which is an inversion.
    #[test]
    fn a_timeout_closure_is_charged_once_per_call() {
        let source = r#"
#[test]
fn drives_two_clients() {
    let run_client = |argv: &[&str]| {
        let out = Command::new("timeout")
            .arg("90")
            .arg(&python)
            .args(argv)
            .env("PATH", &reference_path)
            .output()
            .expect("spawn client");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let oracle = run_client(&["--engine", "otp"]);
    let dream = run_client(&["--engine", "dream"]);
    assert_eq!(dream, oracle);
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(180));
    }

    /// Two helpers deep, which is `dream_erl_lineedit_diff.rs`:
    /// `assert_edits_match` spends nothing itself and calls `capture_edits`
    /// twice. One resolution pass reads zero for every test in that file.
    #[test]
    fn a_timeout_budget_resolves_through_a_helper_chain() {
        let source = r#"
fn capture_edits(target: &Path, scenario: &str) -> String {
    let out = Command::new("timeout")
        .arg("70")
        .arg(py)
        .arg(driver)
        .arg(target)
        .output()
        .expect("spawn driver");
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
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(140));
    }

    /// `timeout`'s DURATION is positional, and most of these chains carry
    /// `.env("PATH", ...)` and `.env("RUST_LOG", "off")` between the `.arg`
    /// calls. A scan for the next string literal would read `PATH` as the
    /// duration; option flags have to be stepped over rather than parsed.
    #[test]
    fn only_the_duration_operand_is_read_as_the_bound() {
        let source = r#"
#[test]
fn kills_hard_after_a_grace_period() {
    let out = Command::new("timeout")
        .env("RUST_LOG", "off")
        .arg("-k")
        .arg("5")
        .arg("--signal")
        .arg("KILL")
        // A comment in the middle of the chain, which these files also have.
        .arg("45")
        .arg(binary)
        .env("PATH", reference_path)
        .output()
        .expect("spawn");
    assert!(out.status.success());
}
"#;
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(45));
    }

    /// coreutils accepts a unit suffix, and reading `2m` as two seconds would
    /// under-report by a factor of sixty.
    #[test]
    fn a_suffixed_timeout_duration_counts_in_its_unit() {
        assert_eq!(gnu_timeout_millis("45"), Some(45_000));
        assert_eq!(gnu_timeout_millis("45s"), Some(45_000));
        assert_eq!(gnu_timeout_millis("2m"), Some(120_000));
        assert_eq!(gnu_timeout_millis("1h"), Some(3_600_000));
        // A fraction counts for nothing rather than being guessed at, and a
        // bound worth writing as one cannot invert a 180-second cap.
        assert_eq!(gnu_timeout_millis("0.5"), None);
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
        let found = test_budgets(source, Path::new("probe.rs"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].budget, Duration::from_secs(240));
    }
}
