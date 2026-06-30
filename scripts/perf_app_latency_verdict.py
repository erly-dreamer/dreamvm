#!/usr/bin/env python3
"""application-latency aggregate-perf-gate verdict math (ADR 0019).

This module is the LOAD-BEARING correctness core of the aggregate gate. It is
deliberately split out of the orchestrator shell script so it can be unit-tested
with synthetic per-class inputs WITHOUT a live run (the full run needs a
quiesced host + minutes of boot; this host is noisy). The orchestrator imports
nothing -- it pipes a JSON payload to `main()` on stdin -- but the test suite
imports `compute_verdict` directly.

THE METRIC (decided in ADR 0019 / docs/process/backlog.md "## application-latency"):

  Per class c, a single ratio r_c, lower-is-better:
    - throughput classes  -> r_c = CBEAM_throughput / DREAM_throughput
    - latency classes     -> r_c = DREAM_p99 / CBEAM_p99
  The GATING basket: pingpong / fanout / presence / http are LATENCY classes
  (p99). The saturation class is the THROUGHPUT class, but it is a DIAGNOSTIC
  (weighted 0 in the default basket, never co-loaded) -- excluded from gating;
  see DIAGNOSTIC_CLASSES below. Each gating class carries its mix WEIGHT w_c (the
  basket weights, e.g. 40/0/15/10/20).

  aggregate = weighted GEOMETRIC mean of r_c, weighted by w_c:
      aggregate = exp( sum_c( w_c * ln(r_c) ) / sum_c( w_c ) )

  VERDICT -- PASS iff ALL THREE hold:
    (1) aggregate <= 1.5                 (the headline within-1.5x bar)
    (2) max_c r_c <= 3.0                 (the anti-cliff floor: no single class
                                          may be more than 3x off, even if a
                                          small weight would let the geomean
                                          hide it)
    (3) total request errors == 0        (a fast leg that dropped requests is
                                          not a pass)

  GATED AT +S1. The +S{4,32} runs are mandatory-to-RUN and REPORT but inform
  the R6 scheduler lever, NOT the verdict.

A class with a non-finite or non-positive ratio (a leg produced zero
throughput / zero latency -- typically a boot or all-errored class) is treated
as an infinite ratio: it cannot pass condition (2), and it makes the geomean
infinite, so the gate fails loud rather than silently dividing by zero.
"""

from __future__ import annotations

import json
import math
import sys

# The default basket weights, parallel to CLASS_ORDER. Mirrors
# `MixWeights::default()` in crates/dreamvm-acceptance/src/ws_load.rs: the four
# real-application gating classes 40/15/10/20 with `saturation` weighted 0 (a
# synthetic diagnostic measured in isolation, never co-loaded -- see
# docs/perf/experiments/meter-fix.md). saturation's weight is moot anyway: it is
# a DIAGNOSTIC_CLASS and so is excluded from the aggregate regardless of weight.
CLASS_ORDER = ["pingpong", "saturation", "fanout", "presence", "http"]
DEFAULT_WEIGHTS = {
    "pingpong": 40,
    "saturation": 0,
    "fanout": 15,
    "presence": 10,
    "http": 20,
}

# Which metric direction each class uses. "throughput" -> r = CBEAM/DREAM rate
# (higher rate is better, so a slower DREAM yields r > 1). "latency" -> r =
# DREAM/CBEAM p99 (lower latency is better). ADR 0019: saturation is the
# throughput class; the rest are p99-latency classes.
CLASS_DIRECTION = {
    "pingpong": "latency",
    "saturation": "throughput",
    "fanout": "latency",
    "presence": "latency",
    "http": "latency",
}

# Synthetic dispatch-isolating proxies. Per ADR 0020 (and the methodology
# decision in docs/perf/experiments/meter-fix.md), these are REPORT-ONLY
# DIAGNOSTICS: their ratio is computed and shown, but they are EXCLUDED from the
# aggregate geomean, the anti-cliff floor, and the zero-error condition. They are
# the throughput/dispatch proxies (a real app does not generate a max-rate
# stressor as part of its latency-sensitive interaction mix), grouped with `fib`
# at the interpreter floor the JIT closes. Only the real-application classes
# (pingpong / fanout / presence / http) gate. The rig should ALSO stop running
# the diagnostics as concurrent co-load (they starve the gating classes at +S1);
# that basket-recomposition is the remaining meter-fix chunk -- this verdict
# layer is correct either way.
DIAGNOSTIC_CLASSES = {"saturation", "fib"}

