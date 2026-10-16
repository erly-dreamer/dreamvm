//! Reading a finished run back: Common Test suite logs, per-case verdicts, and comparable failure reasons.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// @generated-imports
use super::Verdict;

/// What one Common Test run's own `suite.log` said.
pub(crate) struct CtRunLog {
    /// What each case the run reached did, and what it said about it.
    pub(super) log: SuiteLog,
    /// `None` when the log ends on Common Test's `=elapsed_time` trailer,
    /// meaning the run reached the end of the suite. Otherwise the log's last
    /// lines -- which are both the finding and the evidence for it.
    pub(super) unfinished_tail: Option<String>,
}

/// Read per-case verdicts out of CT's own `suite.log`.
///
/// CT writes `=case` / `=result` pairs in order; the log is the authority for
/// what actually ran, which matters because a case can disappear (never
/// started) rather than fail.
pub(crate) fn parse_suite_log(logdir: &Path) -> Result<CtRunLog, String> {
    let log =
        find_suite_log(logdir).ok_or_else(|| format!("no suite.log under {}", logdir.display()))?;
    let text =
        std::fs::read_to_string(&log).map_err(|e| format!("reading {}: {e}", log.display()))?;
    let parsed = parse_suite_log_text(&text);
    if parsed.log.verdicts.is_empty() {
        return Err(format!("{} recorded no test cases", log.display()));
    }
    Ok(parsed)
}

/// The whole reading of a `suite.log`, as a pure function of its text.
///
/// Separated from the file handling because every question this module asks of
/// a run -- which cases it reached, which verdict each got, why, and whether it
/// finished -- is answered by the text alone, and a real log is a string a test
/// can hold.
pub(crate) fn parse_suite_log_text(text: &str) -> CtRunLog {
    let mut verdicts = BTreeMap::new();
    let mut reasons = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(rest) = line.strip_prefix("=case") {
            // `Module:case` -- keep only the case, the suite is the file.
            let name = rest.trim();
            current = Some(
                name.rsplit_once(':')
                    .map_or(name, |(_, case)| case)
                    .to_owned(),
            );
        } else if let Some(rest) = line.strip_prefix("=result")
            && let Some(case) = current.take()
        {
            // The VERDICT comes from the first line alone. A failure reason is
            // an Erlang term, and one carrying the word `skip` -- a
            // `{skip_reason, ...}` field, a case named `skip_all` -- would turn
            // a recorded failure into a recorded skip if the joined text
            // decided it.
            let verdict = Verdict::parse(rest);
            // Common Test pretty-prints a term reason across several lines, and
            // the continuation carries the part that names the missing thing:
            // `{require_failed,` on the `=result` line and
            // `{not_available,test_host_ipv4_only}}` under it. Stopping at the
            // newline records the shape of the answer and drops the answer.
            // Every other key in the log starts a line with `=`, so that is
            // where the term ends.
            let mut payload = rest.trim().to_owned();
            while let Some(continuation) = lines.peek() {
                if continuation.starts_with('=') {
                    break;
                }
                let continuation = continuation.trim();
                if !continuation.is_empty() {
                    payload.push(' ');
                    payload.push_str(continuation);
                }
                lines.next();
            }
            let key = repeat_key(&verdicts, case);
            reasons.insert(key.clone(), normalise_reason(&payload));
            verdicts.insert(key, verdict);
        }
    }
    CtRunLog {
        log: SuiteLog { verdicts, reasons },
        unfinished_tail: unfinished_tail(text),
    }
}

/// One engine's per-case answer for one suite: what each case did, and what
/// the engine said about it.
///
/// The two travel together because a verdict alone cannot decide agreement.
/// Two engines that both fail a case, for two unrelated reasons, are not
/// agreeing about anything -- and pure verdict equality recorded exactly that
/// as agreement for every symmetric failure in the corpus.
pub(crate) struct SuiteLog {
    /// One verdict per case the run reached.
    pub(super) verdicts: BTreeMap<String, Verdict>,
    /// The normalised `=result` payload for each case, for the runners that
    /// can say.
    ///
    /// Empty for the ExUnit and package runners: ExUnit's trace line carries no
    /// machine-readable reason, so an absent entry here means "this runner
    /// cannot say", never "there was no reason".
    pub(super) reasons: BTreeMap<String, String>,
}

