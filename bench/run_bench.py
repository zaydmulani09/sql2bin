import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tests"))
import difftest as d

PGBIN = "/usr/lib/postgresql/16/bin"
PGPORT = 55471
WORK = os.path.join(ROOT, "bench", "work")
QFILE = os.path.join(ROOT, "bench", "queries.sql")
RESULTS = os.path.join(ROOT, "bench", "results.json")
THREADS = 4


def load():
    return open("/proc/loadavg").read().split()[0]


def median_run(args, n):
    subprocess.run(args, stdout=subprocess.DEVNULL, check=True)
    ts = []
    for _ in range(n):
        t = time.time()
        subprocess.run(args, stdout=subprocess.DEVNULL, check=True)
        ts.append(time.time() - t)
    return statistics.median(ts), ts


def bench_sql2bin(tables, qs, n):
    out = []
    os.makedirs(WORK, exist_ok=True)
    for i, q in enumerate(qs):
        exe = os.path.join(WORK, f"q{i}")
        args = [d.S2B, q, "-o", exe]
        for name, path in tables.items():
            args += ["--table", f"{name}={path}"]
        cts = []
        for _ in range(3):
            t = time.time()
            subprocess.run(args, check=True)
            cts.append(time.time() - t)
        med, ts = median_run([exe, "-t", str(THREADS)], n)
        rows = len(subprocess.run([exe], capture_output=True, text=True).stdout.splitlines()) - 1
        out.append({"compile": statistics.median(cts), "median": med, "runs": ts, "size": os.path.getsize(exe), "rows": rows})
        print(f"  sql2bin q{i}: compile {statistics.median(cts):.2f}s run {med:.3f}s", flush=True)
    return out


def bench_worker(system, data, n):
    r = subprocess.run([sys.executable, os.path.join(ROOT, "bench", "sysrun.py"), system, data, str(n), QFILE, str(THREADS)], capture_output=True, text=True)
    if r.returncode != 0:
        print(r.stderr, file=sys.stderr)
        return [{"error": r.stderr.strip().splitlines()[-1][:200] if r.stderr.strip() else "failed"}]
    res = json.loads(r.stdout.strip().splitlines()[-1])
    for i, x in enumerate(res):
        print(f"  {system} q{i}: {x.get('median', x.get('error'))}", flush=True)
    return res


def pg(cmd, db=True, capture=False):
    full = f"{PGBIN}/psql -h {WORK}/pg -p {PGPORT} -U postgres -d postgres -v ON_ERROR_STOP=1 -X -q " + cmd
    return subprocess.run(["su", "postgres", "-s", "/bin/bash", "-c", full], capture_output=True, text=True, check=not capture)


def pg_start():
    pgdir = os.path.join(WORK, "pg")
    if os.path.exists(pgdir):
        subprocess.run(["su", "postgres", "-s", "/bin/bash", "-c", f"{PGBIN}/pg_ctl -D {pgdir}/data stop -m fast"], capture_output=True)
        shutil.rmtree(pgdir)
    os.makedirs(pgdir)
    shutil.chown(pgdir, "postgres", "postgres")
    subprocess.run(["su", "postgres", "-s", "/bin/bash", "-c", f"{PGBIN}/initdb -D {pgdir}/data -U postgres --no-sync -E UTF8 --locale=C"], check=True, capture_output=True)
    conf = f"""
port = {PGPORT}
listen_addresses = ''
unix_socket_directories = '{pgdir}'
shared_buffers = 2GB
work_mem = 512MB
maintenance_work_mem = 1GB
max_worker_processes = 8
max_parallel_workers = {THREADS}
max_parallel_workers_per_gather = {THREADS}
fsync = off
synchronous_commit = off
full_page_writes = off
wal_level = minimal
max_wal_senders = 0
max_wal_size = 20GB
"""
    with open(os.path.join(pgdir, "data", "postgresql.conf"), "a") as f:
        f.write(conf)
    subprocess.run(["su", "postgres", "-s", "/bin/bash", "-c", f"{PGBIN}/pg_ctl -D {pgdir}/data -l {pgdir}/log start -w"], check=True, capture_output=True)


