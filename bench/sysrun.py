import json
import os
import re
import statistics
import subprocess
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests"))
import difftest as d

CH_TYPES = {"BIGINT": "Int64", "DATE": "Date", "VARCHAR": "String", "DOUBLE": "Float64", "BOOLEAN": "Bool"}


def ch_type(t):
    m = re.match(r"DECIMAL\((\d+),(\d+)\)", t)
    if m:
        return f"Decimal({m.group(1)}, {m.group(2)})"
    return CH_TYPES[t]


def timed(f, n):
    f()
    ts = []
    for _ in range(n):
        t = time.time()
        f()
        ts.append(time.time() - t)
    return statistics.median(ts), ts


def main():
    system, data, n, qfile, threads = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4], int(sys.argv[5])
    tables = d.tpch_tables(data)
    qs = d.load_sql(qfile)
    out = []
    if system == "duckdb":
        import duckdb
        env = d.Env(tables, threads=threads)
        for q in qs:
            med, ts = timed(lambda: env.con.execute(q).fetchall(), n)
            rows = len(env.con.execute(q).fetchall())
            out.append({"median": med, "runs": ts, "rows": rows})
    elif system == "clickhouse":
        import chdb
        sess = chdb.session.Session() if hasattr(chdb, "session") else None
        defs = {}
        for name, path in tables.items():
            cols, _ = d.schema_of(path)
            spec = ", ".join(f"{c} {ch_type(t)}" for c, t in cols)
            defs[name] = f"file('{path}', 'CSVWithNames', '{spec}')"
        for q in qs:
            cq = q
            for name, expr in defs.items():
                cq = re.sub(rf"\b{name}\b(?=\s*(,|WHERE|GROUP|$))", f"{expr} AS {name}", cq)
            cq += f" SETTINGS max_threads={threads}"
            run = (lambda cq=cq: sess.query(cq, "CSV")) if sess else (lambda cq=cq: chdb.query(cq, "CSV"))
            try:
                med, ts = timed(run, n)
                rows = len(str(run()).strip().splitlines())
                out.append({"median": med, "runs": ts, "rows": rows})
            except Exception as e:
                out.append({"error": str(e).splitlines()[0][:200]})
    print(json.dumps(out))


if __name__ == "__main__":
    main()
