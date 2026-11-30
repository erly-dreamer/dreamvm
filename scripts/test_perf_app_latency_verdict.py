#!/usr/bin/env python3
"""Unit tests for the application-latency verdict math (scripts/perf_app_latency_verdict.py).

This is the load-bearing offline validation of the aggregate gate: the full
live run needs a quiesced host and minutes of boot, so the verdict math itself
must be proven correct WITHOUT a live run. The cases below feed synthetic
per-class measurements straight into `compute_verdict` and assert the verdict.

Run: python3 scripts/test_perf_app_latency_verdict.py   (exit 0 = all green)

Cases (the four the task names, plus a couple of edge guards):
  (a) all classes ~1.0                              -> PASS
  (b) one class at 26x with a SMALL weight          -> FAIL via cond 2 (r_c>3.0)
      even though the weighted geomean stays < 1.5
  (c) aggregate just over 1.5, all classes < 3.0    -> FAIL on cond 1 only
  (d) zero-vs-nonzero errors gating                 -> errors flip PASS->FAIL
"""

import math
import os
import sys

# Do not litter scripts/ with a __pycache__ when importing the sibling module.
sys.dont_write_bytecode = True

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from perf_app_latency_verdict import (  # noqa: E402
    AGGREGATE_BAR,
    ANTI_CLIFF_BAR,
    class_ratio,
    compute_verdict,
    weighted_geomean,
)

_FAILURES = []


def check(name, cond, detail=""):
    status = "ok  " if cond else "FAIL"
    print(f"  [{status}] {name}" + (f" -- {detail}" if detail and not cond else ""))
    if not cond:
        _FAILURES.append(name)


# A helper: build a class entry. For latency classes dream/cbeam are p99s; for
# the throughput (saturation) class they are throughputs. `compute_verdict`
# applies the right direction from CLASS_DIRECTION, so to make a latency class
# have ratio R we set dream = R*cbeam; to make the throughput class have ratio R
# (r = cbeam/dream) we set dream = cbeam/R.
def latency_class(name, ratio, cbeam=100.0, errors=0, weight=None):
    e = {"class": name, "dream": ratio * cbeam, "cbeam": cbeam, "errors": errors}
    if weight is not None:
        e["weight"] = weight
    return e


def throughput_class(name, ratio, cbeam=1000.0, errors=0, weight=None):
    # r = cbeam/dream  =>  dream = cbeam/ratio
    e = {"class": name, "dream": cbeam / ratio, "cbeam": cbeam, "errors": errors}
    if weight is not None:
        e["weight"] = weight
    return e


def approx(a, b, tol=1e-6):
    if not (math.isfinite(a) and math.isfinite(b)):
        return False
    return abs(a - b) <= tol * max(1.0, abs(a), abs(b))


# ---------------------------------------------------------------------------
# Primitive checks: the ratio direction + geomean kernel.
# ---------------------------------------------------------------------------
def test_primitives():
    print("primitives:")
    # approx never treats a non-finite operand as close to a finite one.
    check("approx(inf, finite) is False", approx(float("inf"), 5.0) is False)
    check("approx(finite, nan) is False", approx(5.0, float("nan")) is False)
    # latency: r = DREAM/CBEAM.
    check("latency ratio 2x", approx(class_ratio("latency", 200.0, 100.0), 2.0))
    # throughput: r = CBEAM/DREAM (slower DREAM -> r>1).
    check("throughput ratio 2x", approx(class_ratio("throughput", 500.0, 1000.0), 2.0))
    # degenerate denominators -> inf, fail loud.
    check("zero denom -> inf (lat)", class_ratio("latency", 5.0, 0.0) == float("inf"))
    check("zero denom -> inf (thr)", class_ratio("throughput", 0.0, 1000.0) == float("inf"))
    # geomean of all-1.0 is 1.0.
    check("geomean of 1s == 1", approx(weighted_geomean([(1.0, 40), (1.0, 20)]), 1.0))
    # geomean with an inf member is inf (fails loud).
    check(
        "geomean with inf -> inf",
        weighted_geomean([(1.0, 40), (float("inf"), 1)]) == float("inf"),
    )
    # weighted geomean: ln-space weighting. r=[2,8], w=[1,1] -> exp((ln2+ln8)/2)=4.
    check("geomean 2,8 w1,1 == 4", approx(weighted_geomean([(2.0, 1), (8.0, 1)]), 4.0))