AGGREGATE_BAR = 1.5
ANTI_CLIFF_BAR = 3.0

# A ratio at or above this is reported as "inf" rather than a huge float, so a
# boot-failed / all-errored class is unambiguous in the table.
_INF = float("inf")


def class_ratio(direction, dream_value, cbeam_value):
    """The per-class ratio r_c, lower-is-better, for one class.

    direction: "throughput" (r = CBEAM/DREAM rate) or "latency"
               (r = DREAM/CBEAM p99). Any other direction is a programmer error.
    A zero/negative denominator yields +inf (a degenerate leg fails loud).
    """
    if direction == "throughput":
        num, den = cbeam_value, dream_value
    elif direction == "latency":
        num, den = dream_value, cbeam_value
    else:
        raise ValueError(f"unknown class direction: {direction!r}")
    if den is None or den <= 0:
        return _INF
    if num is None or num < 0:
        return _INF
    r = num / den
    if not math.isfinite(r):
        return _INF
    return r


def weighted_geomean(ratios_weights):
    """Weighted geometric mean of (ratio, weight) pairs.

    geomean = exp( sum(w*ln(r)) / sum(w) ). A non-positive or non-finite ratio,
    or a non-positive total weight, yields +inf so the gate fails loud rather
    than producing a meaningless number.
    """
    total_w = 0.0
    acc = 0.0
    for r, w in ratios_weights:
        if w <= 0:
            continue
        if not math.isfinite(r) or r <= 0:
            return _INF
        acc += w * math.log(r)
        total_w += w
    if total_w <= 0:
        return _INF
    return math.exp(acc / total_w)


def compute_verdict(classes, weights=None):
    """Compute the per-class ratios, the weighted-geomean aggregate, and the
    3-condition verdict from a list of per-class measurements.

    `classes` is a list of dicts, each:
        {"class": "pingpong",
         "dream": <metric>, "cbeam": <metric>,   # the class's r-metric value
         "errors": <int>,                         # DREAM+CBEAM request errors
         "weight": <int, optional>}               # falls back to DEFAULT_WEIGHTS
    The metric is the p99 (latency classes) or the throughput (saturation),
    pre-selected by the caller per CLASS_DIRECTION -- this function does not
    re-key the JSON, it just applies the ratio direction.

    Returns a dict:
        {"per_class": [{"class","direction","dream","cbeam","ratio",
                        "weight","errors","ratio_pass"}...],
         "aggregate": float, "max_ratio": float, "total_errors": int,
         "cond_aggregate": bool, "cond_anticliff": bool, "cond_errors": bool,
         "pass": bool}
    """
    weights = weights or DEFAULT_WEIGHTS
    per_class = []
    ratios_weights = []
    total_errors = 0
    max_ratio = 0.0

    for c in classes:
        name = c["class"]
        direction = CLASS_DIRECTION.get(name, "latency")
        dream_v = c.get("dream")
        cbeam_v = c.get("cbeam")
        errors = int(c.get("errors", 0) or 0)
        weight = float(c.get("weight", weights.get(name, 0)))
        ratio = class_ratio(direction, dream_v, cbeam_v)
        # Diagnostics are reported but do NOT gate (no aggregate / anti-cliff /
        # error contribution). Everything else is a gating real-application class.
        gating = name not in DIAGNOSTIC_CLASSES
        ratio_pass = (not gating) or (math.isfinite(ratio) and ratio <= ANTI_CLIFF_BAR)

        if gating:
            total_errors += errors
            if ratio > max_ratio:
                max_ratio = ratio
            ratios_weights.append((ratio, weight))
        per_class.append(
            {
                "class": name,
                "direction": direction,
                "dream": dream_v,
                "cbeam": cbeam_v,
                "ratio": ratio,
                "weight": weight,
                "errors": errors,
                "ratio_pass": ratio_pass,
                "gating": gating,
            }
        )

    aggregate = weighted_geomean(ratios_weights)

    cond_aggregate = math.isfinite(aggregate) and aggregate <= AGGREGATE_BAR
    cond_anticliff = math.isfinite(max_ratio) and max_ratio <= ANTI_CLIFF_BAR
    cond_errors = total_errors == 0
    overall_pass = cond_aggregate and cond_anticliff and cond_errors

    return {
        "per_class": per_class,
        "aggregate": aggregate,
        "max_ratio": max_ratio,
        "total_errors": total_errors,
        "cond_aggregate": cond_aggregate,
        "cond_anticliff": cond_anticliff,
        "cond_errors": cond_errors,
        "pass": overall_pass,
    }