def pg_stop():
    pgdir = os.path.join(WORK, "pg")
    subprocess.run(["su", "postgres", "-s", "/bin/bash", "-c", f"{PGBIN}/pg_ctl -D {pgdir}/data stop -m fast"], capture_output=True)
    shutil.rmtree(pgdir, ignore_errors=True)


def pg_type(t):
    if t.startswith("DECIMAL"):
        return t.replace("DECIMAL", "numeric")
    return {"BIGINT": "bigint", "DATE": "date", "VARCHAR": "text", "DOUBLE": "double precision", "BOOLEAN": "boolean"}[t]


def bench_postgres(tables, qs, n):
    res = {"load": {}, "queries": []}
    total = 0.0
    for name, path in tables.items():
        cols, _ = d.schema_of(path)
        ddl = ", ".join(f"{c} {pg_type(t)}" for c, t in cols)
        pg(f"-c \"DROP TABLE IF EXISTS {name}; CREATE UNLOGGED TABLE {name} ({ddl})\"")
        t = time.time()
        pg(f"-c \"\\copy {name} FROM '{path}' WITH (FORMAT csv, HEADER true)\"")
        dt = time.time() - t
        res["load"][name] = dt
        total += dt
    t = time.time()
    pg("-c \"VACUUM ANALYZE\"")
    res["analyze"] = time.time() - t
    res["load_total"] = total
    print(f"  postgres load {total:.1f}s analyze {res['analyze']:.1f}s", flush=True)
    for i, q in enumerate(qs):
        script = os.path.join(WORK, f"pg_q{i}.sql")
        with open(script, "w") as f:
            f.write("\\timing on\n")
            for _ in range(n + 1):
                f.write(q + ";\n")
        os.chmod(script, 0o644)
        r = pg(f"-f {script}", capture=True)
        times = [float(x) / 1000 for x in re.findall(r"Time: ([0-9.]+) ms", r.stdout)]
        if r.returncode != 0 or len(times) < n + 1:
            res["queries"].append({"error": (r.stderr or "failed").strip()[:200]})
            print(f"  postgres q{i}: error {r.stderr[:200]}", flush=True)
            continue
        runs = times[1:]
        res["queries"].append({"median": statistics.median(runs), "runs": runs})
        print(f"  postgres q{i}: {statistics.median(runs):.3f}s", flush=True)
    for name in tables:
        pg(f"-c \"DROP TABLE IF EXISTS {name}\"")
    return res


def main():
    sizes = [x.split("=") for x in sys.argv[1:]] or [["1GB", "data/b1.3"], ["5GB", "data/b6.4"], ["10GB", "data/b12.8"]]
    systems = os.environ.get("SYSTEMS", "sql2bin,duckdb,clickhouse,postgres").split(",")
    results = json.load(open(RESULTS)) if os.path.exists(RESULTS) else {}
    qs = d.load_sql(QFILE)
    nproc = os.cpu_count()
    if "postgres" in systems:
        pg_start()
    try:
        for label, rel in sizes:
            data = os.path.join(ROOT, rel)
            tables = d.tpch_tables(data)
            r = results.get(label, {})
            r["lineitem_bytes"] = os.path.getsize(tables["lineitem"])
            r["total_bytes"] = sum(os.path.getsize(p) for p in tables.values())
            print(f"== {label}: lineitem {r['lineitem_bytes'] / 1e9:.2f} GB, load {load()}", flush=True)
            subprocess.run(["cat"] + list(tables.values()), stdout=subprocess.DEVNULL)
            n = 5 if label != "10GB" else 3
            for s in systems:
                l0 = load()
                t0 = time.time()
                if s == "sql2bin":
                    r[s] = bench_sql2bin(tables, qs, n)
                elif s in ("duckdb", "clickhouse"):
                    r[s] = bench_worker(s, data, n)
                elif s == "postgres":
                    r[s] = bench_postgres(tables, qs, 3)
                r[s + "_load"] = [l0, load(), round(time.time() - t0, 1)]
                results[label] = r
                with open(RESULTS, "w") as f:
                    json.dump(results, f, indent=1)
    finally:
        if "postgres" in systems:
            pg_stop()
    print("cpus", nproc)


if __name__ == "__main__":
    main()
