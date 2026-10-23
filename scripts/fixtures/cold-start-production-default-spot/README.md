# Synthetic cold-start parser fixtures

These files are deterministic test inputs for `test_perf_cold_start_report.py`.
They are not measurement captures. Platform, revision, paths, binary digests,
timings, and resource values are invented. Paths use the nonexistent
`/synthetic-fixture/` root because report validation requires absolute paths.
The diagnostic events retain real field names and ordering so the tests exercise report assembly and validation.

Keep the fixtures small and independent of the machine running the tests.
