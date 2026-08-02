#!/usr/bin/env python3
"""Tests for the focused bit-match counter harness."""

from __future__ import annotations

import importlib.util
import pathlib
import sys
import unittest


SCRIPT = pathlib.Path(__file__).with_name("perf_bitmatch_walk.py")
SPEC = importlib.util.spec_from_file_location("perf_bitmatch_walk", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
MODULE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MODULE
SPEC.loader.exec_module(MODULE)


class PerfBitmatchWalkTests(unittest.TestCase):
    def test_perf_parser_sums_hybrid_rows_and_skips_uncounted_sibling(self) -> None:
        text = """
100.00,msec,cpu_core/task-clock/u,100000000,100.00
<not counted>,msec,cpu_atom/task-clock/u,0,0.00
2000,,cpu_core/cycles/u,100000000,100.00
<not counted>,,cpu_atom/cycles/u,0,0.00
3000,,cpu_core/instructions/u,100000000,100.00
<not counted>,,cpu_atom/instructions/u,0,0.00
4000,,cpu_core/branches/u,100000000,100.00
<not counted>,,cpu_atom/branches/u,0,0.00
50,,cpu_core/branch-misses/u,100000000,100.00
<not counted>,,cpu_atom/branch-misses/u,0,0.00
"""
        self.assertEqual(
            MODULE.parse_perf_stat(text),
            {
                "task-clock": 100.0,
                "cycles": 2000.0,
                "instructions": 3000.0,
                "branches": 4000.0,
                "branch-misses": 50.0,
            },
        )

    def test_perf_parser_rejects_multiplexing(self) -> None:
        text = """
100.00,msec,task-clock:u,100000000,100.00
2000,,cycles:u,98000000,98.00
3000,,instructions:u,100000000,100.00
4000,,branches:u,100000000,100.00
50,,branch-misses:u,100000000,100.00
"""
        with self.assertRaisesRegex(MODULE.MeasurementError, "multiplexed cycles"):
            MODULE.parse_perf_stat(text)

    def test_probe_output_requires_exact_jit_activation(self) -> None:
        result = MODULE.parse_probe_output(
            "mode=jit bytes=16 iterations=3 fields=12 result=123 "
            "warmup_cache_insertions=1 warmup_native_completions=9 "
            "measurement_native_completions=3 match_attempts=15 "
            "helper_core_entries=15 unique_projections=15 shared_fallbacks=0 "
            "cursor_commits=12 mismatch_rollbacks=3\n"
        )
        MODULE.validate_probe(result, "jit", 16, 3)
        self.assertEqual(result.fields, 12)

    def test_interpreter_output_rejects_native_work(self) -> None:
        result = MODULE.parse_probe_output(
            "mode=interp bytes=16 iterations=3 fields=12 result=123 "
            "warmup_cache_insertions=0 warmup_native_completions=0 "
            "measurement_native_completions=1 match_attempts=15 "
            "helper_core_entries=15 unique_projections=15 shared_fallbacks=0 "
            "cursor_commits=12 mismatch_rollbacks=3\n"
        )
        with self.assertRaisesRegex(MODULE.MeasurementError, "unexpectedly recorded"):
            MODULE.validate_probe(result, "interp", 16, 3)

    def test_control_pair_accepts_different_counters_with_same_result(self) -> None:
        control = MODULE.ProbeResult("jit", 16, 0, 0, 123, 1, 9, 0, 0, 0, 0, 0, 0, 0)
        workload = MODULE.ProbeResult(
            "jit", 16, 3, 12, 123, 1, 9, 3, 15, 15, 15, 0, 12, 3
        )
        MODULE.validate_control_pair(control, workload)

    def test_control_pair_rejects_a_semantic_result_change(self) -> None:
        control = MODULE.ProbeResult("jit", 16, 0, 0, 123, 1, 9, 0, 0, 0, 0, 0, 0, 0)
        workload = MODULE.ProbeResult(
            "jit", 16, 3, 12, 124, 1, 9, 3, 15, 15, 15, 0, 12, 3
        )
        with self.assertRaisesRegex(MODULE.MeasurementError, "different results"):
            MODULE.validate_control_pair(control, workload)

    def test_probe_output_rejects_event_field_shape_drift(self) -> None:
        with self.assertRaisesRegex(MODULE.MeasurementError, "fields differ"):
            MODULE.parse_probe_output(
                "mode=jit bytes=16 iterations=3 fields=12 result=123 "
                "warmup_cache_insertions=1 warmup_native_completions=9 "
                "measurement_native_completions=3 match_attempts=15 "
                "helper_core_entries=15 unique_projections=15 shared_fallbacks=0 "
                "cursor_commits=12\n"
            )

    def test_probe_validation_rejects_event_value_drift(self) -> None:
        result = MODULE.parse_probe_output(
            "mode=jit bytes=16 iterations=3 fields=12 result=123 "
            "warmup_cache_insertions=1 warmup_native_completions=9 "
            "measurement_native_completions=3 match_attempts=15 "
            "helper_core_entries=15 unique_projections=14 shared_fallbacks=1 "
            "cursor_commits=12 mismatch_rollbacks=3\n"
        )
        with self.assertRaisesRegex(MODULE.MeasurementError, "event shape differs"):
            MODULE.validate_probe(result, "jit", 16, 3)

    def test_report_normalizes_medians_per_field(self) -> None:
        samples = {
            "interp": [
                {
                    "task-clock": 2.0,
                    "cycles": 200.0,
                    "instructions": 400.0,
                    "branches": 100.0,
                    "branch-misses": 4.0,
                },
                {
                    "task-clock": 4.0,
                    "cycles": 400.0,
                    "instructions": 800.0,
                    "branches": 200.0,
                    "branch-misses": 8.0,
                },
                {
                    "task-clock": 3.0,
                    "cycles": 300.0,
                    "instructions": 600.0,
                    "branches": 150.0,
                    "branch-misses": 6.0,
                },
            ],
            "jit": [
                {
                    "task-clock": 1.0,
                    "cycles": 100.0,
                    "instructions": 200.0,
                    "branches": 50.0,
                    "branch-misses": 2.0,
                }
            ]
            * 3,
        }
        report = MODULE.render(samples, fields=100, repeat=3)
        self.assertIn("interp            6.000", report)
        self.assertIn("jit               2.000", report)
        self.assertIn("JIT/interpreter instruction ratio: 0.333333", report)
        self.assertIn("each walk required N+1 attempts", report)


if __name__ == "__main__":
    unittest.main()
