#!/usr/bin/env python3

from __future__ import annotations

import importlib.util
import pathlib
import tempfile
import unittest
from unittest import mock


SCRIPT = pathlib.Path(__file__).with_name("perf-aot-generated.py")
SPEC = importlib.util.spec_from_file_location("perf_aot_generated", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
HARNESS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(HARNESS)


class PerfAotGeneratedTest(unittest.TestCase):
    def test_summarize_retains_samples_and_robust_spread(self) -> None:
        summary = HARNESS.summarize([10, 11, 12, 40, 9])

        self.assertEqual(summary["samples"], [10, 11, 12, 40, 9])
        self.assertEqual(summary["median"], 11)
        self.assertEqual(summary["mad"], 1)
        self.assertEqual(summary["minimum"], 9)
        self.assertEqual(summary["maximum"], 40)

    def test_perf_parser_sums_matching_pmu_rows(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            report = pathlib.Path(directory) / "perf.csv"
            report.write_text(
                "# started on now\n"
                "100.5,,cpu_core/instructions/u,0.02%,1,100.00,,\n"
                "20.5,,cpu_atom/instructions/u,0.03%,1,100.00,,\n"
                "<not counted>,,instructions:u,,,,,\n",
                encoding="utf-8",
            )

            parsed = HARNESS.parse_perf_stat(report)

        self.assertEqual(parsed["count"], 121)
        self.assertEqual(parsed["relative_stddev_percent"], 0.03)
        self.assertEqual(parsed["event_runtime_percent"], 100.0)

    def test_fixture_uses_real_beam_and_explicit_application(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            manifest, fixtures = HARNESS.prepare_fixture(root)

            self.assertEqual(set(fixtures), {"float_arith", "rec_mutual", "subsys_binparse"})
            for workload in HARNESS.WORKLOADS:
                self.assertEqual(
                    fixtures[workload.fixture_name].read_bytes(),
                    workload.fixture.read_bytes(),
                )
            self.assertIn('profile = "otp"', manifest.read_text(encoding="ascii"))
            self.assertIn(
                'path = "_build/prod/lib/aot_probe"',
                manifest.read_text(encoding="ascii"),
            )
            app = (
                next(iter(fixtures.values()))
                .with_name("aot_probe.app")
                .read_text(encoding="ascii")
            )
            self.assertIn("{modules, [float_arith, rec_mutual, subsys_binparse]}", app)

    def test_generated_and_otp_commands_keep_matched_workload(self) -> None:
        workload = HARNESS.WORKLOADS[0]
        generated = HARNESS.generated_run_command(
            pathlib.Path("/subject"),
            pathlib.Path("/fixture.beam"),
            workload,
            workload.arguments,
        )
        otp = HARNESS.otp_run_command(
            pathlib.Path("/otp/bin/erl"),
            pathlib.Path("/fixtures"),
            workload,
            workload.arguments,
        )

        self.assertEqual(generated[-2:], [workload.mfa, "40"])
        self.assertIn("rec_mutual:mf(40)", otp[-1])
        self.assertEqual(otp[1:6], ["+S", "1:1", "+sbwt", "none", "-noshell"])

    def test_workloads_cover_retained_and_typed_fallback_execution(self) -> None:
        executions = {workload.execution for workload in HARNESS.WORKLOADS}

        self.assertEqual(executions, {"retained-static", "typed-bytecode-fallback"})
        fallback = next(
            workload
            for workload in HARNESS.WORKLOADS
            if workload.execution == "typed-bytecode-fallback"
        )
        self.assertEqual(fallback.mfa, "float_arith:fadd_repeat/1")
        self.assertIn("static-catalog certification", fallback.classification_evidence)

    def test_detached_runtime_env_removes_all_generated_selectors(self) -> None:
        inherited = {
            "PATH": "/bin",
            **{name: f"host-{name}" for name in HARNESS.GENERATED_RUNTIME_ENV_VARS},
        }

        detached = HARNESS.detached_runtime_env(inherited)

        self.assertEqual(detached, {"PATH": "/bin"})
        self.assertEqual(
            set(inherited).intersection(HARNESS.GENERATED_RUNTIME_ENV_VARS),
            set(HARNESS.GENERATED_RUNTIME_ENV_VARS),
        )

    def test_checked_answer_forwards_generated_environment(self) -> None:
        completed = mock.Mock(stdout="102334155\n")
        generated_env = {"PATH": "/bin"}
        with mock.patch.object(HARNESS, "run", return_value=completed) as run_command:
            answer = HARNESS.checked_answer(["/generated", "run"], env=generated_env)

        self.assertEqual(answer, "102334155")
        run_command.assert_called_once_with(
            ["/generated", "run"], env=generated_env, capture=True
        )

    def test_empty_static_inputs_restore_after_failure(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            artifact_root = pathlib.Path(directory) / ".dreamvm/aot"
            artifact_root.mkdir(parents=True)
            link_plan = artifact_root / "link-plan.txt"
            catalog = artifact_root / "catalog.rs"
            original_plan = HARNESS.EMPTY_LINK_PLAN + "object\tobjects/deadbeef.o\n"
            original_catalog = "static DREAM_AOT_LINKED_ARTIFACTS: &[u8] = &[1];\n"
            link_plan.write_text(original_plan, encoding="ascii")
            catalog.write_text(original_catalog, encoding="ascii")

            with self.assertRaisesRegex(RuntimeError, "stop"):
                with HARNESS.empty_static_artifact_inputs(pathlib.Path(directory)):
                    self.assertEqual(
                        link_plan.read_text(encoding="ascii"),
                        HARNESS.EMPTY_LINK_PLAN,
                    )
                    self.assertEqual(
                        catalog.read_text(encoding="ascii"),
                        HARNESS.EMPTY_CATALOG,
                    )
                    raise RuntimeError("stop")

            self.assertEqual(link_plan.read_text(encoding="ascii"), original_plan)
            self.assertEqual(catalog.read_text(encoding="ascii"), original_catalog)

    def test_empty_static_inputs_require_retained_artifacts(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            artifact_root = pathlib.Path(directory) / ".dreamvm/aot"
            artifact_root.mkdir(parents=True)
            (artifact_root / "link-plan.txt").write_text(
                HARNESS.EMPTY_LINK_PLAN, encoding="ascii"
            )
            (artifact_root / "catalog.rs").write_text(
                HARNESS.EMPTY_CATALOG, encoding="ascii"
            )

            with self.assertRaisesRegex(ValueError, "no retained object"):
                with HARNESS.empty_static_artifact_inputs(pathlib.Path(directory)):
                    self.fail("empty generated inputs must be rejected")

    def test_resource_summary_keeps_each_boundary(self) -> None:
        rows = [
            {
                "ready_ms": 10.0,
                "minor_faults": 20,
                "major_faults": 0,
                "rss_at_ready_kb": 30,
                "max_rss_at_ready_kb": 40,
            },
            {
                "ready_ms": 12.0,
                "minor_faults": 24,
                "major_faults": 2,
                "rss_at_ready_kb": 34,
                "max_rss_at_ready_kb": 44,
            },
        ]

        summary = HARNESS.resource_summary(rows)

        self.assertEqual(summary["ready_ms"]["median"], 11.0)
        self.assertEqual(summary["minor_faults"]["median"], 22.0)
        self.assertEqual(summary["major_faults"]["maximum"], 2)
        self.assertEqual(summary["rss_at_ready_kb"]["median"], 32.0)
        self.assertEqual(summary["max_rss_at_ready_kb"]["median"], 42.0)

    def test_perf_forwards_generated_environment(self) -> None:
        generated_env = {"PATH": "/bin"}
        completed = mock.Mock(returncode=0)
        parsed = {
            "count": 123,
            "relative_stddev_percent": 0.0,
            "event_runtime_percent": 100.0,
        }
        with (
            tempfile.TemporaryDirectory() as directory,
            mock.patch.object(
                HARNESS.subprocess, "run", return_value=completed
            ) as run_command,
            mock.patch.object(HARNESS, "parse_perf_stat", return_value=parsed),
        ):
            output = pathlib.Path(directory) / "perf.csv"
            measured = HARNESS.perf_instructions(
                ["/generated", "run"],
                3,
                output,
                env=generated_env,
            )

        self.assertEqual(measured, parsed)
        self.assertIs(run_command.call_args.kwargs["env"], generated_env)

    def test_work_root_requires_owned_target_child(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target = root / "target"
            ownership_root = target / "perf-aot-generated"
            accepted = ownership_root / "work"

            self.assertEqual(
                HARNESS.owned_work_root(accepted, target),
                accepted.resolve(),
            )
            for rejected in (root, target, ownership_root):
                with self.subTest(rejected=rejected):
                    with self.assertRaises(ValueError):
                        HARNESS.owned_work_root(rejected, target)

    def test_work_root_rejects_symlink_escape(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target = root / "target"
            ownership_root = target / "perf-aot-generated"
            outside = root / "outside"
            ownership_root.mkdir(parents=True)
            outside.mkdir()
            (ownership_root / "escape").symlink_to(outside, target_is_directory=True)

            with self.assertRaises(ValueError):
                HARNESS.owned_work_root(ownership_root / "escape", target)

    def test_reset_rejects_outside_path_before_deletion(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target = root / "target"
            outside = root / "outside"
            outside.mkdir()
            with mock.patch.object(HARNESS.shutil, "rmtree") as remove:
                with self.assertRaises(ValueError):
                    HARNESS.reset_owned_work_root(outside, target)

            remove.assert_not_called()
            self.assertTrue(outside.is_dir())

    def test_reset_removes_only_validated_owned_child(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target = root / "target"
            ownership_root = target / "perf-aot-generated"
            work = ownership_root / "work"
            sibling = ownership_root / "retained-report.json"
            work.mkdir(parents=True)
            (work / "scratch").write_text("remove", encoding="ascii")
            sibling.write_text("retain", encoding="ascii")

            reset = HARNESS.reset_owned_work_root(work, target)

            self.assertEqual(reset, work.resolve())
            self.assertFalse(work.exists())
            self.assertEqual(sibling.read_text(encoding="ascii"), "retain")

    def test_proc_parser_reads_faults_and_ready_rss(self) -> None:
        stat = "42 (generated dreamvm) R 1 2 3 4 5 6 700 8 9 10 11 12 13 14"
        status = "Name:\tdreamvm\nVmHWM:\t125000 kB\nVmRSS:\t124000 kB\n"

        parsed = HARNESS.parse_proc_startup_resources(stat, status)

        self.assertEqual(parsed["minor_faults"], 700)
        self.assertEqual(parsed["major_faults"], 9)
        self.assertEqual(parsed["rss_at_ready_kb"], 124000)
        self.assertEqual(parsed["max_rss_at_ready_kb"], 125000)


if __name__ == "__main__":
    unittest.main()