def _fmt_ratio(r):
    return "inf" if not math.isfinite(r) else f"{r:.3f}"


def render_report(result, scheduler_label="+S1", gating=True):
    """Human-readable per-class table + verdict block."""
    lines = []
    head = (
        f"  {'class':<12}{'dir':>11}{'DREAM':>14}"
        f"{'C BEAM':>14}{'r_c':>9}{'w':>6}{'err':>6}{'':>8}"
    )
    lines.append(head)
    for pc in result["per_class"]:
        if not pc.get("gating", True):
            verdict = "diag"  # reported, does not gate (ADR 0020)
        elif pc["ratio_pass"]:
            verdict = "ok"
        else:
            verdict = "CLIFF>3.0"
        dream_s = "-" if pc["dream"] is None else f"{pc['dream']:.1f}"
        cbeam_s = "-" if pc["cbeam"] is None else f"{pc['cbeam']:.1f}"
        lines.append(
            f"  {pc['class']:<12}{pc['direction']:>11}{dream_s:>14}"
            f"{cbeam_s:>14}{_fmt_ratio(pc['ratio']):>9}"
            f"{int(pc['weight']):>6}{pc['errors']:>6}{verdict:>10}"
        )
    lines.append("")
    lines.append(f"  aggregate (weighted geomean) : {_fmt_ratio(result['aggregate'])}")
    lines.append(f"  max class ratio              : {_fmt_ratio(result['max_ratio'])}")
    lines.append(f"  total request errors         : {result['total_errors']}")
    lines.append("")
    lines.append(
        f"  cond 1 aggregate <= {AGGREGATE_BAR}        : "
        f"{'PASS' if result['cond_aggregate'] else 'FAIL'}"
    )
    lines.append(
        f"  cond 2 no class r_c > {ANTI_CLIFF_BAR}     : "
        f"{'PASS' if result['cond_anticliff'] else 'FAIL'}"
    )
    lines.append(
        f"  cond 3 zero request errors    : "
        f"{'PASS' if result['cond_errors'] else 'FAIL'}"
    )
    lines.append("")
    gate_note = (
        f"  VERDICT ({scheduler_label}, GATING): "
        if gating
        else f"  scaling ({scheduler_label}, reported, NOT gating): "
    )
    lines.append(gate_note + ("PASS" if result["pass"] else "FAIL"))
    return "\n".join(lines)


def main(argv):
    """Stdin JSON -> stdout report + JSON verdict; exit 0 PASS / 1 FAIL.

    Stdin payload:
        {"classes": [{"class","dream","cbeam","errors","weight"?}...],
         "scheduler_label": "+S1", "gating": true}
    """
    raw = sys.stdin.read()
    payload = json.loads(raw)
    classes = payload["classes"]
    weights = payload.get("weights")
    scheduler_label = payload.get("scheduler_label", "+S1")
    gating = payload.get("gating", True)

    result = compute_verdict(classes, weights)
    print(render_report(result, scheduler_label, gating))

    # Emit a machine-readable verdict line too, for the orchestrator / the doc.
    summary = {
        "scheduler_label": scheduler_label,
        "gating": gating,
        "aggregate": (None if not math.isfinite(result["aggregate"]) else result["aggregate"]),
        "max_ratio": (None if not math.isfinite(result["max_ratio"]) else result["max_ratio"]),
        "total_errors": result["total_errors"],
        "pass": result["pass"],
    }
    print("VERDICT_JSON " + json.dumps(summary))

    # Only the gating (+S1) leg sets the exit status; the +S{4,32} legs report.
    if gating:
        return 0 if result["pass"] else 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
