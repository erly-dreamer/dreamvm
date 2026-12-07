#!/usr/bin/env python3

from __future__ import annotations

import importlib.util
import json
import os
from contextlib import ExitStack
import pathlib
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock


SCRIPT = pathlib.Path(__file__).with_name("perf-process-density.py")
SPEC = importlib.util.spec_from_file_location("perf_process_density", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
HARNESS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(HARNESS)


def metrics(value: int) -> dict[str, int]:
    return {name: value for name in HARNESS.METRICS}


def observation(
    runtime: str, repetition: int, count: int, base: int, total: int
) -> dict:
    marginal = total - base
    return {
        "runtime": runtime,
        "repetition": repetition,
        "worker_count": count,
        "baseline": {"metrics_kib": metrics(base)},
        "sample": {"metrics_kib": metrics(total)},
        "marginal_kib": metrics(marginal),
        "marginal_per_process_kib": {
            name: marginal / count if count else None for name in HARNESS.METRICS
        },
    }


def matched_pair(
    repetition: int,
    count: int,
    dream_base: int,
    dream_total: int,
    otp_base: int,
    otp_total: int,
) -> dict:
    return {
        "pair_id": f"r{repetition}-n{count}",
        "repetition": repetition,
        "worker_count": count,
        "dream": observation("dream", repetition, count, dream_base, dream_total),
        "otp": observation("otp", repetition, count, otp_base, otp_total),
    }


def write_values(directory: pathlib.Path, values: dict[str, str]) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for name, value in values.items():
        (directory / name).write_text(value, encoding="ascii")


def v2_values(*, limit: int, current: int, high: int | None = None) -> dict[str, str]:
    return {
        "memory.max": f"{limit}\n",
        "memory.current": f"{current}\n",
        "memory.high": "max\n" if high is None else f"{high}\n",
        "memory.swap.max": "0\n",
        "memory.swap.current": "0\n",
        "memory.events": "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\n",
        "memory.events.local": "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\n",
        "memory.swap.events": "high 0\nmax 0\nfail 0\n",
        "memory.pressure": (
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"
            "full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n"
        ),
    }


class PerfProcessDensityTest(unittest.TestCase):
    def test_rejected_population_windows_survive_failed_packet_and_cleanup(
        self,
    ) -> None:
        cases = [(0, False), (0, True), (2, False), (2, True)]
        for target, whole_child in cases:
            with self.subTest(target=target, whole_child=whole_child):
                session = mock.Mock()
                session.process.pid = 123
                baseline_count = 13
                session.wait_for_progress.side_effect = [
                    (baseline_count, 1), (baseline_count, 1),
                    (baseline_count + target, 2),
                ]
                snapshot = {
                    "proc": {"status": {"VmSize": 100, "VmSwap": 0}},
                    "metrics_kib": metrics(100),
                }
                session.snapshot.return_value = snapshot
                hosts = [
                    {"effective_available_kib": 10**9, "ordinal": i} for i in range(5)
                ]
                rejected = {"valid": False, "reasons": ["memory pressure"]}
                healthy = {"valid": True, "reasons": []}
                windows = [healthy, rejected] if whole_child else [rejected]
                writer = os.open(os.devnull, os.O_WRONLY)
                with tempfile.TemporaryDirectory() as directory, ExitStack() as patches:
                    output = pathlib.Path(directory) / "failed.json"
                    patches.enter_context(
                        mock.patch.object(HARNESS, "ChildSession", return_value=session)
                    )
                    patches.enter_context(
                        mock.patch.object(
                            HARNESS, "host_memory_snapshot", side_effect=hosts
                        )
                    )
                    patches.enter_context(
                        mock.patch.object(HARNESS, "host_provenance", return_value={})
                    )
                    patches.enter_context(
                        mock.patch.object(
                            HARNESS, "resolve_tools", return_value=(SCRIPT, SCRIPT, {})
                        )
                    )
                    patches.enter_context(
                        mock.patch.object(
                            HARNESS, "runtime_environment", return_value=({}, {})
                        )
                    )
                    patches.enter_context(
                        mock.patch.object(
                            HARNESS, "open_control_writer", return_value=writer
                        )
                    )
                    patches.enter_context(
                        mock.patch.object(
                            HARNESS, "apply_address_space_limit", return_value={}
                        )
                    )
                    patches.enter_context(mock.patch.object(HARNESS, "authorize_chunk"))
                    patches.enter_context(
                        mock.patch.object(
                            HARNESS, "check_increment_admission", return_value={}
                        )
                    )
                    post = patches.enter_context(
                        mock.patch.object(HARNESS, "check_post_snapshot")
                    )
                    patches.enter_context(
                        mock.patch.object(
                            HARNESS, "memory_health_window", side_effect=windows
                        )
                    )
                    cleanup = patches.enter_context(
                        mock.patch.object(HARNESS, "cleanup_active_children")
                    )
                    with self.assertRaisesRegex(ValueError, "memory window"):
                        HARNESS.main(
                            [
                                "--counts",
                                str(target),
                                "--repetitions",
                                "1",
                                "--memory-cap-mib",
                                "1",
                                "--output",
                                str(output),
                            ]
                        )
                    packet = json.loads(output.read_text())
                    self.assertEqual(packet["campaign"]["status"], "failed")
                    self.assertEqual(packet["pairs"], [])
                    attempt = packet["attempts"][0]
                    self.assertEqual(attempt["status"], "failed")
                    evidence = attempt["rejected_memory_window"]
                    self.assertEqual(
                        evidence["scope"],
                        "whole-child"
                        if whole_child
                        else "zero-worker"
                        if target == 0
                        else "chunk",
                    )
                    self.assertEqual(
                        evidence["observed_process_count"], baseline_count + target
                    )
                    self.assertEqual(evidence["spawned_worker_count"], target)
                    self.assertNotIn("observed_worker_count", evidence)
                    self.assertEqual(evidence["snapshot"], snapshot)
                    self.assertEqual(
                        evidence["host_before"], hosts[2 if whole_child else 3]
                    )
                    self.assertEqual(evidence["host_after"], hosts[4])
                    self.assertEqual(evidence["health_window"], rejected)
                    self.assertEqual(
                        len(evidence["control_progress"]),
                        int(whole_child and target != 0),
                    )
                    self.assertEqual(post.call_count, int(whole_child))
                    session.close.assert_called_once()
                    cleanup.assert_called_once()
                    with self.assertRaises(OSError):
                        os.fstat(writer)

    def test_counts_and_order_are_exact_and_interleaved(self) -> None:
        self.assertEqual(HARNESS.parse_counts("0,10,10,100"), (0, 10, 100))
        self.assertEqual(HARNESS.runtime_order(0, 0), ("dream", "otp"))
        self.assertEqual(HARNESS.runtime_order(0, 1), ("otp", "dream"))
        self.assertEqual(HARNESS.runtime_order(1, 0), ("otp", "dream"))
        with self.assertRaises(Exception):
            HARNESS.parse_counts("10,-1")

    def test_payload_commands_preserve_default_and_match_both_runtimes(self) -> None:
        inputs = (
            pathlib.Path("/dream"), pathlib.Path("/erl"), 10, 4,
            pathlib.Path("c"), 20,
        )
        empty = HARNESS.subject_commands(*inputs)
        self.assertEqual(
            empty["dream"][3:],
            ["spawn_idle:run_chunked/4", "10", "4", "[99]", "20"],
        )
        self.assertTrue(
            empty["otp"][-1].endswith("spawn_idle:run_chunked(10,4,[99],20),halt().")
        )
        self.assertEqual(HARNESS.arguments([]).payload, "empty")
        self.assertEqual(HARNESS.PAYLOAD_ENTRY_COUNTS["map_work"], 0)
        for mode in ("floats", "mixed", "map_work"):
            with self.subTest(mode=mode):
                commands = HARNESS.subject_commands(*inputs, payload_mode=mode)
                self.assertEqual(
                    commands["dream"][3:],
                    ["spawn_idle:run_chunked/5", "10", "4", "[99]", "20", mode],
                )
                self.assertEqual(commands["otp"][:-1], empty["otp"][:-1])
                self.assertTrue(
                    commands["otp"][-1].endswith(
                        f"spawn_idle:run_chunked(10,4,[99],20,{mode}),halt()."
                    )
                )

    def test_marker_parser_requires_exact_progress_and_topology(self) -> None:
        self.assertEqual(
            HARNESS.marker_from_line(b"{dreamvm_process_density_ready,10,4,17,1,1}\n"),
            (10, 4, 17, 1, 1),
        )
        for rejected in (
            b"prefix {dreamvm_process_density_ready,10,4,17,1,1}",
            b"{dreamvm_process_density_ready,-1,4,17,1,1}",
            b"{dreamvm_process_density_ready,10,4,17}",
        ):
            with self.subTest(rejected=rejected):
                self.assertIsNone(HARNESS.marker_from_line(rejected))

    def test_progress_requires_same_topology_and_exact_process_delta(self) -> None:
        session = object.__new__(HARNESS.ChildSession)
        session.runtime = "test"
        session.command = []
        session.target = 4
        session.started_ns = 0
        session.buffered = bytearray(
            b"{dreamvm_process_density_ready,4,0,17,1,1}\n"
            b"{dreamvm_process_density_ready,4,0,17,1,1}\n"
            b"{dreamvm_process_density_ready,4,4,21,1,1}\n"
        )
        session.marker_count = 0
        session.initial_process_count = None
        session.topology = None
        session.process = mock.Mock(stdout=mock.Mock())
        self.assertEqual(session.wait_for_progress(0, 1)[0], 17)
        self.assertEqual(session.wait_for_progress(0, 1)[0], 17)
        self.assertEqual(session.wait_for_progress(4, 1)[0], 21)

        session.buffered = bytearray(b"{dreamvm_process_density_ready,4,4,22,1,1}\n")
        session.marker_count = 0
        session.initial_process_count = 17
        with self.assertRaisesRegex(ValueError, "process-count delta"):
            session.wait_for_progress(4, 1)

        session.buffered = bytearray(b"{dreamvm_process_density_ready,4,4,21,2,2}\n")
        session.marker_count = 0
        with self.assertRaisesRegex(ValueError, "scheduler topology"):
            session.wait_for_progress(4, 1)

    def test_runtime_environment_scrubs_erlang_overrides_for_both_subjects(
        self,
    ) -> None:
        environment, provenance = HARNESS.runtime_environment(
            {
                "PATH": "/bin",
                "DREAMVM_SCHEDULERS": "8",
                "ERL_FLAGS": "+S 8",
                "ERL_AFLAGS": "+S 4",
                "ERL_ZFLAGS": "+S 2",
                "ERL_LIBS": "/tmp/lib",
                "ERL_CRASH_DUMP": "/repo/erl_crash.dump",
                "MALLOC_ARENA_MAX": "1",
            }
        )
        self.assertEqual(environment["PATH"], "/bin")
        self.assertEqual(environment["MALLOC_ARENA_MAX"], "1")
        self.assertEqual(environment["ERL_CRASH_DUMP"], HARNESS.os.devnull)
        self.assertFalse(set(HARNESS.RUNTIME_FLAG_ENV_KEYS) & environment.keys())
        self.assertEqual(
            provenance["scrubbed_keys"],
            [
                "DREAMVM_SCHEDULERS",
                "ERL_AFLAGS",
                "ERL_CRASH_DUMP",
                "ERL_FLAGS",
                "ERL_LIBS",
                "ERL_ZFLAGS",
            ],
        )
        self.assertEqual(provenance["allocator_inputs"], {"MALLOC_ARENA_MAX": "1"})

    def test_proc_parsers_retain_independent_memory_sources(self) -> None:
        fields = ["S"] + ["0"] * 21
        fields[7:11] = ["11", "12", "13", "14"]
        fields[19] = "12345"
        fields[21] = "7"
        parsed_stat = HARNESS.parse_stat(
            "42 (command with spaces) " + " ".join(fields), 4096
        )
        self.assertEqual(parsed_stat["starttime_ticks"], 12345)
        self.assertEqual(parsed_stat["rss_kib"], 28)

        with tempfile.TemporaryDirectory() as directory:
            proc_root = pathlib.Path(directory)
            process_root = proc_root / "42"
            process_root.mkdir()
            (process_root / "stat").write_text(
                "42 (beam.smp) " + " ".join(fields), encoding="ascii"
            )
            (process_root / "status").write_text(
                "VmPeak:\t140 kB\nVmSize:\t130 kB\nVmRSS:\t100 kB\n"
                "VmHWM:\t120 kB\nRssAnon:\t70 kB\nVmSwap:\t0 kB\n"
                "Threads:\t4\n",
                encoding="ascii",
            )
            (process_root / "smaps_rollup").write_text(
                "Rss: 101 kB\nPss: 80 kB\nPrivate_Clean: 3 kB\n"
                "Private_Dirty: 62 kB\nAnonymous: 69 kB\nSwapPss: 2 kB\n",
                encoding="ascii",
            )
            snapshot = HARNESS.memory_snapshot(42, proc_root=proc_root)

        self.assertEqual(snapshot["metrics_kib"]["pss_kib"], 80)
        self.assertEqual(snapshot["metrics_kib"]["private_kib"], 65)
        self.assertEqual(snapshot["proc"]["status"]["VmSize"], 130)
        self.assertIn(
            "Pss_Anon",
            snapshot["proc"]["missing_optional_fields"]["smaps_rollup"],
        )

    def test_cgroup_v2_uses_each_visible_ancestor_current_and_limit(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            proc_root = root / "proc"
            cgroup_root = root / "cgroup"
            (proc_root / "self").mkdir(parents=True)
            (proc_root / "pressure").mkdir()
            (proc_root / "self/cgroup").write_text("0::/slice/test\n", encoding="ascii")
            (proc_root / "self/mountinfo").write_text(
                f"36 25 0:32 / {cgroup_root} rw - cgroup2 cgroup rw\n",
                encoding="ascii",
            )
            (proc_root / "meminfo").write_text(
                "MemTotal: 8000 kB\nMemAvailable: 6000 kB\n"
                "SwapTotal: 0 kB\nSwapFree: 0 kB\n",
                encoding="ascii",
            )
            write_values(
                cgroup_root / "slice/test",
                v2_values(limit=8 * 1024 * 1024, current=1024 * 1024),
            )
            write_values(
                cgroup_root / "slice",
                v2_values(limit=4 * 1024 * 1024, current=2 * 1024 * 1024),
            )
            write_values(
                cgroup_root,
                v2_values(limit=16 * 1024 * 1024, current=2 * 1024 * 1024),
            )
            snapshot = HARNESS.host_memory_snapshot(proc_root=proc_root)

        self.assertEqual(snapshot["effective_available_kib"], 2048)
        self.assertEqual(snapshot["cgroup"]["resolution"], "mountinfo")
        self.assertEqual(
            [level["path"] for level in snapshot["cgroup"]["ancestors"]],
            ["/slice/test", "/slice", "/"],
        )

    def test_cgroup_mount_root_maps_namespaced_membership(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            proc_root = root / "proc"
            mount_point = root / "visible"
            (proc_root / "self").mkdir(parents=True)
            (proc_root / "self/cgroup").write_text(
                "0::/host/slice/leaf\n", encoding="ascii"
            )
            (proc_root / "self/mountinfo").write_text(
                f"36 25 0:32 /host/slice {mount_point} rw - cgroup2 cgroup rw\n",
                encoding="ascii",
            )
            write_values(mount_point / "leaf", v2_values(limit=4096, current=1024))
            write_values(mount_point, v2_values(limit=8192, current=1024))
            snapshot = HARNESS.cgroup_snapshot(proc_root=proc_root)

        self.assertEqual(snapshot["membership_path"], "/host/slice/leaf")
        self.assertEqual(
            [level["path"] for level in snapshot["ancestors"]], ["/leaf", "/"]
        )
        self.assertIn("hidden above", snapshot["namespace_limit"])

    def test_cgroup_mount_selection_skips_unrelated_first_mount(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            proc_root = root / "proc"
            unrelated = root / "unrelated"
            related = root / "related"
            (proc_root / "self").mkdir(parents=True)
            (proc_root / "self/cgroup").write_text(
                "0::/tenant/leaf\n", encoding="ascii"
            )
            (proc_root / "self/mountinfo").write_text(
                f"35 25 0:32 /other {unrelated} rw - cgroup2 cgroup rw\n"
                f"36 25 0:32 /tenant {related} rw - cgroup2 cgroup rw\n",
                encoding="ascii",
            )
            write_values(related / "leaf", v2_values(limit=4096, current=1024))
            write_values(related, v2_values(limit=8192, current=1024))
            snapshot = HARNESS.cgroup_snapshot(proc_root=proc_root)

        self.assertEqual(snapshot["mount"]["mount_point"], str(related))
        self.assertEqual(
            [level["path"] for level in snapshot["ancestors"]], ["/leaf", "/"]
        )

    def test_cgroup_v1_retains_failcnt_oom_and_parent_headroom(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            proc_root = root / "proc"
            mount_point = root / "memory"
            (proc_root / "self").mkdir(parents=True)
            (proc_root / "self/cgroup").write_text(
                "7:memory,cpu:/slice/test\n", encoding="ascii"
            )
            (proc_root / "self/mountinfo").write_text(
                f"37 25 0:33 / {mount_point} rw - cgroup cgroup rw,memory\n",
                encoding="ascii",
            )
            leaf_values = {
                "memory.limit_in_bytes": "8388608\n",
                "memory.usage_in_bytes": "1048576\n",
                "memory.soft_limit_in_bytes": "4194304\n",
                "memory.memsw.limit_in_bytes": "8388608\n",
                "memory.memsw.usage_in_bytes": "1048576\n",
                "memory.failcnt": "3\n",
                "memory.memsw.failcnt": "2\n",
                "memory.oom_control": "oom_kill_disable 0\nunder_oom 0\n",
                "memory.use_hierarchy": "1\n",
            }
            parent_values = dict(leaf_values)
            parent_values["memory.limit_in_bytes"] = "4194304\n"
            parent_values["memory.usage_in_bytes"] = "2097152\n"
            write_values(mount_point / "slice/test", leaf_values)
            write_values(mount_point / "slice", parent_values)
            write_values(mount_point, leaf_values)
            snapshot = HARNESS.cgroup_snapshot(proc_root=proc_root)

        self.assertEqual(snapshot["remaining_kib"], 2048)
        self.assertEqual(snapshot["version"], 1)
        self.assertEqual(snapshot["ancestors"][0]["failcnt"], 3)
        self.assertEqual(snapshot["ancestors"][0]["memsw_failcnt"], 2)

    def test_memory_health_rejects_events_pressure_and_swap(self) -> None:
        identity = {
            "version": 2,
            "available": True,
            "membership_path": "/leaf",
            "mount": {"root": "/", "mount_point": "/cg"},
        }
        before_level = {
            "path": "/leaf",
            "device_inode": [1, 2],
            "events": {"high": 1},
            "events_local": {"high": 1},
            "swap_events": {"fail": 0},
            "swap_current_bytes": 0,
            "pressure": {
                "some": {"total": 0},
                "full": {"total": 0},
            },
        }
        after_level = {
            **before_level,
            "events": {"high": 2},
            "events_local": {"high": 2},
            "swap_current_bytes": 4096,
            "pressure": {
                "some": {"total": 300_000},
                "full": {"total": 20_000},
            },
        }
        before = {
            "observed_monotonic_ns": 0,
            "meminfo_kib": {"SwapFree": 10000},
            "memory_pressure": {
                "some": {"total": 0},
                "full": {"total": 0},
            },
            "cgroup": {**identity, "ancestors": [before_level]},
        }
        after = {
            "observed_monotonic_ns": 1_000_000_000,
            "meminfo_kib": {"SwapFree": 8000},
            "memory_pressure": {
                "some": {"total": 300_000},
                "full": {"total": 20_000},
            },
            "cgroup": {**identity, "ancestors": [after_level]},
        }
        health = HARNESS.memory_health_window(
            before,
            after,
            max_some_fraction=0.25,
            max_full_fraction=0.01,
            max_host_swap_delta_kib=1024,
        )
        self.assertFalse(health["valid"])
        reasons = "\n".join(health["reasons"])
        self.assertIn("counter high increased", reasons)
        self.assertIn("pressure some fraction", reasons)
        self.assertIn("swap current increased", reasons)
        self.assertIn("host swap use increased", reasons)

    def test_increment_admission_uses_current_headroom_and_floor(self) -> None:
        host = {"effective_available_kib": 1000}
        accepted = HARNESS.check_increment_admission(
            count=10,
            cap_kib=1000,
            current_rss_kib=100,
            slope_kib=10,
            host=host,
            available_fraction=0.25,
            min_available_kib=500,
        )
        self.assertEqual(accepted["projected_child_rss_kib"], 200)
        with self.assertRaisesRegex(ValueError, "availability floor"):
            HARNESS.check_increment_admission(
                count=60,
                cap_kib=1000,
                current_rss_kib=100,
                slope_kib=10,
                host=host,
                available_fraction=1.0,
                min_available_kib=500,
            )

    def test_marginals_remain_signed(self) -> None:
        baseline = {"metrics_kib": metrics(100)}
        sample = {"metrics_kib": metrics(90)}
        marginal, per_process = HARNESS.marginal_metrics(sample, baseline, 10)
        self.assertEqual(marginal["pss_kib"], -10)
        self.assertEqual(per_process["pss_kib"], -1.0)

    def test_summary_retains_signed_pairs_and_qualifies_ratios(self) -> None:
        pairs = [
            matched_pair(1, 10, 100, 140, 200, 220),
            matched_pair(2, 10, 110, 160, 200, 190),
            matched_pair(3, 10, 100, 90, 100, 120),
        ]
        comparison = HARNESS.build_summaries(pairs)["comparisons"]["10"]
        difference = comparison["dream_minus_otp_marginal_per_process_kib"]
        self.assertEqual(difference["pss_kib"]["samples"], [2.0, 6.0, -3.0])
        ratio = comparison["matched_dream_to_otp_ratio"]["pss_kib"]
        self.assertEqual(ratio["summary"]["samples"], [2.0])
        self.assertEqual(
            ratio["excluded_pairs"],
            [
                {"pair_id": "r2-n10", "reason": "nonpositive_otp"},
                {"pair_id": "r3-n10", "reason": "nonpositive_dream"},
            ],
        )
        self.assertFalse(comparison["inference"]["eligible"])

    def test_summary_rejects_duplicate_and_incomplete_blocks(self) -> None:
        complete = matched_pair(1, 10, 100, 140, 200, 220)
        with self.assertRaisesRegex(ValueError, "duplicate matched block"):
            HARNESS.build_summaries([complete, complete])
        incomplete = dict(complete)
        incomplete.pop("otp")
        with self.assertRaisesRegex(ValueError, "no otp observation"):
            HARNESS.build_summaries([incomplete])

    def test_deadline_bounds_fifo_setup(self) -> None:
        process = mock.Mock()
        process.poll.return_value = None
        with self.assertRaises(HARNESS.HarnessDeadlineExceeded):
            HARNESS.open_control_writer(
                pathlib.Path("/does/not/exist"), process, 300, time.monotonic() - 1
            )

    def test_signal_handler_defers_cleanup_to_outer_finally(self) -> None:
        with mock.patch.object(HARNESS, "cleanup_active_children") as cleanup:
            with self.assertRaises(HARNESS.HarnessInterrupted):
                HARNESS.interruption_handler(HARNESS.signal.SIGTERM, None)
        cleanup.assert_not_called()

    def test_cleanup_only_removes_groups_after_proven_termination(self) -> None:
        first = mock.Mock(pid=11)
        second = mock.Mock(pid=12)
        HARNESS.ACTIVE_CHILDREN.update({11: first, 12: second})
        calls = {11: 0, 12: 0}

        def terminate(process: object) -> None:
            calls[process.pid] += 1
            if process.pid == 11 and calls[11] == 1:
                raise RuntimeError("retry")

        try:
            with mock.patch.object(
                HARNESS, "terminate_process_group", side_effect=terminate
            ):
                HARNESS.cleanup_active_children()
            self.assertEqual(calls, {11: 2, 12: 1})
            self.assertEqual(HARNESS.ACTIVE_CHILDREN, {})
        finally:
            HARNESS.ACTIVE_CHILDREN.clear()

    def test_process_group_cleanup_proves_descendant_exit(self) -> None:
        process = subprocess.Popen(
            [
                sys.executable,
                "-c",
                (
                    "import subprocess,sys,time; "
                    "subprocess.Popen([sys.executable,'-c','import time;time.sleep(60)']); "
                    "time.sleep(60)"
                ),
            ],
            start_new_session=True,
        )
        try:
            HARNESS.terminate_process_group(process)
            self.assertFalse(HARNESS.process_group_exists(process.pid))
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()

    def test_fixture_uses_exact_count_topology_and_park_proofs(self) -> None:
        source = (
            HARNESS.ROOT / "crates/dreamvm-test-support/sources/spawn_idle.erl"
        ).read_text(encoding="ascii")
        executable = "\n".join(
            line for line in source.splitlines() if not line.lstrip().startswith("%%")
        )
        self.assertIn(
            "receive dreamvm_process_density_worker_ready -> ok\n"
            "            after 2000 -> erlang:error(worker_ready_timeout) end",
            executable,
        )
        self.assertNotIn("{dreamvm_process_density_worker_ready, self()}", executable)
        self.assertIn("erlang:process_info(Pid, status)", executable)
        self.assertIn("erlang:system_info(schedulers)", executable)
        self.assertIn("erlang:system_info(schedulers_online)", executable)
        self.assertIn("Parent ! dreamvm_process_density_worker_ready", executable)
        self.assertIn("idle_park().", executable)
        empty_entry = executable.split(
            "run_chunked(Target, ChunkSize, ControlPath, HoldMs)\n", 1
        )[1].split("run_chunked(Target, ChunkSize, ControlPath, HoldMs, Mode)", 1)[0]
        payload_entry = executable.split(
            "run_chunked(Target, ChunkSize, ControlPath, HoldMs, Mode)\n", 1
        )[1].split("chunk_loop(Target, ChunkSize, Spawned", 1)[0]
        for entry in (empty_entry, payload_entry):
            self.assertEqual(entry.count("prim_file:close(Control)"), 1)
            self.assertLess(
                entry.index("Result = case Target"),
                entry.index("prim_file:close(Control)"),
            )

    def test_address_space_cap_never_loosens_a_stricter_inherited_limit(self) -> None:
        infinity = HARNESS.resource.RLIM_INFINITY
        mib = 1024 * 1024
        cases = (
            # (inherited soft, inherited hard, requested KiB, effective bytes)
            (64 * mib, 256 * mib, 128 * 1024, 64 * mib),  # stricter soft wins
            (infinity, 256 * mib, 512 * 1024, 256 * mib),  # hard bounds
            (infinity, infinity, 128 * 1024, 128 * mib),  # nothing inherited
            (512 * mib, 512 * mib, 128 * 1024, 128 * mib),  # request is tighter
        )
        for soft, hard, requested_kib, effective in cases:
            with self.subTest(soft=soft, hard=hard, requested_kib=requested_kib):
                with mock.patch.object(
                    HARNESS.resource,
                    "prlimit",
                    side_effect=[(soft, hard), None],
                ) as prlimit:
                    report = HARNESS.apply_address_space_limit(4242, requested_kib)
                prlimit.assert_called_with(
                    4242, HARNESS.resource.RLIMIT_AS, (effective, effective)
                )
                self.assertEqual(report["effective_kib"], effective // 1024)
                self.assertEqual(report["requested_kib"], requested_kib)
                self.assertEqual(
                    report["inherited_soft_kib"],
                    None if soft == infinity else soft // 1024,
                )



if __name__ == "__main__":
    unittest.main()