# ---------------------------------------------------------------------------
# (a) all classes ~1.0 -> PASS.
# ---------------------------------------------------------------------------
def test_case_a_all_ones_pass():
    print("case (a) all classes ~1.0 -> PASS:")
    classes = [
        latency_class("pingpong", 1.0),
        throughput_class("saturation", 1.0),
        latency_class("fanout", 1.05),
        latency_class("presence", 0.98),
        latency_class("http", 1.02),
    ]
    r = compute_verdict(classes)
    check("aggregate near 1.0", approx(r["aggregate"], 1.0, tol=0.1), f"agg={r['aggregate']}")
    check("aggregate <= 1.5", r["cond_aggregate"])
    check("no class > 3.0", r["cond_anticliff"])
    check("zero errors", r["cond_errors"])
    check("PASS overall", r["pass"] is True)


# ---------------------------------------------------------------------------
# (b) one class at 26x with a SMALL weight -> FAIL via the r_c>3.0 ceiling,
#     even though the weighted geomean alone might be < 1.5.
# ---------------------------------------------------------------------------
def test_case_b_anticliff_fail():
    print("case (b) one 26x GATING class, small weight -> FAIL on cond 2:")
    # fanout (a gating class) at 26x but weight 1; everyone else ~1.0 at large
    # weight, so the ln-space geomean is dominated by the 1.0s and stays under
    # 1.5 -- the ANTI-CLIFF floor is what must catch this. saturation is present
    # but at 1.0 and is a DIAGNOSTIC (must not affect the verdict either way).
    classes = [
        latency_class("pingpong", 1.0, weight=80),
        throughput_class("saturation", 1.0, weight=1),
        latency_class("fanout", 26.0, weight=1),
        latency_class("presence", 1.0, weight=80),
        latency_class("http", 1.0, weight=80),
    ]
    r = compute_verdict(classes)
    # The weighted geomean really is < 1.5 here (the test's whole point).
    check(
        "geomean stays < 1.5 despite the cliff",
        r["aggregate"] < AGGREGATE_BAR,
        f"agg={r['aggregate']}",
    )
    check("cond 1 (aggregate) PASSES", r["cond_aggregate"])
    check("cond 2 (anti-cliff) FAILS", r["cond_anticliff"] is False)
    check("max ratio ~26", approx(r["max_ratio"], 26.0, tol=0.01), f"max={r['max_ratio']}")
    check("FAIL overall (via cond 2)", r["pass"] is False)


# ---------------------------------------------------------------------------
# (c) aggregate just over 1.5 with ALL classes < 3.0 -> FAIL on condition 1.
# ---------------------------------------------------------------------------
def test_case_c_aggregate_just_over_fail():
    print("case (c) aggregate just over 1.5, all classes < 3.0 -> FAIL on cond 1:")
    # Every GATING class at 1.6: each r_c is under the 3.0 cliff, but the geomean
    # of all-1.6 is exactly 1.6 > 1.5. saturation is set to a wild 50x to PROVE
    # the diagnostic is excluded -- if it gated, cond 2 would fail and the
    # aggregate would blow past 1.6.
    classes = [
        latency_class("pingpong", 1.6),
        throughput_class("saturation", 50.0),
        latency_class("fanout", 1.6),
        latency_class("presence", 1.6),
        latency_class("http", 1.6),
    ]
    r = compute_verdict(classes)
    check("aggregate ~1.6 (> 1.5), saturation excluded", approx(r["aggregate"], 1.6, tol=0.001), f"agg={r['aggregate']}")
    check("cond 1 (aggregate) FAILS", r["cond_aggregate"] is False)
    check("cond 2 (anti-cliff) PASSES (50x saturation is a diagnostic)", r["cond_anticliff"])
    check("zero errors", r["cond_errors"])
    check("FAIL overall (via cond 1 only)", r["pass"] is False)

    # And the boundary: exactly 1.5 must PASS (<=, not <).
    boundary = [
        latency_class("pingpong", 1.5),
        throughput_class("saturation", 1.5),
        latency_class("fanout", 1.5),
        latency_class("presence", 1.5),
        latency_class("http", 1.5),
    ]
    rb = compute_verdict(boundary)
    check("exactly 1.5 PASSES cond 1 (<=)", rb["cond_aggregate"], f"agg={rb['aggregate']}")
    check("exactly 1.5 PASSES overall", rb["pass"] is True)


