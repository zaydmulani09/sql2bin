import json
import os

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
R = json.load(open(os.path.join(ROOT, "bench", "results.json")))
NAMES = ["Q1", "Q6", "Q3", "Q5", "Q18-like"]


def fmt(x):
    if not isinstance(x, dict) or "median" not in x:
        return "failed"
    v = x["median"]
    return f"{v:.2f} s" if v >= 1 else f"{v * 1000:.0f} ms"


out = []
for label, r in R.items():
    out.append(f"### {label} (lineitem.csv {r['lineitem_bytes'] / 1e9:.2f} GB, all tables {r['total_bytes'] / 1e9:.2f} GB)\n")
    out.append("| query | sql2bin compile | sql2bin run | binary | DuckDB | ClickHouse (chdb) | Postgres (after load) |")
    out.append("|---|---|---|---|---|---|---|")
    pq = r.get("postgres", {}).get("queries", [{}] * 5)
    for i, n in enumerate(NAMES):
        s = r["sql2bin"][i]
        out.append(f"| {n} | {s['compile']:.2f} s | {fmt(s)} | {s['size'] // 1024} KB | {fmt(r['duckdb'][i])} | {fmt(r['clickhouse'][i])} | {fmt(pq[i])} |")
    if "postgres" in r:
        out.append(f"\nPostgres needed {r['postgres']['load_total']:.0f} s to COPY the CSV files in and {r['postgres']['analyze']:.0f} s for VACUUM ANALYZE before the first query.")
    loads = ", ".join(f"{s} {r[s + '_load'][0]}-{r[s + '_load'][1]}" for s in ["sql2bin", "duckdb", "clickhouse", "postgres"] if s + "_load" in r)
    out.append(f"Load average during each system's runs: {loads}.\n")
print("\n".join(out))
