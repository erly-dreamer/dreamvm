#!/usr/bin/env python3
"""Verify retained entries from the interrupted source manifest."""

from __future__ import annotations

import hashlib
from pathlib import Path


ROOT = Path(__file__).resolve().parent
ORIGINAL_ROOT = Path(
    "/home/devuser/dream-slot-2-disk/arrival-ingress-tokio-notify-2026-08-11"
)
ORIGINAL_CONTROL = ORIGINAL_ROOT / "artifacts" / "arrival-condvar-reference"
ORIGINAL_CONTROL_SHA256 = (
    "7180d09f44ebfbe17ead4323b3ac9bf1dafe1c2d5fd2f9214007e034398f65b9"
)


def archived_path(original: Path) -> Path | None:
    assert original.is_relative_to(ORIGINAL_ROOT), original
    relative = original.relative_to(ORIGINAL_ROOT)
    if relative == Path("artifacts/arrival-condvar-reference"):
        return None
    if relative == Path("Cargo.toml"):
        return ROOT / "Cargo.toml.original"
    return ROOT / relative


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> None:
    manifest = ROOT / "results" / "source-sha256.txt"
    assert sha256(manifest) == (
        "a7a39faa76d66c0f28ace77e51d0a4a27c388e3faf6d6c2c756bcef9d20d5ea7"
    )
    lines = manifest.read_text(encoding="ascii").splitlines()
    assert len(lines) == 23, f"expected 23 original entries, found {len(lines)}"
    omitted = 0
    for line in lines:
        expected, original_text = line.split("  ", 1)
        original = Path(original_text)
        archived = archived_path(original)
        if archived is None:
            assert original == ORIGINAL_CONTROL
            assert expected == ORIGINAL_CONTROL_SHA256
            omitted += 1
            continue
        assert archived.is_file(), f"missing archived file: {archived}"
        actual = sha256(archived)
        assert actual == expected, (
            f"digest mismatch for {archived}: expected {expected}, found {actual}"
        )
    assert omitted == 1, f"expected one omitted control binary, found {omitted}"
    print("verified 22 retained source entries and one omitted control digest")


if __name__ == "__main__":
    main()
