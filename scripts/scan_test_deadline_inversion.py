#!/usr/bin/env python3
"""Find tests whose own deadlines can never fire before nextest's cap.

A test that bounds its own work with `Duration::from_secs(N)` prints a
diagnostic when that deadline fires: the child's stdout, its stderr, and which
leg timed out. nextest's whole-test cap prints "test timed out" and SIGKILLs.
When a test's sequential internal budgets SUM past the cap that applies to it,
the cap always wins and the useful diagnostic is unreachable code -- unreachable
exactly when it would be most useful.

This scan reports those tests. It is a lint, not an oracle: see LIMITATIONS.

    scripts/scan_test_deadline_inversion.py                # report
    scripts/scan_test_deadline_inversion.py --check        # exit 1 on a finding

Intended home is `cargo xtask` as a preflight integrity check, so the class
cannot come back. This standalone form exists because `crates/xtask` was held by
another lane when the scan was written.

LIMITATIONS (read before trusting a number)

  * The sum is a LOWER BOUND. It adds each `Duration::from_secs` literal in the
    body once. A helper called several times with one literal -- for example a
    `provision` closure that runs two bounded `mix` calls, invoked for both the
    oracle tree and the DREAM tree -- contributes its literal once here and four
    times in reality. `dream_plug_bandit_http_cycle_matches_oracle` scanned at
    300s and actually carried 660s.
  * `const` items in the same file and `let` bindings in the body are resolved
    textually; anything else is skipped. A bare reference counts once per
    mention, so a name that appears in a comment inside the body is counted as if
    it were a call.
  * `scaled(Duration::from_secs(N))` is counted at its DEBUG value (N * 10),
    which is the profile every ordinary sweep runs.
  * A test whose budgets are all in helper functions in another module is not
    seen at all.

So a finding is worth acting on and a clean scan is not proof.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import sys
import tomllib

WORKSPACE = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_CAP_SECS = 180.0
DEBUG_TIMEOUT_SCALE = 10.0

FROM_SECS = re.compile(r"Duration::from_secs\((\d+)\)")
FROM_MILLIS = re.compile(r"Duration::from_millis\((\d+)\)")
SCALED = re.compile(r"scaled\(\s*(?:std::time::)?Duration::from_secs\((\d+)\)\s*\)")
SCALED_CONST = re.compile(r"scaled\(\s*([A-Z][A-Z0-9_]*)\s*\)")
CONST_DECL = re.compile(
    r"const\s+([A-Z][A-Z0-9_]*)\s*:\s*(?:std::time::)?Duration\s*=\s*"
    r"(?:std::time::)?Duration::from_secs\((\d+)\)"
)
# `let oracle_timeout = Duration::from_secs(15);` and its `scaled` sibling. A
# named binding reused across legs is the normal shape once a test has been
# sized, so counting its declaration once and its uses not at all understates
# every test that has already been fixed.
LET_DECL = re.compile(
    r"let\s+([a-z_][a-z0-9_]*)\s*=\s*(?:std::time::)?Duration::from_secs\((\d+)\)\s*;"
)
LET_SCALED_DECL = re.compile(
    r"let\s+([a-z_][a-z0-9_]*)\s*=\s*(?:support::)?scaled\(\s*"
    r"(?:std::time::)?Duration::from_secs\((\d+)\)\s*\)\s*;"
)
FN_START = re.compile(r"^(?:pub\s+)?(?:async\s+)?fn\s+([a-z_][a-z0-9_]*)\s*\(")


def nextest_overrides() -> list[tuple[str, float]]:
    """(filter-expression, cap-seconds) for every slow-timeout override."""
    config = WORKSPACE / ".config" / "nextest.toml"
    if not config.is_file():
        return []
    data = tomllib.loads(config.read_text())
    out = []
    for override in data.get("profile", {}).get("default", {}).get("overrides", []):
        timeout = override.get("slow-timeout")
        if not isinstance(timeout, dict):
            continue
        period = timeout.get("period", "60s")
        after = timeout.get("terminate-after")
        if after is None:
            continue
        seconds = float(period.rstrip("s")) * float(after)
        out.append((override.get("filter", ""), seconds))
    return out


def cap_for(test_name: str, binary: str, package: str, overrides) -> float:
    """The cap that applies to one test, honouring name and binary overrides."""
    cap = DEFAULT_CAP_SECS
    for expression, seconds in overrides:
        if f"test({test_name})" in expression or f"test(/{test_name}/)" in expression:
            cap = seconds
        elif f"binary({binary})" in expression and "test(" not in expression:
            cap = seconds
        elif f"package({package})" in expression and "test(" not in expression:
            cap = seconds
    return cap


def budget_of(body: str, consts: dict[str, int]) -> float:
    """Sum the wall budgets a test body declares, in seconds. Lower bound."""
    total = 0.0
    # Resolve named bindings declared in the body, then delete their declarations
    # so neither the literal nor the name on that line is counted as a use.
    locals_: dict[str, float] = {}
    for name, seconds in LET_SCALED_DECL.findall(body):
        locals_[name] = int(seconds) * DEBUG_TIMEOUT_SCALE
    for name, seconds in LET_DECL.findall(body):
        locals_.setdefault(name, float(seconds))
    remaining = LET_SCALED_DECL.sub("", body)
    remaining = LET_DECL.sub("", remaining)
    # A `const` declared inside the body would otherwise be counted twice: once
    # for its literal and once for the name on the same line.
    remaining = CONST_DECL.sub("", remaining)
    body = remaining
    for match in SCALED.finditer(body):
        total += int(match.group(1)) * DEBUG_TIMEOUT_SCALE
    remaining = SCALED.sub("", remaining)
    for match in SCALED_CONST.finditer(remaining):
        if match.group(1) in consts:
            total += consts[match.group(1)] * DEBUG_TIMEOUT_SCALE
    remaining = SCALED_CONST.sub("", remaining)
    for match in FROM_SECS.finditer(remaining):
        total += int(match.group(1))
    for match in FROM_MILLIS.finditer(remaining):
        total += int(match.group(1)) / 1000.0
    # A budget can also arrive as a bare `const` reference -- `run_bounded(cmd,
    # OTP_ZOO_DREAM_TIMEOUT)`. Missing those is not a rounding error: it hid a
    # 300-second leg behind a 60-second one on the first pass of this scan.
    for name, seconds in consts.items():
        total += seconds * len(re.findall(rf"\b{name}\b", remaining))
    for name, seconds in locals_.items():
        total += seconds * len(re.findall(rf"\b{name}\b", remaining))
    return total


def scan_file(path: pathlib.Path):
    """Yield (test_name, budget_seconds) for each non-ignored #[test] in `path`."""
    text = path.read_text(errors="replace")
    consts = {name: int(value) for name, value in CONST_DECL.findall(text)}
    lines = text.split("\n")
    index = 0
    while index < len(lines):
        if lines[index].strip() != "#[test]":
            index += 1
            continue
        # Walk the attribute block for #[ignore] and find the fn line.
        cursor = index + 1
        ignored = False
        while cursor < len(lines) and lines[cursor].lstrip().startswith("#["):
            if "ignore" in lines[cursor]:
                ignored = True
            cursor += 1
        match = FN_START.match(lines[cursor].lstrip()) if cursor < len(lines) else None
        if ignored or match is None:
            index = cursor + 1
            continue
        # The body runs to the first column-0 closing brace.
        end = cursor + 1
        while end < len(lines) and lines[end] != "}":
            end += 1
        yield match.group(1), budget_of("\n".join(lines[cursor:end]), consts)
        index = end + 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--check", action="store_true", help="exit 1 when a test is over its cap"
    )
    args = parser.parse_args()

    overrides = nextest_overrides()
    findings = []
    for path in sorted((WORKSPACE / "crates").glob("*/tests/**/*.rs")):
        package = path.relative_to(WORKSPACE / "crates").parts[0]
        binary = path.stem
        for name, budget in scan_file(path):
            cap = cap_for(name, binary, package, overrides)
            # `>=`, not `>`: a sum equal to the cap still loses the race. The
            # landed fix for `dream_protocol_consolidation_matches_otp` names
            # exactly that case -- 60s plus 120s "summing to exactly the cap, so
            # the internal deadline could never fire first either".
            if budget >= cap:
                findings.append((budget, cap, name, path.relative_to(WORKSPACE)))

    if not findings:
        print("no test declares more sequential budget than its nextest cap allows")
        return 0

    findings.sort(reverse=True)
    print(f"{'budget':>8}  {'cap':>7}  test")
    print("-" * 78)
    for budget, cap, name, path in findings:
        print(f"{budget:7.0f}s  {cap:6.0f}s  {name}\n{'':18}{path}")
    print(
        f"\n{len(findings)} test(s) over cap. Each sum is a LOWER BOUND; see the "
        "module docstring."
    )
    return 1 if args.check else 0


if __name__ == "__main__":
    sys.exit(main())