impl SuiteLog {
    /// A run whose runner reports no per-case reasons.
    pub(crate) fn verdicts_only(verdicts: BTreeMap<String, Verdict>) -> Self {
        Self {
            verdicts,
            reasons: BTreeMap::new(),
        }
    }

    /// Whether the two engines agree about one case.
    ///
    /// Verdict first, and then -- for a verdict that is not `ok` and that both
    /// runners explained -- the reason. A case both engines passed needs no
    /// reason: `ok` is the whole answer. A case whose verdicts differ is
    /// already divergent. What is left is the symmetric failure and the
    /// symmetric skip, which are exactly the rows a verdict-only comparison
    /// filed as agreement without ever looking at why.
    ///
    /// An absent reason on either side is NOT a difference. The ExUnit and
    /// package runners record none at all, so treating absence as
    /// disagreement would call every Elixir case divergent on the strength of
    /// a harness limitation.
    pub(super) fn agrees_with(&self, other: &Self, case: &str) -> bool {
        let (mine, theirs) = (self.verdicts.get(case), other.verdicts.get(case));
        if mine != theirs {
            return false;
        }
        if mine == Some(&Verdict::Ok) {
            return true;
        }
        match (self.reasons.get(case), other.reasons.get(case)) {
            (Some(mine), Some(theirs)) => mine == theirs,
            _ => true,
        }
    }
}

/// The cases whose reason a baseline records, and `corpus run` compares.
///
/// Every case this engine did not pass, and no others. A passing case has no
/// reason worth keeping -- `ok` is the whole answer -- and recording one per
/// passing case would add four fifths of the corpus in text nothing reads.
/// What is left is exactly the population a verdict-only comparison could not
/// see into: the failures and the skips, which is where DREAM's remaining gaps
/// live and where a changed reason under an unchanged verdict is a real
/// regression that used to pass `run` silently.
///
/// A case with a verdict but no reason is omitted rather than recorded empty,
/// because the ExUnit and package runners report no reason for ANY case: an
/// empty entry would be indistinguishable from "this engine said nothing", and
/// the comparison treats those two very differently.
pub(crate) fn comparable_reasons(log: &SuiteLog) -> BTreeMap<&String, &String> {
    log.verdicts
        .iter()
        .filter(|(_, verdict)| **verdict != Verdict::Ok)
        .filter_map(|(case, _)| log.reasons.get(case).map(|reason| (case, reason)))
        .collect()
}

/// The key one `=result` line is recorded under, given what the run has
/// already recorded.
///
/// A case name is not unique within a suite. Common Test expands a group
/// wherever `all/0` names it, so a case listed in two groups runs twice and
/// writes two `=case` entries under the one name. Inserting both under that
/// name kept only the LAST, which is not a near miss -- it is the wrong
/// answer, recorded as though it were measured.
///
/// `pg_SUITE` lists seven cases in `cluster` and again in `old_release`, whose
/// `init_per_group` skips the whole group when the previous OTP release is not
/// installed. Seven cases that ran and PASSED were therefore recorded as
/// `skipped` on both engines, which the status page reads as unmeasured: the
/// opposite of what happened, and seven comparisons silently dropped.
/// `interactive_shell_SUITE` does the same to twenty-one cases through its
/// `tty` and `ssh` groups, which run `tty_tests` and `ssh_tests` twice each.
///
/// Numbered by OCCURRENCE, and that is stable across the two engines because
/// both run the same `.beam`: the case list comes from `all/0` and `groups/0`,
/// and Common Test writes a `=case` and a `=result` even for a case it
/// auto-skips because the group's `init_per_group` refused. A run that stopped
/// early WOULD shift the numbering, and such a run is now recorded as an abort
/// rather than compared at all.
///
/// Common Test's own fixtures are excluded and stay collapsed. `init_per_group`
/// runs once per group -- twelve times in `interactive_shell_SUITE` -- and
/// those are the framework setting the suite up rather than the suite measuring
/// anything, so numbering them would add a row per group to every grouped
/// baseline and a divergence row for every group the two engines did not both
/// reach. The cost is that a group fixture that fails in one group and succeeds
/// in a later one is still recorded only by the later; that is unchanged, and
/// the cases it guards carry their own keys regardless.
fn repeat_key(verdicts: &BTreeMap<String, Verdict>, case: String) -> String {
    if !verdicts.contains_key(&case) || is_ct_fixture(&case) {
        return case;
    }
    let mut run = 2;
    while verdicts.contains_key(&format!("{case} #{run}")) {
        run += 1;
    }
    format!("{case} #{run}")
}

