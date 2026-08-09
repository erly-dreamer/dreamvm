#!/usr/bin/env python3

from __future__ import annotations

import importlib.util
import json
import os
import pathlib
import subprocess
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
        "pid": 123,
        "topology": "in-process",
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


def diagnostic_event(message: str, **fields: object) -> str:
    return json.dumps(
        {
            "target": "dreamvm_code_server::load",
            "fields": {"message": message, **fields},
        }
    )


def ready_native_observation(
    definition: object, **overrides: int
) -> dict[str, object]:
    snapshot = {
        field: 0 for field in HARNESS.READY_NATIVE_DEFINITION_COUNTER_FIELDS
    }
    snapshot.update(overrides)
    return {
        "selector": {
            "raw_beam_sha256": definition.raw_beam_sha256,
            "entry_label": definition.entry_label,
            "role": definition.role,
        },
        "snapshot": snapshot,
        "site_counts_zero": True,
    }


def ready_marker(subject: dict[str, object]) -> str:
    ready_counters = subject["counters"]["ready"]
    fields = {
        "message": HARNESS.READY_BOUNDARY_MESSAGE,
        "schema_version": 1,
        "phase": "ready",
        "pid": subject["pid"],
        "execution": subject["execution"],
        "runtime": subject["runtime"],
        "bundle": subject["bundle"],
        "vm_count": subject["vm_count"],
        "elapsed_us": subject["timings_us"]["boundaries"]["ready"],
        **ready_counters,
    }
    native = subject.get("ready_native_definition")
    if native is not None:
        fields.update(
            {
                "ready_native_raw_beam_sha256": native["selector"][
                    "raw_beam_sha256"
                ],
                "ready_native_entry_label": native["selector"]["entry_label"],
                "ready_native_role": native["selector"]["role"],
                "ready_native_site_counts_zero": native["site_counts_zero"],
                **{
                    f"ready_native_{field}": native["snapshot"][field]
                    for field in HARNESS.READY_NATIVE_DEFINITION_COUNTER_FIELDS
                },
            }
        )
    return json.dumps(
        {
            "target": HARNESS.READY_BOUNDARY_TARGET,
            "fields": fields,
        }
    )


