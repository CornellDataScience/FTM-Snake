#!/usr/bin/env bash
# Builds the patched server copies the benchmarks need, without touching
# either checkout. Each copy gets one patch from patches/ and a release build.
#
#   PAXOS_REPO  checkout of `main` (Paxos)          default ~/FTM-Snake/FTM-Snake
#   PB_REPO     checkout of `primary-backup` (PB)   default ~/PBFTM/FTM-Snake
#   BENCH_WORK  where the copies go                 default /tmp/snakebench-work
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
PAXOS_REPO="${PAXOS_REPO:-$HOME/FTM-Snake/FTM-Snake}"
PB_REPO="${PB_REPO:-$HOME/PBFTM/FTM-Snake}"
BENCH_WORK="${BENCH_WORK:-/tmp/snakebench-work}"

# variant  source checkout
VARIANTS=(
  "paxos $PAXOS_REPO"
  "pb_ack $PB_REPO"
  "pb_noack $PB_REPO"
  "pb_noack_stats $PB_REPO"
  "pb_noack_stats_t2 $PB_REPO"
)

mkdir -p "$BENCH_WORK"
for entry in "${VARIANTS[@]}"; do
  read -r name repo <<<"$entry"
  dest="$BENCH_WORK/$name"
  echo "== $name (from $repo)"
  rm -rf "$dest"
  rsync -a --exclude target --exclude web --exclude .git --exclude bench "$repo/" "$dest/"
  (cd "$dest" && patch -p1 --quiet <"$HERE/patches/$name.patch")
  (cd "$dest" && cargo build --release --bins --quiet)
done
echo "Built copies in $BENCH_WORK"