/// Whether a case name is one of Common Test's own per-suite, per-group or
/// per-testcase fixtures rather than a test the suite lists in `all/0`.
pub(crate) fn is_ct_fixture(case: &str) -> bool {
    case.starts_with("init_per_") || case.starts_with("end_per_")
}

/// One `=result` payload, reduced to the part that is the ENGINE's answer.
///
/// Two engines that both fail a case can fail it for the same reason or for
/// two unrelated ones, and only the second is a divergence. Comparing the two
/// payloads verbatim cannot tell them apart: a Common Test reason carries pids,
/// refs, the harness's own work directory and the node name the harness chose,
/// none of which are the engine speaking. Byte equality on that text calls
/// every symmetric failure divergent, which is as useless as calling every one
/// of them agreement.
///
/// So the volatile things are replaced by their CLASS, and everything else is
/// kept:
///
/// - Layout whitespace goes. Common Test's `~tkp` wraps a term at a column
///   that depends on how much of the line the reason has already used, so a
///   pid one digit longer moves every line break after it. Runs collapse to one
///   space, and a space touching term punctuation -- which is where a wrap
///   always lands, since `~p` breaks after a comma or an opening bracket --
///   goes entirely.
/// - `<0.123.0>` becomes `<pid>`, `#Ref<...>` `#Ref<>`, `#Port<...>`
///   `#Port<>`, `#Fun<...>` `#Fun<>`. Identities are per-run by construction.
/// - A token holding a `/` becomes `<path>`. The two engines run in separate
///   work directories, under separate Common Test run directories whose names
///   carry both the engine label and a timestamp, so an absolute path differs
///   between them even when the failure is identical. The cost is that a
///   divergence which is ONLY in a path is invisible here; that is the same
///   trade, and it is bounded, because the file names Common Test puts in a
///   stack trace (`{file,"application_SUITE.erl"}`) carry no directory and are
///   left alone.
/// - A `name@host` token becomes `<node>`. The harness gives the two engines
///   deliberately different node names, with the engine label inside.
///
/// Integers are NOT classed. An integer inside a reason term is usually the
/// answer -- an errno, an expected value, the line a stack frame names -- and
/// blanking them would erase exactly the differences this comparison exists to
/// find. Every quantity that genuinely varies per run has distinctive syntax
/// and is handled above by name.
pub(crate) fn normalise_reason(payload: &str) -> String {
    let mut out = String::with_capacity(payload.len());
    let mut token = String::new();
    // A token ends at whitespace or at Erlang term punctuation, so a path or a
    // node name nested inside a tuple is still a token of its own.
    let ends_token = |c: char| c.is_whitespace() || "{}[](),".contains(c);
    let mut chars = payload.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(class) = opaque_class(c, &mut token, &mut chars) {
            flush_token(&mut out, &mut token);
            out.push_str(class);
            continue;
        }
        if !ends_token(c) {
            token.push(c);
            continue;
        }
        flush_token(&mut out, &mut token);
        if c.is_whitespace() {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(c);
        }
    }
    flush_token(&mut out, &mut token);
    drop_layout_spaces(out.trim())
}

/// The term punctuation a pretty-printer wraps around.
const TERM_PUNCT: &str = "{}[](),|";

/// Whitespace that only exists because the printer ran out of line, removed.
///
/// A space next to term punctuation is a wrap: `~p` emits none of its own
/// there. A space anywhere else is inside a string or an atom, where it is
/// content and is kept. The cost is that a string holding `", "` is recorded
/// and compared as `","`, which is the same on both engines and so cannot make
/// a difference appear or disappear.
fn drop_layout_spaces(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (at, &c) in chars.iter().enumerate() {
        let wrap = c == ' '
            && (out.chars().last().is_some_and(|c| TERM_PUNCT.contains(c))
                || chars
                    .get(at + 1)
                    .copied()
                    .is_some_and(|c| TERM_PUNCT.contains(c)));
        if !wrap {
            out.push(c);
        }
    }
    out
}

