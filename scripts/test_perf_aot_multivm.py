#!/usr/bin/env python3

from __future__ import annotations

import importlib.util
import pathlib
import tempfile
import unittest
from unittest import mock


SCRIPT = pathlib.Path(__file__).with_name("perf-aot-multivm.py")
SPEC = importlib.util.spec_from_file_location("perf_aot_multivm", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
HARNESS = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(HARNESS)


def counters(**overrides: int) -> dict[str, int]:
    values = {field: 0 for field in HARNESS.COUNTER_FIELDS}
    values.update(overrides)
    return values


def payload(
    scenario: object,
    through: str = "warm-call",
    *,
    linked_count: int | None = None,
) -> dict[str, object]:
    terminal = HARNESS.PHASES.index(through)
    phases = [phase.replace("-", "_") for phase in HARNESS.PHASES[: terminal + 1]]
    if linked_count is None:
        linked_count = 1 if scenario.execution == "aot" else 0
    return {
        "schema_version": 1,
        "execution": scenario.execution,
        "runtime": scenario.runtime,
        "bundle": scenario.bundle,
        "vm_count": scenario.vm_count,
        "through": through.replace("-", "_"),
        "artifacts": {"linked_count": linked_count},
        "timings_us": {
            "boundaries": {phase: (index + 1) * 10 for index, phase in enumerate(phases)}
        },
        "counters": {phase: counters() for phase in phases},
        "counter_classification": (
            "exact isolated tier assertion"
            if scenario.runtime == "minimal"
            else "observational; OTP boot and background work may contribute"
        ),
    }


class PerfAotMultivmTest(unittest.TestCase):
    def test_summarize_retains_samples_and_robust_spread(self) -> None:
        summary = HARNESS.summarize([10, 11, 12, 40, 9])

        self.assertEqual(summary["samples"], [10, 11, 12, 40, 9])
        self.assertEqual(summary["median"], 11)
        self.assertEqual(summary["mad"], 1)
        self.assertEqual(summary["minimum"], 9)
        self.assertEqual(summary["maximum"], 40)

    def test_csv_selectors_deduplicate_and_reject_unknown_values(self) -> None:
        self.assertEqual(
            HARNESS.csv_choices("aot,dynamic,aot", HARNESS.EXECUTIONS),
            ("aot", "dynamic"),
        )
        self.assertEqual(HARNESS.csv_positive_integers("1,8,1,20"), (1, 8, 20))
        with self.assertRaises(Exception):
            HARNESS.csv_choices("aot,guess", HARNESS.EXECUTIONS)
        with self.assertRaises(Exception):
            HARNESS.csv_positive_integers("1,0")

    def test_fixture_uses_only_the_committed_rec_mutual_module(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            manifest = HARNESS.prepare_fixture(root)
            ebin = root / "input/_build/prod/lib/aot_probe/ebin"

            self.assertEqual((ebin / "rec_mutual.beam").read_bytes(), HARNESS.FIXTURE.read_bytes())
            self.assertEqual(
                sorted(path.name for path in ebin.iterdir()),
                ["aot_probe.app", "rec_mutual.beam"],
            )
            app = (ebin / "aot_probe.app").read_text(encoding="ascii")
            self.assertIn("{modules, [rec_mutual]}", app)
            self.assertIn('profile = "otp"', manifest.read_text(encoding="ascii"))

    def test_measurement_subject_adds_only_direct_dependencies_and_main(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            eject = pathlib.Path(directory)
            (eject / "src").mkdir()
            (eject / "Cargo.toml").write_text(
                "[package]\nname = \"probe\"\n\n[dependencies]\n"
                "dreamvm-cli = { path = \"cli\" }\n\n[profile.release]\n",
                encoding="utf-8",
            )
            (eject / "src/main.rs").write_text("fn main() {}\n", encoding="ascii")

            HARNESS.install_measurement_subject(eject)

            cargo = (eject / "Cargo.toml").read_text(encoding="utf-8")
            self.assertIn("dreamvm-native =", cargo)
            self.assertIn('features = ["unsafe-jit", "test-observability"]', cargo)
            self.assertLess(cargo.index("dreamvm-native ="), cargo.index("[profile.release]"))
            self.assertEqual(
                (eject / "src/main.rs").read_bytes(), HARNESS.SUBJECT_MAIN.read_bytes()
            )
            with self.assertRaisesRegex(ValueError, "already has measurement"):
                HARNESS.install_measurement_subject(eject)

    def test_subject_template_keeps_real_per_vm_scheduler_topology(self) -> None:
        source = HARNESS.SUBJECT_MAIN.read_text(encoding="utf-8")

        self.assertIn("Vm::start_blocking", source)
        self.assertIn("SchedulerTopology::single()", source)
        self.assertIn("let mut vms = Vec::with_capacity(args.vm_count);", source)
        self.assertIn("for _ in 0..args.vm_count", source)
        self.assertIn("std::process::exit(0)", source)
        self.assertNotIn("dreamvm::Vm", source)

    def test_subject_template_separates_minimal_and_otp_counter_contracts(self) -> None:
        source = HARNESS.SUBJECT_MAIN.read_text(encoding="utf-8")

        self.assertIn("if args.runtime != Runtime::Minimal", source)
        self.assertIn("exact isolated tier assertion", source)
        self.assertIn("observational; OTP boot and background work may contribute", source)
        self.assertIn("dynamic execution compiled before the eighth call", source)
        self.assertIn("retained execution populated the dynamic cache", source)

    def test_subject_payload_requires_exact_scenario_and_catalog(self) -> None:
        scenario = HARNESS.Scenario("aot", "minimal", "clone", 1)
        accepted = payload(scenario)

        self.assertIs(
            HARNESS.validate_subject_payload(accepted, scenario, "warm-call"),
            accepted,
        )
        with self.assertRaisesRegex(ValueError, "empty linked catalog"):
            HARNESS.validate_subject_payload(
                payload(scenario, linked_count=0), scenario, "warm-call"
            )
        accepted["counter_classification"] = "observational"
        with self.assertRaisesRegex(ValueError, "classification"):
            HARNESS.validate_subject_payload(accepted, scenario, "warm-call")

    def test_subject_payload_omits_boundaries_after_terminal_phase(self) -> None:
        scenario = HARNESS.Scenario("dynamic", "minimal", "factory", 8)
        accepted = payload(scenario, "pre-jit")

        HARNESS.validate_subject_payload(accepted, scenario, "pre-jit")
        accepted["timings_us"]["boundaries"]["jit_trigger"] = 40
        with self.assertRaisesRegex(ValueError, "population"):
            HARNESS.validate_subject_payload(accepted, scenario, "pre-jit")

    def test_scenario_order_alternates_native_and_bundle_order(self) -> None:
        odd = HARNESS.scenario_order(
            HARNESS.EXECUTIONS, ("minimal",), HARNESS.BUNDLES, (1,), 1
        )
        even = HARNESS.scenario_order(
            HARNESS.EXECUTIONS, ("minimal",), HARNESS.BUNDLES, (1,), 2
        )

        self.assertEqual(
            [(row.bundle, row.execution) for row in odd],
            [
                ("clone", "aot"),
                ("clone", "dynamic"),
                ("clone", "interpreter"),
                ("factory", "aot"),
                ("factory", "dynamic"),
                ("factory", "interpreter"),
            ],
        )
        self.assertEqual(
            [(row.bundle, row.execution) for row in even],
            [
                ("factory", "dynamic"),
                ("factory", "aot"),
                ("factory", "interpreter"),
                ("clone", "dynamic"),
                ("clone", "aot"),
                ("clone", "interpreter"),
            ],
        )

    def test_work_root_requires_owned_target_child(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target = root / "target"
            ownership = target / "perf-aot-multivm"
            accepted = ownership / "work"

            self.assertEqual(HARNESS.owned_work_root(accepted, target), accepted.resolve())
            for rejected in (root, target, ownership):
                with self.subTest(rejected=rejected):
                    with self.assertRaises(ValueError):
                        HARNESS.owned_work_root(rejected, target)

    def test_work_root_rejects_symlink_escape_before_deletion(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target = root / "target"
            ownership = target / "perf-aot-multivm"
            outside = root / "outside"
            ownership.mkdir(parents=True)
            outside.mkdir()
            (ownership / "escape").symlink_to(outside, target_is_directory=True)

            with mock.patch.object(HARNESS.shutil, "rmtree") as remove:
                with self.assertRaises(ValueError):
                    HARNESS.reset_owned_work_root(ownership / "escape", target)
            remove.assert_not_called()
            self.assertTrue(outside.is_dir())

    def test_reset_removes_only_validated_owned_child(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target = root / "target"
            ownership = target / "perf-aot-multivm"
            work = ownership / "work"
            sibling = ownership / "report.json"
            work.mkdir(parents=True)
            (work / "scratch").write_text("remove", encoding="ascii")
            sibling.write_text("retain", encoding="ascii")

            reset = HARNESS.reset_owned_work_root(work, target)

            self.assertEqual(reset, work.resolve())
            self.assertFalse(work.exists())
            self.assertEqual(sibling.read_text(encoding="ascii"), "retain")

    def test_proc_parser_keeps_faults_and_memory_sharing_fields(self) -> None:
        stat = "42 (aot probe) R 1 2 3 4 5 6 700 8 9 10 11 12 13 14"
        status = "Name:\tdreamvm\nVmHWM:\t125000 kB\nVmRSS:\t124000 kB\n"
        smaps = (
            "Rss: 123000 kB\nPss: 100000 kB\nShared_Clean: 20000 kB\n"
            "Shared_Dirty: 1000 kB\nPrivate_Clean: 30000 kB\n"
            "Private_Dirty: 72000 kB\n"
        )

        parsed = HARNESS.parse_proc_resources(stat, status, smaps)

        self.assertEqual(parsed["minor_faults"], 700)
        self.assertEqual(parsed["major_faults"], 9)
        self.assertEqual(parsed["pss_kb"], 100000)
        self.assertEqual(parsed["shared_clean_kb"], 20000)
        self.assertEqual(parsed["private_dirty_kb"], 72000)

    def test_decode_rejects_non_json_subject_output(self) -> None:
        scenario = HARNESS.Scenario("interpreter", "otp", "clone", 1)
        with self.assertRaisesRegex(ValueError, "malformed JSON"):
            HARNESS.decode_subject_line("not json", scenario, "ready")

    def test_subject_command_selects_matched_executable_and_hold(self) -> None:
        executables = {
            "aot": pathlib.Path("/aot"),
            "dynamic": pathlib.Path("/fallback"),
            "interpreter": pathlib.Path("/fallback"),
        }
        scenario = HARNESS.Scenario("dynamic", "minimal", "factory", 20)

        command = HARNESS.subject_command(
            executables, scenario, "jit-trigger", hold=True
        )

        self.assertEqual(command[0], "/fallback")
        self.assertEqual(command[-1], "--hold")
        self.assertIn("20", command)
        self.assertIn("jit-trigger", command)


if __name__ == "__main__":
    unittest.main()
