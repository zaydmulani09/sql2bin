import csv
import datetime
import decimal
import io
import math
import os
import re
import subprocess
import sys
import time

import duckdb

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
S2B = os.environ.get("SQL2BIN", os.path.join(ROOT, "target", "release", "sql2bin"))


def schema_of(path):
    out = subprocess.run([S2B, "schema", path], capture_output=True, text=True, check=True).stdout
    cols = []
    delim = ","
    for line in out.splitlines():
        if line.startswith("delimiter:"):
            delim = line.split("'")[1]
            if delim == "\\t":
                delim = "\t"
        elif line.startswith("  "):
            name, ty = line.split(None, 1)
            cols.append((name, ty.strip()))
    return cols, delim


class Env:
    def __init__(self, tables, threads=4):
        self.tables = tables
        self.threads = threads
        self.con = duckdb.connect()
        self.con.execute(f"SET threads={threads}")
        for name, path in tables.items():
            if path.endswith(".parquet"):
                self.con.execute(f"CREATE VIEW {name} AS SELECT * FROM read_parquet('{path}')")
                continue
            cols, delim = schema_of(path)
            spec = "{" + ", ".join(f"'{n}': '{t}'" for n, t in cols) + "}"
            d = delim.replace("'", "''")
            self.con.execute(
                f"CREATE VIEW {name} AS SELECT * FROM read_csv('{path}', columns={spec}, header=true, delim='{d}', quote='\"', escape='\"', auto_detect=false)"
            )

    def duck(self, q):
        rel = self.con.execute(q)
        names = [d[0] for d in rel.description]
        rows = [[canon(v) for v in r] for r in rel.fetchall()]
        return names, rows

    def s2b(self, q, extra=None):
        args = [S2B, "run", q]
        for name, path in self.tables.items():
            args += ["--table", f"{name}={path}"]
        args += ["--", "-t", str(self.threads)]
        if extra:
            args += extra
        r = subprocess.run(args, capture_output=True, text=True)
        if r.returncode != 0:
            raise RuntimeError(r.stderr.strip())
        rd = list(csv.reader(io.StringIO(r.stdout)))
        return rd[0], rd[1:]


def canon(v):
    if v is None:
        return ""
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, int):
        return str(v)
    if isinstance(v, float):
        if math.isnan(v):
            return "nan"
        if math.isinf(v):
            return "inf" if v > 0 else "-inf"
        return repr(v)
    if isinstance(v, decimal.Decimal):
        return format(v, "f")
    if isinstance(v, datetime.datetime):
        return v.isoformat(sep=" ")
    if isinstance(v, datetime.date):
        return v.isoformat()
    return str(v)


def is_float(s):
    try:
        float(s)
        return "." in s or "e" in s or s in ("inf", "-inf", "nan")
    except ValueError:
        return False


def cell_eq(a, b):
    if a == b:
        return "exact"
    if is_float(a) and is_float(b):
        x, y = float(a), float(b)
        if x == y or abs(x - y) <= 1e-9 * max(abs(x), abs(y)):
            return "close"
    return None


def compare(q, exp, got):
    en, er = exp
    gn, gr = got
    if len(en) != len(gn):
        return None, f"column count {len(gn)} != {len(en)}"
    if len(er) != len(gr):
        return None, f"row count {len(gr)} != {len(er)}"
    ordered = re.search(r"\border\s+by\b", q, re.I) is not None
    if not ordered:
        er = sorted(er)
        gr = sorted(gr)
    worst = "exact"
    for i, (a, b) in enumerate(zip(er, gr)):
        for j, (x, y) in enumerate(zip(a, b)):
            r = cell_eq(x, y)
            if r is None:
                if not ordered:
                    return None, f"row {i} col {j}: got {y!r} expected {x!r}"
                return None, f"row {i} col {j}: got {y!r} expected {x!r}"
            if r == "close":
                worst = "close"
    return worst, ""


def run_queries(env, queries, verbose=False, label=""):
    stats = {"exact": 0, "close": 0, "fail": 0}
    fails = []
    for i, q in enumerate(queries):
        t0 = time.time()
        try:
            exp = env.duck(q)
        except Exception as e:
            fails.append((q, "duckdb error: " + str(e).splitlines()[0]))
            stats["fail"] += 1
            continue
        try:
            got = env.s2b(q)
        except Exception as e:
            fails.append((q, "sql2bin error: " + str(e)))
            stats["fail"] += 1
            continue
        res, msg = compare(q, exp, got)
        if res is None:
            stats["fail"] += 1
            fails.append((q, msg))
        else:
            stats[res] += 1
        if verbose:
            print(f"{label}{i}: {res or 'FAIL'} {time.time() - t0:.2f}s {msg}", flush=True)
    return stats, fails


def load_sql(path):
    text = open(path).read()
    out = []
    for part in text.split(";"):
        lines = [l for l in part.splitlines() if not l.strip().startswith("--")]
        q = " ".join(l.strip() for l in lines).strip()
        if q:
            out.append(q)
    return out


def tpch_tables(d, ext="csv"):
    return {n: os.path.join(d, n + "." + ext) for n in ["lineitem", "orders", "customer", "supplier", "nation", "region", "part"] if os.path.exists(os.path.join(d, n + "." + ext))}


def to_parquet(d, codec="snappy", row_group_size=122880):
    env = Env(tpch_tables(d))
    for n in tpch_tables(d):
        out = os.path.join(d, n + ".parquet")
        env.con.execute(f"COPY (SELECT * FROM {n}) TO '{out}' (FORMAT parquet, COMPRESSION {codec}, ROW_GROUP_SIZE {row_group_size})")


if __name__ == "__main__":
    data = sys.argv[1]
    files = sys.argv[2:]
    ext = os.environ.get("TABLE_EXT", "csv")
    if ext == "parquet":
        to_parquet(data, os.environ.get("PQ_CODEC", "snappy"), int(os.environ.get("PQ_RG", "122880")))
    env = Env(tpch_tables(data, ext))
    total = {"exact": 0, "close": 0, "fail": 0}
    for f in files:
        st, fails = run_queries(env, load_sql(f), verbose=True)
        for k in total:
            total[k] += st[k]
        for q, m in fails:
            print("FAIL:", m, "\n  ", q)
    print(total)
    sys.exit(1 if total["fail"] else 0)