# ---------------------------------------------------------------------------
# (d) zero-vs-nonzero errors gating: an otherwise-passing basket flips to FAIL
#     the instant ANY class reports a request error.
# ---------------------------------------------------------------------------
def test_case_d_errors_gate():
    print("case (d) zero-vs-nonzero errors gating:")
    base = [
        latency_class("pingpong", 1.0),
        throughput_class("saturation", 1.0),
        latency_class("fanout", 1.0),
        latency_class("presence", 1.0),
        latency_class("http", 1.0),
    ]
    clean = compute_verdict(base)
    check("clean basket PASSES", clean["pass"] is True)

    # Inject a single request error into the http class -- ratios untouched.
    dirty = [dict(c) for c in base]
    dirty[4]["errors"] = 1
    rd = compute_verdict(dirty)
    check("cond 1 still PASSES", rd["cond_aggregate"])
    check("cond 2 still PASSES", rd["cond_anticliff"])
    check("cond 3 (errors) FAILS", rd["cond_errors"] is False)
    check("total_errors counted", rd["total_errors"] == 1)
    check("FAIL overall (via cond 3 only)", rd["pass"] is False)


# ---------------------------------------------------------------------------
# Edge guard: a degenerate (boot-failed) class -> inf ratio -> FAIL loud, never
# a silent divide-by-zero or a spurious pass.
# ---------------------------------------------------------------------------
def test_case_e_degenerate_class():
    print("edge: degenerate (zero-metric) GATING class -> FAIL loud:")
    classes = [
        latency_class("pingpong", 1.0),
        throughput_class("saturation", 1.0),
        # fanout (a GATING latency class) has a degenerate (zero) denominator --
        # the C BEAM leg produced no usable p99 (boot/all-errored) -> r = inf.
        {"class": "fanout", "dream": 100.0, "cbeam": 0.0, "errors": 0},
        latency_class("presence", 1.0),
        latency_class("http", 1.0),
    ]
    r = compute_verdict(classes)
    check("ratio is inf", math.isinf(r["max_ratio"]))
    check("aggregate is inf", math.isinf(r["aggregate"]))
    check("cond 1 FAILS (inf)", r["cond_aggregate"] is False)
    check("cond 2 FAILS (inf > 3.0)", r["cond_anticliff"] is False)
    check("FAIL overall", r["pass"] is False)


# ---------------------------------------------------------------------------
# (f) saturation is a DIAGNOSTIC: a wild saturation ratio + a degenerate/errored
#     saturation leg must NOT gate (ADR 0020 + the meter-fix methodology). The
#     gating real-app classes alone decide.
# ---------------------------------------------------------------------------
def test_case_f_saturation_is_diagnostic():
    print("case (f) saturation diagnostic -> never gates:")
    classes = [
        latency_class("pingpong", 1.0),
        # saturation catastrophic AND degenerate AND errored -- all ignored.
        {"class": "saturation", "dream": 0.0, "cbeam": 1000.0, "errors": 9},
        latency_class("fanout", 1.0),
        latency_class("presence", 1.0),
        latency_class("http", 1.0),
    ]
    r = compute_verdict(classes)
    check("aggregate near 1.0 (saturation excluded)", approx(r["aggregate"], 1.0, tol=0.05), f"agg={r['aggregate']}")
    check("cond 1 PASSES", r["cond_aggregate"])
    check("cond 2 PASSES (no inf from the diagnostic)", r["cond_anticliff"])
    check("cond 3 PASSES (diagnostic errors not counted)", r["cond_errors"])
    check("total_errors == 0 (diagnostic errors excluded)", r["total_errors"] == 0)
    check("PASS overall", r["pass"] is True)
    sat = next(pc for pc in r["per_class"] if pc["class"] == "saturation")
    check("saturation row marked non-gating", sat["gating"] is False)


def main():
    print(f"application-latency verdict self-test (bar={AGGREGATE_BAR}, anti-cliff={ANTI_CLIFF_BAR})")
    print()
    test_primitives()
    test_case_a_all_ones_pass()
    test_case_b_anticliff_fail()
    test_case_c_aggregate_just_over_fail()
    test_case_d_errors_gate()
    test_case_e_degenerate_class()
    test_case_f_saturation_is_diagnostic()
    print()
    if _FAILURES:
        print(f"FAILED: {len(_FAILURES)} check(s): {', '.join(_FAILURES)}")
        return 1
    print("ALL GREEN")
    return 0


if __name__ == "__main__":
    sys.exit(main())
