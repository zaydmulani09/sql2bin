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
echo "== TPC-H queries at SF $SF (CSV)"
python3 tests/difftest.py "$DATA" tests/sql/tpch.sql
echo "== $NRAND random queries (CSV)"
python3 tests/qgen.py 7 "$NRAND" > "$DATA/random.sql"
python3 tests/difftest.py "$DATA" "$DATA/random.sql"
echo "== TPC-H queries (Parquet, snappy)"
TABLE_EXT=parquet PQ_RG=20000 python3 tests/difftest.py "$DATA" tests/sql/tpch.sql
echo "== 100 random queries (Parquet, zstd, small row groups)"
python3 tests/qgen.py 11 100 > "$DATA/random_pq.sql"
TABLE_EXT=parquet PQ_CODEC=zstd PQ_RG=5000 python3 tests/difftest.py "$DATA" "$DATA/random_pq.sql"
echo "== edge cases"
python3 tests/edge_test.py
