import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests"))
import difftest as d
import duckdb

data = sys.argv[1]
qfile = sys.argv[2]
which = [int(x) for x in sys.argv[3:]] or None
tables = d.tpch_tables(data, os.environ.get("TABLE_EXT", "csv"))
env = d.Env(tables)
qs = d.load_sql(qfile)
work = "/tmp/s2b-quick"
os.makedirs(work, exist_ok=True)


def best(f, n=3):
    ts = []
    for _ in range(n):
        t = time.time()
        f()
        ts.append(time.time() - t)
    return sorted(ts)[len(ts) // 2]


for i, q in enumerate(qs):
    if which and i not in which:
        continue
    exe = os.path.join(work, f"q{i}")
    args = [d.S2B, q, "-o", exe]
    for n, p in tables.items():
        args += ["--table", f"{n}={p}"]
    t0 = time.time()
    subprocess.run(args, check=True)
    ct = time.time() - t0
    ours = best(lambda: subprocess.run([exe, "-t", "4"], stdout=subprocess.DEVNULL, check=True))
    duck = best(lambda: env.con.execute(q).fetchall())
    print(f"q{i:<3} compile {ct:6.2f}s  sql2bin {ours * 1000:8.1f} ms  duckdb {duck * 1000:8.1f} ms  ratio {duck / ours:5.1f}x  size {os.path.getsize(exe)}", flush=True)
