#!/usr/bin/env bash
set -euo pipefail

packet_root=/home/devuser/dream-slot-2-disk/arrival-ingress-tokio-notify-2026-08-11

bash "$packet_root/scripts/source-manifest.sh"
bash "$packet_root/scripts/build.sh" > "$packet_root/results/build.stdout" 2>&1
cp "$packet_root/results/binary-sha256.txt" \
  "$packet_root/results/first-build-binary-sha256.txt"
bash "$packet_root/scripts/validate.sh" > "$packet_root/results/validation.stdout" 2>&1
bash "$packet_root/scripts/build.sh" >> "$packet_root/results/build.stdout" 2>&1
cmp "$packet_root/results/first-build-binary-sha256.txt" \
  "$packet_root/results/binary-sha256.txt"

find "$packet_root" -type f \
  ! -path "$packet_root/target/*" \
  ! -path "$packet_root/tmp/*" \
  ! -path "$packet_root/results/premeasurement-all-artifact-sha256.txt" \
  ! -path "$packet_root/results/all-artifact-sha256.txt" \
  ! -path "$packet_root/REPORT.md" \
  -print0 \
  | sort -z \
  | xargs -0 sha256sum \
  > "$packet_root/results/premeasurement-all-artifact-sha256.txt"
