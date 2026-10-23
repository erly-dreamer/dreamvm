"""Exercise output admission and child cleanup without hardware counters."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest


RUNNER = Path(__file__).with_name("perf-fixed-compare.py")


@unittest.skipUnless(sys.platform == "linux" and shutil.which("taskset"),
                     "the comparison runner uses Linux perf and CPU affinity")
class FixedCompareTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.executable("perf", """
import subprocess, sys
if sys.argv[1:] == ['--version']:
    print('perf test double')
    raise SystemExit(0)
child = subprocess.run(sys.argv[sys.argv.index('--') + 1:])
for row in ['1000;;instructions:u;0;100', '1000;;cycles:u;0;100',
            '1;msec;task-clock:u;0;100']:
    print(row, file=sys.stderr)
raise SystemExit(child.returncode)
""")
        self.environment = dict(os.environ)
        self.environment["PATH"] = str(self.root) + os.pathsep + os.environ["PATH"]

    def executable(self, name, source):
        path = self.root / name
        path.write_text(f"#!{sys.executable}\n" + source)
        path.chmod(0o755)
        return path

    def run_comparison(self, baseline, candidate, *options):
        return subprocess.run(
            [sys.executable, str(RUNNER), "--baseline", str(baseline),
             "--candidate", str(candidate), "--cpu", str(min(os.sched_getaffinity(0))),
             "--output", str(self.root / "result.json"), "--reps", "1", *options],
            env=self.environment, capture_output=True, text=True, timeout=15,
        )

    def test_complete_stdout_rejects_extra_output_after_a_matching_digest(self):
        baseline = self.executable("baseline", "print('work_digest=answer')\n")
        candidate = self.executable(
            "candidate", "print('work_digest=answer'); print('unexpected output')\n"
        )
        expected = self.root / "expected.txt"
        expected.write_text("work_digest=answer\n")
        result = self.run_comparison(baseline, candidate, "--expected-stdout", str(expected))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected complete stdout", result.stderr)
        self.assertFalse((self.root / "result.json").exists())

    def test_cli_output_without_a_digest_runs_warm_aa_and_ab(self):
        binary = self.executable("answer", "print('42')\n")
        expected = self.root / "expected.txt"
        expected.write_text("42\n")
        result = self.run_comparison(binary, binary, "--expected-stdout", str(expected))
        self.assertEqual(result.returncode, 0, result.stderr)
        artifact = json.loads((self.root / "result.json").read_text())
        self.assertEqual(artifact["output_check"], "complete-stdout")
        self.assertEqual([row["phase"] for row in artifact["records"]],
                         ["warm", "warm", "AA", "AA", "AB", "AB"])
        self.assertTrue(all(row["stdout"] == "42\n" for row in artifact["records"]))

    def test_complete_stdout_preserves_newline_bytes(self):
        baseline = self.executable("baseline", "print('42')\n")
        candidate = self.executable(
            "candidate", "import sys\nsys.stdout.buffer.write(b'42\\r\\n')\n"
        )
        expected = self.root / "expected.txt"
        expected.write_bytes(b"42\n")
        result = self.run_comparison(baseline, candidate, "--expected-stdout", str(expected))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected complete stdout", result.stderr)
        self.assertFalse((self.root / "result.json").exists())

    def test_digest_workloads_keep_their_existing_output_contract(self):
        binary = self.executable("digest", "print('work_digest=answer')\n")
        result = self.run_comparison(binary, binary)
        self.assertEqual(result.returncode, 0, result.stderr)
        artifact = json.loads((self.root / "result.json").read_text())
        self.assertEqual(artifact["output_check"], "work-digest")
        self.assertEqual(artifact["work_digest"], "answer")

    def test_complete_stdout_accepts_non_utf8_bytes(self):
        binary = self.executable(
            "binary-output", "import sys\nsys.stdout.buffer.write(bytes([255, 0, 10]))\n"
        )
        expected = self.root / "expected.bin"
        expected.write_bytes(bytes([255, 0, 10]))
        result = self.run_comparison(binary, binary, "--expected-stdout", str(expected))
        self.assertEqual(result.returncode, 0, result.stderr)
        artifact = json.loads((self.root / "result.json").read_text())
        self.assertTrue(all(row["stdout"] == "\\xff\x00\n"
                            for row in artifact["records"]))

    def test_timeout_reaps_the_workload_descendants(self):
        marker = self.root / "survived.txt"
        started = self.root / "started.txt"
        child = self.executable(
            "descendant", f"import time\nfrom pathlib import Path\n"
            f"Path({str(started)!r}).write_text('started')\n"
            f"time.sleep(1)\nPath({str(marker)!r}).write_text('survived')\n"
        )
        binary = self.executable(
            "blocked", f"import subprocess, time\n"
            f"subprocess.Popen([{str(child)!r}])\ntime.sleep(10)\n"
        )
        result = self.run_comparison(binary, binary, "--timeout", "0.4")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("exceeded 0.4s", result.stderr)
        self.assertTrue(started.exists(), "the probe never started its descendant")
        time.sleep(1)
        self.assertFalse(marker.exists(), "a descendant continued after the deadline")
        self.assertFalse((self.root / "result.json").exists())


if __name__ == "__main__":
    unittest.main()