class PerfAotMultivmTest(unittest.TestCase):
    def held_process(self, scenario: object) -> mock.Mock:
        process = mock.Mock()
        process.stdin = mock.Mock()
        process.stdout = mock.Mock()
        process.stdout.readline.return_value = json.dumps(payload(scenario)) + "\n"
        process.pid = 123
        process.returncode = 0
        process.communicate.return_value = ("", "")
        return process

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

    def test_ready_native_definition_parser_is_exact_and_role_bounded(self) -> None:
        digest = "AB" * 32
        entry = HARNESS.ready_native_definition(f"{digest}:17:entry")
        fused = HARNESS.ready_native_definition(f"{'cd' * 32}:23:fused-call")

        self.assertEqual(entry.raw_beam_sha256, digest.lower())
        self.assertEqual(entry.entry_label, 17)
        self.assertEqual(entry.role, "entry")
        self.assertEqual(fused.role, "fused-call")
        for rejected in (
            f"{'00' * 31}:1:entry",
            f"{'gg' * 32}:1:entry",
            f"{'00' * 32}:-1:entry",
            f"{'00' * 32}:4294967296:entry",
            f"{'00' * 32}:1:fused-body",
            f"{'00' * 32}:1",
        ):
            with self.subTest(rejected=rejected), self.assertRaises(Exception):
                HARNESS.ready_native_definition(rejected)

    def test_ready_native_definition_cli_selects_one_in_process_scenario(self) -> None:
        definition = f"{'78' * 32}:41:fused-call"
        args = HARNESS.arguments(
            [
                "--execution-modes",
                "dynamic",
                "--runtime-profiles",
                "otp",
                "--bundle-strategies",
                "clone",
                "--vm-counts",
                "1",
                "--process-topologies",
                "in-process",
                "--ready-native-definition",
                definition,
            ]
        )

        self.assertEqual(
            HARNESS.ready_native_definition_scenario(args),
            HARNESS.Scenario("dynamic", "otp", "clone", 1),
        )
        args.execution_modes = HARNESS.EXECUTIONS
        with self.assertRaisesRegex(ValueError, "exactly one execution mode"):
            HARNESS.ready_native_definition_scenario(args)
        args.execution_modes = ("dynamic",)
        args.process_topologies = ("separate-sequential",)
        with self.assertRaisesRegex(ValueError, "in-process only"):
            HARNESS.ready_native_definition_scenario(args)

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
                "dreamvm-cli = { path = \"cli\" }\n"
                "dreamvm-native-code = { path = \"native-code\" }\n\n"
                "[profile.release]\n",
                encoding="utf-8",
            )
            (eject / "src/main.rs").write_text("fn main() {}\n", encoding="ascii")

            HARNESS.install_measurement_subject(eject)

            cargo = (eject / "Cargo.toml").read_text(encoding="utf-8")
            self.assertIn("dreamvm-native =", cargo)
            self.assertIn('features = ["unsafe-jit", "test-observability"]', cargo)
            self.assertEqual(cargo.count("dreamvm-native-code ="), 1)
            self.assertIn(
                'dreamvm-native-code = { path = "native-code", '
                'features = ["test-observability"] }',
                cargo,
            )
            self.assertLess(cargo.index("dreamvm-native ="), cargo.index("[profile.release]"))
            self.assertEqual(
                (eject / "src/main.rs").read_bytes(), HARNESS.SUBJECT_MAIN.read_bytes()
            )
            with self.assertRaisesRegex(ValueError, "already has measurement"):
                HARNESS.install_measurement_subject(eject)

    def test_empty_catalog_retains_exact_generated_runtime_identity(self) -> None:
        identity = (
            "#[allow(dead_code)]\n"
            "pub(crate) fn runtime_identity() -> dreamvm_native_code::RuntimeIdentity {\n"
            "    exact_runtime_identity()\n"
            "}\n\n"
        )
        generated = (
            "static RETAINED: u8 = 1;\n"
            f"{identity}"
            "#[inline(never)]\n"
            "pub(crate) fn linked_artifacts() -> &'static [u8] { &[RETAINED] }\n"
        ).encode("ascii")

        empty = HARNESS.empty_catalog_source(generated)

        self.assertIn(identity.rstrip(), empty)
        self.assertIn("StaticArtifactRegistration", empty)
        self.assertIn("{\n    &[]\n}", empty)
        self.assertNotIn("RETAINED", empty)

    def test_empty_catalog_rejects_ambiguous_generated_authorities(self) -> None:
        identity = (
            "#[allow(dead_code)]\n"
            "pub(crate) fn runtime_identity() {}\n"
        )
        accessor = (
            "#[inline(never)]\n"
            "pub(crate) fn linked_artifacts() {}\n"
        )
        for source in (
            accessor,
            identity,
            identity + identity + accessor,
            identity + accessor + accessor,
        ):
            with self.subTest(source=source), self.assertRaisesRegex(
                ValueError, "unique"
            ):
                HARNESS.empty_catalog_source(source.encode("ascii"))

    def test_invalid_empty_catalog_keeps_both_generated_inputs(self) -> None:
        identity = (
            "#[allow(dead_code)]\n"
            "pub(crate) fn runtime_identity() {}\n"
        )
        accessor = (
            "static DREAM_AOT_LINKED_ARTIFACTS: &[u8] = &[1];\n"
            "#[inline(never)]\n"
            "pub(crate) fn linked_artifacts() {}\n"
        )
        cases = (
            ("missing", accessor.encode("ascii"), "unique runtime identity"),
            (
                "ambiguous",
                (identity + identity + accessor).encode("ascii"),
                "unique runtime identity",
            ),
            ("non-ascii", (identity + accessor).encode("ascii") + b"\xff", "not ASCII"),
        )

        for name, original_catalog, error in cases:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as directory:
                eject = pathlib.Path(directory)
                artifact_root = eject / ".dreamvm/aot"
                artifact_root.mkdir(parents=True)
                link_plan = artifact_root / "link-plan.txt"
                catalog = artifact_root / "catalog.rs"
                original_plan = (
                    HARNESS.EMPTY_LINK_PLAN + "object\tretained.o\n"
                ).encode("ascii")
                link_plan.write_bytes(original_plan)
                catalog.write_bytes(original_catalog)

                with self.assertRaisesRegex(ValueError, error):
                    with HARNESS.empty_static_artifact_inputs(eject):
                        self.fail("invalid generated catalog entered mutation scope")

                self.assertEqual(link_plan.read_bytes(), original_plan)
                self.assertEqual(catalog.read_bytes(), original_catalog)

    def test_subject_template_keeps_real_per_vm_scheduler_topology(self) -> None:
        source = HARNESS.SUBJECT_MAIN.read_text(encoding="utf-8")

        self.assertIn("Vm::start_blocking", source)
        self.assertIn("SchedulerTopology::single()", source)
        self.assertIn("let mut vms = Vec::with_capacity(args.vm_count);", source)
        self.assertIn("for _ in 0..args.vm_count", source)
        self.assertIn("std::process::exit(0)", source)
        self.assertIn('"--coordinated"', source)
        self.assertIn("const PROTOCOL_STEPS", source)
        self.assertNotIn("dreamvm::Vm", source)

    def test_subject_template_installs_fail_closed_definition_probe_before_vms(self) -> None:
        source = HARNESS.SUBJECT_MAIN.read_text(encoding="utf-8")

        self.assertLess(
            source.index("NativeBoundaryProbe::install"),
            source.index("let mut bundle_build_us"),
        )
        self.assertIn("NativeSourceLocation::BeamInstruction { offset: u64::MAX }", source)
        self.assertIn("impossible native site selector recorded", source)
        self.assertIn('"fused-call" => Ok(Self::FusedCall)', source)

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

    def test_subject_payload_joins_only_the_requested_ready_definition(self) -> None:
        scenario = HARNESS.Scenario("dynamic", "otp", "clone", 1)
        definition = HARNESS.ReadyNativeDefinition("12" * 32, 17, "entry")
        accepted = payload(scenario, "ready")
        accepted["ready_native_definition"] = ready_native_observation(
            definition,
            dynamic_entry_attempts=2,
            native_completions=2,
        )

        self.assertIs(
            HARNESS.validate_subject_payload(
                accepted, scenario, "ready", definition
            ),
            accepted,
        )
        with self.assertRaisesRegex(ValueError, "unrequested"):
            HARNESS.validate_subject_payload(accepted, scenario, "ready")
        with self.assertRaisesRegex(ValueError, "site counts"):
            accepted["ready_native_definition"]["site_counts_zero"] = False
            HARNESS.validate_subject_payload(
                accepted, scenario, "ready", definition
            )
        accepted["ready_native_definition"]["site_counts_zero"] = True
        accepted["ready_native_definition"]["snapshot"][
            "native_resumes"
        ] = -1
        with self.assertRaisesRegex(ValueError, "invalid counts"):
            HARNESS.validate_subject_payload(
                accepted, scenario, "ready", definition
            )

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
                ("clone", "interpreter"),
                ("clone", "aot"),
                ("clone", "dynamic"),
                ("factory", "interpreter"),
                ("factory", "aot"),
                ("factory", "dynamic"),
            ],
        )
        self.assertEqual(
            [(row.bundle, row.execution) for row in even],
            [
                ("factory", "aot"),
                ("factory", "dynamic"),
                ("factory", "interpreter"),
                ("clone", "aot"),
                ("clone", "dynamic"),
                ("clone", "interpreter"),
            ],
        )

    def test_scenario_order_rotates_every_selected_dimension(self) -> None:
        first = HARNESS.scenario_order(
            HARNESS.EXECUTIONS, HARNESS.RUNTIMES, HARNESS.BUNDLES, (1, 8), 1
        )
        second = HARNESS.scenario_order(
            HARNESS.EXECUTIONS, HARNESS.RUNTIMES, HARNESS.BUNDLES, (1, 8), 2
        )

        self.assertEqual(
            (first[0].execution, first[0].runtime, first[0].bundle, first[0].vm_count),
            ("interpreter", "minimal", "clone", 1),
        )
        self.assertEqual(
            (
                second[0].execution,
                second[0].runtime,
                second[0].bundle,
                second[0].vm_count,
            ),
            ("aot", "otp", "factory", 8),
        )

    def test_separate_process_scenarios_have_no_clone_case(self) -> None:
        ordered = HARNESS.scenario_order(
            ("interpreter",),
            ("minimal",),
            HARNESS.BUNDLES,
            (1, 2),
            1,
            HARNESS.PROCESS_TOPOLOGIES,
        )

        separate = [row for row in ordered if row.topology != "in-process"]
        self.assertEqual(len(separate), 4)
        self.assertTrue(all(row.bundle == "factory" for row in separate))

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

    def test_population_resources_sum_pss_faults_and_private_pages(self) -> None:
        first = {
            "minor_faults": 10,
            "major_faults": 1,
            "vm_rss_kb": 100,
            "vm_hwm_kb": 120,
            "rss_kb": 90,
            "pss_kb": 60,
            "shared_clean_kb": 30,
            "shared_dirty_kb": 0,
            "private_clean_kb": 20,
            "private_dirty_kb": 40,
        }
        second = {field: value * 2 for field, value in first.items()}

        population = HARNESS.aggregate_population_resources([first, second])

        self.assertEqual(population["total_minor_faults"], 30)
        self.assertEqual(population["total_major_faults"], 3)
        self.assertEqual(population["sum_pss_kb"], 180)
        self.assertEqual(population["summed_rss_kb"], 270)
        self.assertEqual(population["summed_private_dirty_kb"], 120)
        self.assertIn("diagnostic", " ".join(population))

    def test_minimal_tier_validation_is_per_child(self) -> None:
        scenario = HARNESS.Scenario(
            "aot", "minimal", "factory", 2, "separate-sequential"
        )

        def rows(phase: str, attempts: tuple[int, int]) -> list[dict[str, object]]:
            return [
                {
                    "child_index": child,
                    "counters": counters(
                        static_attempts=value, static_completions=value
                    ),
                }
                for child, value in enumerate(attempts)
            ]

        boundaries = {
            "ready": rows("ready", (0, 0)),
            "first_call": rows("first_call", (1, 1)),
        }
        HARNESS.validate_minimal_child_tiers(scenario, boundaries)
        boundaries["first_call"] = rows("first_call", (2, 0))
        with self.assertRaisesRegex(ValueError, "child 1"):
            HARNESS.validate_minimal_child_tiers(scenario, boundaries)

    def test_sequential_coordinator_preserves_round_major_call_order(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            events = root / "events"
            worker = root / "worker"
            worker.write_text(
                "#!/usr/bin/env python3\n"
                "import argparse,json,os,sys\n"
                "p=argparse.ArgumentParser()\n"
                "p.add_argument('--execution');p.add_argument('--runtime')\n"
                "p.add_argument('--bundle');p.add_argument('--vms')\n"
                "p.add_argument('--through');p.add_argument('--coordinated',action='store_true')\n"
                "p.add_argument('--child-index',type=int);a=p.parse_args()\n"
                "def event(value):\n"
                " fd=os.open(os.environ['DREAM_TEST_EVENTS'],os.O_WRONLY|os.O_CREAT|os.O_APPEND,0o600)\n"
                " os.write(fd,(value+'\\n').encode());os.close(fd)\n"
                "def emit(kind,seq,phase,answer):\n"
                " print(json.dumps({'schema_version':1,'kind':kind,'child_index':a.child_index,"
                "'pid':os.getpid(),'sequence':seq,'phase':phase,'answer':answer,"
                "'elapsed_us':seq,'execution':a.execution,'runtime':a.runtime,'bundle':'factory',"
                "'vm_count':1,'artifacts':{'linked_count':0},'counters':{"
                "'static_attempts':0,'static_completions':0,'dynamic_completions':0,"
                "'cache_insertions':0},'counter_classification':'exact isolated tier assertion'}),flush=True)\n"
                "event(f'ready {a.child_index}');emit('boundary',0,'ready',None)\n"
                "for line in sys.stdin:\n"
                " command=json.loads(line);seq=command['sequence']\n"
                " if command['op']=='release': break\n"
                " event(f'call {seq} {a.child_index}')\n"
                " emit('boundary' if seq in (1,7,8,9) else 'step',seq,command['phase'],6765 if seq==9 else 1)\n",
                encoding="ascii",
            )
            worker.chmod(0o755)
            scenario = HARNESS.Scenario(
                "interpreter", "minimal", "factory", 2, "separate-sequential"
            )
            measured = HARNESS.run_process_population(
                worker,
                scenario,
                "pre-jit",
                5.0,
                {**os.environ, "DREAM_TEST_EVENTS": os.fspath(events)},
            )

            observed = events.read_text(encoding="ascii").splitlines()
            expected = ["ready 0", "ready 1"]
            expected.extend(
                f"call {sequence} {child}"
                for sequence in range(1, 8)
                for child in range(2)
            )
            self.assertEqual(observed, expected)
            self.assertEqual(
                measured["subject"]["timings_us"]["boundaries"].keys(),
                {"ready": 0, "first_call": 0, "pre_jit": 0}.keys(),
            )

    def test_malformed_coordinated_child_is_killed_and_reaped(self) -> None:
        scenario = HARNESS.Scenario(
            "interpreter", "minimal", "factory", 1, "separate-concurrent"
        )
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            pid_path = root / "pid"
            worker = root / "worker"
            worker.write_text(
                "#!/usr/bin/env python3\n"
                "import os,time\n"
                "from pathlib import Path\n"
                "Path(os.environ['DREAM_TEST_PID']).write_text(str(os.getpid()))\n"
                "print('not json',flush=True)\n"
                "time.sleep(30)\n",
                encoding="ascii",
            )
            worker.chmod(0o755)
            with self.assertRaisesRegex(ValueError, "malformed JSON"):
                HARNESS.run_process_population(
                    worker,
                    scenario,
                    "ready",
                    5.0,
                    {**os.environ, "DREAM_TEST_PID": os.fspath(pid_path)},
                )
            pid = int(pid_path.read_text(encoding="ascii"))
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)

    def test_timed_out_coordinated_child_is_killed_and_reaped(self) -> None:
        scenario = HARNESS.Scenario(
            "interpreter", "minimal", "factory", 1, "separate-sequential"
        )
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            pid_path = root / "pid"
            worker = root / "worker"
            worker.write_text(
                "#!/usr/bin/env python3\n"
                "import argparse,json,os,time\n"
                "from pathlib import Path\n"
                "p=argparse.ArgumentParser(add_help=False)\n"
                "p.add_argument('--child-index',type=int);a,_=p.parse_known_args()\n"
                "Path(os.environ['DREAM_TEST_PID']).write_text(str(os.getpid()))\n"
                "print(json.dumps({'schema_version':1,'kind':'boundary','child_index':a.child_index,"
                "'pid':os.getpid(),'sequence':0,'phase':'ready','answer':None,'elapsed_us':0,"
                "'execution':'interpreter','runtime':'minimal','bundle':'factory','vm_count':1,"
                "'artifacts':{'linked_count':0},'counters':{'static_attempts':0,"
                "'static_completions':0,'dynamic_completions':0,'cache_insertions':0},"
                "'counter_classification':'exact isolated tier assertion'}),flush=True)\n"
                "time.sleep(30)\n",
                encoding="ascii",
            )
            worker.chmod(0o755)
            with self.assertRaisesRegex(ValueError, "timed out"):
                HARNESS.run_process_population(
                    worker,
                    scenario,
                    "first-call",
                    0.1,
                    {**os.environ, "DREAM_TEST_PID": os.fspath(pid_path)},
                )
            pid = int(pid_path.read_text(encoding="ascii"))
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)

    def test_held_subject_failures_always_kill_and_reap(self) -> None:
        scenario = HARNESS.Scenario("interpreter", "minimal", "clone", 1)
        failures = (
            ("boundary timeout", None, None, None),
            ("decode", "not json\n", None, None),
            ("procfs", None, ValueError("procfs failed"), None),
            ("stdin write", None, None, "write"),
            ("stdin flush", None, None, "flush"),
            ("communicate timeout", None, None, "communicate"),
        )
        for name, line, procfs_error, failure_point in failures:
            with self.subTest(name=name):
                process = self.held_process(scenario)
                if line is not None:
                    process.stdout.readline.return_value = line
                if failure_point == "write":
                    process.stdin.write.side_effect = OSError("write failed")
                elif failure_point == "flush":
                    process.stdin.flush.side_effect = OSError("flush failed")
                elif failure_point == "communicate":
                    process.communicate.side_effect = subprocess.TimeoutExpired(
                        ["subject"], 1.0
                    )
                ready = [] if name == "boundary timeout" else [process.stdout]
                resources = (
                    mock.Mock(side_effect=procfs_error)
                    if procfs_error is not None
                    else mock.Mock(return_value={})
                )
                with (
                    mock.patch.object(HARNESS.subprocess, "Popen", return_value=process),
                    mock.patch.object(HARNESS.select, "select", return_value=(ready, [], [])),
                    mock.patch.object(HARNESS, "proc_resources", resources),
                    self.assertRaises((OSError, subprocess.TimeoutExpired, ValueError)),
                ):
                    HARNESS.run_subject(
                        {mode: pathlib.Path("/subject") for mode in HARNESS.EXECUTIONS},
                        scenario,
                        "warm-call",
                        1.0,
                        {},
                        hold=True,
                    )
                process.kill.assert_called_once_with()
                process.wait.assert_called_once_with()

    def test_malformed_held_subprocess_is_not_left_alive(self) -> None:
        scenario = HARNESS.Scenario("interpreter", "minimal", "clone", 1)
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            pid_path = root / "pid"
            subject = root / "subject"
            subject.write_text(
                "#!/usr/bin/env python3\n"
                "import os\n"
                "import time\n"
                "from pathlib import Path\n"
                "Path(os.environ['DREAM_TEST_PID']).write_text(str(os.getpid()))\n"
                "print('not json', flush=True)\n"
                "time.sleep(30)\n",
                encoding="ascii",
            )
            subject.chmod(0o755)
            env = {**os.environ, "DREAM_TEST_PID": os.fspath(pid_path)}

            with self.assertRaisesRegex(ValueError, "malformed JSON"):
                HARNESS.run_subject(
                    {mode: subject for mode in HARNESS.EXECUTIONS},
                    scenario,
                    "warm-call",
                    5.0,
                    env,
                    hold=True,
                )

            pid = int(pid_path.read_text(encoding="ascii"))
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)

    def test_generated_archive_provenance_is_exact_and_profile_scoped(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            fixture = root / "rec_mutual.beam"
            application = root / ".dreamvm/applications/aot_probe-1.0.0.zip"
            runtime = root / ".dreamvm/runtime/otp.zip"
            fixture.write_bytes(b"fixture")
            application.parent.mkdir(parents=True)
            runtime.parent.mkdir(parents=True)
            application.write_bytes(b"application archive")
            runtime.write_bytes(b"runtime archive")

            with mock.patch.object(HARNESS, "FIXTURE", fixture):
                provenance = HARNESS.generated_archive_provenance(root)

            self.assertEqual(provenance["fixture"]["bytes"], len(b"fixture"))
            self.assertEqual(
                provenance["application"]["identity"],
                {"name": "aot_probe", "version": "1.0.0"},
            )
            self.assertEqual(
                provenance["application"]["archive"]["sha256"],
                HARNESS.sha256_file(application),
            )
            self.assertIsNone(
                provenance["runtime_by_profile"]["minimal"]["archive"]
            )
            self.assertEqual(
                provenance["runtime_by_profile"]["otp"]["archive"]["sha256"],
                HARNESS.sha256_file(runtime),
            )

    def test_reuse_binding_rejects_any_stale_identity(self) -> None:
        retained = {
            "source": {"revision": "old", "dirty": False},
            "subjects": {"aot": {"sha256": "abc"}},
        }
        current = {
            "source": {"revision": "new", "dirty": False},
            "subjects": {"aot": {"sha256": "abc"}},
        }

        with self.assertRaisesRegex(ValueError, "does not match"):
            HARNESS.require_exact_binding(retained, current, "subject provenance")
        HARNESS.require_exact_binding(current, dict(current), "subject provenance")

    def test_loader_population_and_digest_mismatch_is_a_hard_gate(self) -> None:
        diagnostics = {
            field: {"identity": "same"} for field in HARNESS.LOADER_MATCH_FIELDS
        }
        rows = [
            {
                "match_key": "minimal/clone/vms-1",
                "execution": execution,
                "diagnostics": dict(diagnostics),
            }
            for execution in HARNESS.EXECUTIONS
        ]

        gate = HARNESS.validate_matched_loader_runs(rows, HARNESS.EXECUTIONS)
        self.assertEqual(gate["classification"], "hard matched-scenario gate")
        rows[1]["diagnostics"] = {
            **diagnostics,
            "module_population_sha256": {"identity": "different"},
        }
        with self.assertRaisesRegex(ValueError, "population or digest mismatch"):
            HARNESS.validate_matched_loader_runs(rows, HARNESS.EXECUTIONS)

    def test_ready_loader_capture_retains_the_same_subject_snapshot(self) -> None:
        scenario = HARNESS.Scenario("aot", "otp", "clone", 1)
        subject = payload(scenario, "ready")
        subject["counters"]["ready"] = counters(
            dynamic_completions=636, cache_insertions=9
        )
        transcript = "\n".join(
            [
                diagnostic_event(
                    "embedded module read",
                    module="kernel",
                    entry="kernel/ebin/kernel.beam",
                    compression="stored",
                    compressed_bytes=100,
                    uncompressed_bytes=100,
                    entry_read_us=1,
                ),
                diagnostic_event(
                    "module resolved",
                    module="kernel",
                    source="embedded_archive",
                    bytes=100,
                    resolve_us=2,
                ),
                diagnostic_event(
                    "load", module="kernel", bytes=100, parse_us=3, lower_us=4
                ),
                diagnostic_event(
                    "module prepared",
                    module="kernel",
                    bytes=100,
                    prepare_us=7,
                    admission="not_considered",
                ),
                diagnostic_event(
                    "module generation published",
                    module="kernel",
                    outcome="loaded",
                    publish_us=1,
                ),
                ready_marker(subject),
            ]
        ) + "\n"

        with tempfile.TemporaryDirectory() as directory:
            log_path = pathlib.Path(directory) / "ready.jsonl"

            def run_subject(*args: object, **kwargs: object) -> dict[str, object]:
                self.assertEqual(args[2], "ready")
                self.assertTrue(kwargs["hold"])
                self.assertEqual(kwargs["log_path"], log_path)
                log_path.write_text(transcript, encoding="utf-8")
                return {"wall_ms": 10.0, "subject": subject, "resources": {"rss_kb": 1}}

            with mock.patch.object(HARNESS, "run_subject", side_effect=run_subject):
                capture = HARNESS.capture_ready_loader_resource(
                    {mode: pathlib.Path(f"/{mode}") for mode in HARNESS.EXECUTIONS},
                    scenario,
                    30.0,
                    {},
                    log_path,
                )

        self.assertIs(capture["subject"], subject)
        self.assertEqual(capture["boundary"]["pid"], subject["pid"])
        self.assertEqual(
            capture["boundary"]["counters"], subject["counters"]["ready"]
        )
        self.assertEqual(capture["diagnostics"]["unique_modules"], 1)

    def test_ready_loader_capture_joins_exact_definition_snapshot(self) -> None:
        scenario = HARNESS.Scenario("dynamic", "otp", "clone", 1)
        definition = HARNESS.ReadyNativeDefinition("34" * 32, 23, "fused-call")
        subject = payload(scenario, "ready")
        subject["ready_native_definition"] = ready_native_observation(
            definition,
            dynamic_entry_attempts=4,
            native_completions=3,
            native_deoptimizations=1,
        )
        transcript = ready_marker(subject) + "\n"

        with tempfile.TemporaryDirectory() as directory:
            log_path = pathlib.Path(directory) / "ready.jsonl"

            def run_subject(*args: object, **kwargs: object) -> dict[str, object]:
                self.assertEqual(kwargs["ready_native_definition"], definition)
                log_path.write_text(transcript, encoding="utf-8")
                return {"wall_ms": 10.0, "subject": subject, "resources": {}}

            with mock.patch.object(HARNESS, "run_subject", side_effect=run_subject):
                capture = HARNESS.capture_ready_loader_resource(
                    {mode: pathlib.Path(f"/{mode}") for mode in HARNESS.EXECUTIONS},
                    scenario,
                    30.0,
                    {},
                    log_path,
                    definition,
                )

        self.assertEqual(
            capture["boundary"]["ready_native_definition"],
            subject["ready_native_definition"],
        )

    def test_ready_loader_capture_rejects_later_rec_mutual_work(self) -> None:
        scenario = HARNESS.Scenario("dynamic", "minimal", "clone", 1)
        subject = payload(scenario, "ready")
        transcript = "\n".join(
            [
                ready_marker(subject),
                diagnostic_event(
                    "module resolved",
                    module="rec_mutual",
                    source="embedded_archive",
                    bytes=1952,
                    resolve_us=1,
                ),
            ]
        )

        with self.assertRaisesRegex(ValueError, "after the ready boundary marker"):
            HARNESS.validate_ready_loader_capture(transcript, scenario, subject)

    def test_minimal_ready_loader_capture_has_an_empty_population(self) -> None:
        scenario = HARNESS.Scenario("interpreter", "minimal", "clone", 1)
        subject = payload(scenario, "ready")
        transcript = ready_marker(subject) + "\n"

        HARNESS.validate_ready_loader_capture(transcript, scenario, subject)
        diagnostics = HARNESS.parse_ready_loader_diagnostics(transcript)

        self.assertEqual(diagnostics["resolved_modules"], 0)
        self.assertEqual(diagnostics["prepared_modules"], 0)
        self.assertEqual(diagnostics["published_generations"], 0)
        self.assertEqual(
            diagnostics["_module_populations"],
            {"resolved": [], "prepared": [], "published": []},
        )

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

    def test_subject_command_adds_definition_selector_only_at_ready(self) -> None:
        executables = {
            mode: pathlib.Path("/fallback") for mode in HARNESS.EXECUTIONS
        }
        scenario = HARNESS.Scenario("dynamic", "otp", "clone", 1)
        definition = HARNESS.ReadyNativeDefinition("56" * 32, 31, "fused-call")

        command = HARNESS.subject_command(
            executables,
            scenario,
            "ready",
            hold=True,
            ready_native_definition=definition,
        )

        self.assertEqual(command[-6:], definition.subject_arguments())
        self.assertIn("--hold", command)
        with self.assertRaisesRegex(ValueError, "requires --through ready"):
            HARNESS.subject_command(
                executables,
                scenario,
                "warm-call",
                ready_native_definition=definition,
            )

    def test_perf_launches_coordinator_before_it_forks_children(self) -> None:
        scenario = HARNESS.Scenario(
            "aot", "minimal", "factory", 8, "separate-concurrent"
        )
        coordinator = HARNESS.coordinator_command(
            pathlib.Path("/aot"), scenario, "jit-trigger", 30.0
        )
        perf = HARNESS.perf_stat_command(coordinator, 7, pathlib.Path("/result.csv"))

        separator = perf.index("--")
        self.assertEqual(perf[separator + 1], HARNESS.sys.executable)
        self.assertEqual(perf[separator + 3], "__coordinate")
        self.assertIn("separate-concurrent", perf[separator + 1 :])
        self.assertNotIn("--no-inherit", perf)


if __name__ == "__main__":
    unittest.main()
