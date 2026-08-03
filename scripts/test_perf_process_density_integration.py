#!/usr/bin/env python3

from __future__ import annotations

import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest


ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts/perf-process-density.py"


class PerfProcessDensityIntegrationTest(unittest.TestCase):
    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux /proc test")
    def test_committed_beam_n10_on_both_runtimes(self) -> None:
        erl = subprocess.run(
            ["mise", "which", "-C", os.fspath(ROOT), "erl"],
            cwd=ROOT,
            text=True,
            capture_output=True,
        )
        self.assertEqual(
            erl.returncode,
            0,
            "pinned Erlang is unavailable; run `mise install`: " + erl.stderr,
        )
        target = pathlib.Path(
            json.loads(
                subprocess.run(
                    ["cargo", "metadata", "--no-deps", "--format-version", "1"],
                    cwd=ROOT,
                    check=True,
                    text=True,
                    capture_output=True,
                ).stdout
            )["target_directory"]
        )
        dream = target / "release/dreamvm"
        self.assertTrue(
            dream.is_file() and os.access(dream, os.X_OK),
            "release dreamvm executable is unavailable; run "
            "`cargo build --release -p dreamvm-cli`",
        )
        with tempfile.TemporaryDirectory() as directory:
            output = pathlib.Path(directory) / "packet.json"
            environment = dict(os.environ)
            environment["ERL_FLAGS"] = "+S 8:8"
            result = subprocess.run(
                [
                    sys.executable,
                    os.fspath(SCRIPT),
                    "--counts",
                    "10",
                    "--repetitions",
                    "1",
                    "--chunk-processes",
                    "4",
                    "--hold-ms",
                    "60000",
                    "--global-timeout-seconds",
                    "30",
                    "--max-memory-psi-some-fraction",
                    "1",
                    "--max-memory-psi-full-fraction",
                    "1",
                    "--output",
                    os.fspath(output),
                ],
                cwd=ROOT,
                env=environment,
                text=True,
                capture_output=True,
                timeout=35,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            packet = json.loads(output.read_text(encoding="utf-8"))
        self.assertEqual(packet["schema"], "dreamvm-process-density-v3")
        self.assertEqual(packet["campaign"]["status"], "complete")
        self.assertEqual(packet["provenance"]["otp"]["pin_status"], "mise-pinned")
        self.assertIn(
            "ERL_FLAGS",
            packet["provenance"]["runtime_environment"]["scrubbed_keys"],
        )
        self.assertEqual(len(packet["pairs"]), 1)
        pair = packet["pairs"][0]
        for runtime in ("dream", "otp"):
            row = pair[runtime]
            self.assertEqual(row["baseline"]["pid"], row["sample"]["pid"])
            self.assertEqual(
                row["sample"]["reported_process_count"]
                - row["baseline"]["reported_process_count"],
                10,
            )
            self.assertEqual(
                row["sample"]["topology"],
                {"schedulers": 1, "schedulers_online": 1},
            )


if __name__ == "__main__":
    unittest.main()
