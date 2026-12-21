#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
SF="${1:-0.01}"
NRAND="${2:-250}"
cargo build --release
DATA="data/sf$SF"
if [ ! -f "$DATA/lineitem.csv" ]; then
  python3 scripts/gen_tpch.py "$SF" "$DATA"
fi
echo "== TPC-H queries at SF $SF"
python3 tests/difftest.py "$DATA" tests/sql/tpch.sql
echo "== $NRAND random queries"
python3 tests/qgen.py 7 "$NRAND" > "$DATA/random.sql"
python3 tests/difftest.py "$DATA" "$DATA/random.sql"
echo "== edge cases"
python3 tests/edge_test.py
