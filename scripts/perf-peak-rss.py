#!/usr/bin/env python3
"""Report a workload's wait4 maximum RSS and user-plus-system CPU on Linux."""
import os
import subprocess
import sys

process = subprocess.Popen(sys.argv[1:])
_, status, usage = os.wait4(process.pid, 0)
process.returncode = os.waitstatus_to_exitcode(status)
print(f"peak_rss_kib={usage.ru_maxrss}", file=sys.stderr)
print(f"child_task_cpu_msec={(usage.ru_utime + usage.ru_stime) * 1000:.6f}", file=sys.stderr)
sys.exit(process.returncode if process.returncode >= 0 else 128 - process.returncode)