/// The class of an opaque `<...>` identity starting at `c`, consuming it and
/// the tag that introduced it.
///
/// `token` is what has accumulated before the `<`, which is how `#Ref`,
/// `#Port` and `#Fun` are told apart from a bare pid: Common Test writes the
/// tag immediately before the bracket, so a match takes the tag with it.
fn opaque_class(
    c: char,
    token: &mut String,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<&'static str> {
    if c != '<' {
        return None;
    }
    let tagged = matches!(token.as_str(), "#Ref" | "#Port" | "#Fun");
    let class = match token.as_str() {
        "#Ref" => "#Ref<>",
        "#Port" => "#Port<>",
        "#Fun" => "#Fun<>",
        // A bare `<...>` is a pid only when it holds nothing but digits and
        // dots. `<` is also a comparison and the head of `<<...>>`, and a
        // binary's contents are the engine's answer rather than an identity.
        _ => "<pid>",
    };
    let mut body = String::new();
    let mut rest = chars.clone();
    for next in rest.by_ref() {
        if next == '<' {
            return None;
        }
        if next == '>' {
            let numeric = !body.is_empty() && body.chars().all(|c| c.is_ascii_digit() || c == '.');
            if !tagged && !numeric {
                return None;
            }
            *chars = rest;
            if tagged {
                token.clear();
            }
            return Some(class);
        }
        body.push(next);
    }
    None
}

/// How much of a normalised reason a baseline carries per divergence row.
///
/// A Common Test failure reason is `{Error, Stacktrace}` followed by the
/// location, and the stack is mostly `test_server` frames that every case in
/// every suite shares. The first few hundred characters are the error term and
/// the frame that raised it, which is what a person classifying the row needs;
/// the rest is harness plumbing repeated once per row.
///
/// The COMPARISON is over the whole normalised reason, never the excerpt, so
/// nothing is hidden by the cut. Two rows whose excerpts read alike and both
/// end in the elision marker differ somewhere past it, and the run's own
/// `suite.log` is where to look.
const REASON_EXCERPT: usize = 400;

/// One normalised reason, cut to what a baseline row can carry.
pub(crate) fn reason_excerpt(reason: &str) -> String {
    match reason.char_indices().nth(REASON_EXCERPT) {
        None => reason.to_owned(),
        Some((at, _)) => format!("{} ...", &reason[..at]),
    }
}

/// Append one accumulated token, replacing it by its class when it is one of
/// the things the harness varies rather than the engine.
fn flush_token(out: &mut String, token: &mut String) {
    if token.is_empty() {
        return;
    }
    let bare = token.trim_matches(['"', '\'']);
    // Absolute, or multi-segment relative. One slash and no leading one is
    // more often an arity (`lists:foo/1`) than a path, and an arity is the
    // engine's answer.
    let is_path = bare.starts_with('/') || bare.matches('/').count() > 1;
    let is_node = bare.split('@').count() == 2 && bare.split('@').all(|part| !part.is_empty());
    if is_path {
        out.push_str("<path>");
    } else if is_node {
        out.push_str("<node>");
    } else {
        out.push_str(token);
    }
    token.clear();
}

/// Common Test's end-of-run trailer, and the last thing a finished run writes
/// to its `suite.log`.
///
/// `test_server_ctrl:init_tester/10` prints it once `ts_tc/3` returns
/// (`lib/common_test/src/test_server_ctrl.erl`), after `run_test_cases/3` has
/// printed `=finished`, `=failed`, `=successful` and the two skip tallies.
/// Nothing follows it on a run that got that far.
pub(crate) const CT_TRAILER: &str = "=elapsed_time";

/// How much of an unfinished log to carry into the baseline as evidence.
const CT_TAIL_LINES: usize = 12;

/// The log's last lines when it did NOT finish, and `None` when it did.
///
/// POSITION, not presence, and that distinction is the whole gate. The very
/// same `print(major, "=elapsed_time ~w", ...)` runs while the tester is
/// UNWINDING from a crash -- it sits before the `case Result of {'EXIT',...}`
/// arm that reports the crash, so a log that died on its feet carries a
/// trailer with a stacktrace printed after it. Searching the file for the
/// string would call that run finished, which is exactly backwards.
///
/// An empty log is unfinished, not finished: a run that wrote nothing did not
/// reach the end of anything.
pub(crate) fn unfinished_tail(text: &str) -> Option<String> {
    let finished = text
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .is_some_and(|line| line.starts_with(CT_TRAILER));
    (!finished).then(|| {
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(CT_TAIL_LINES)..].join("\n")
    })
}

fn find_suite_log(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_suite_log(&path) {
                return Some(found);
            }
        } else if path.file_name().is_some_and(|name| name == "suite.log") {
            return Some(path);
        }
    }
    None
}
