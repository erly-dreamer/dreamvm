#!/usr/bin/env python3
"""Run one workload and report its wait4 process maximum RSS on Linux."""
import os
import subprocess
import sys

process = subprocess.Popen(sys.argv[1:])
_, status, usage = os.wait4(process.pid, 0)
process.returncode = os.waitstatus_to_exitcode(status)
print(f"peak_rss_kib={usage.ru_maxrss}", file=sys.stderr)
sys.exit(process.returncode if process.returncode >= 0 else 128 - process.returncode)
