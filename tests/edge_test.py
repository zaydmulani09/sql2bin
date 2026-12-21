import os
import random
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import difftest as d

S2B = d.S2B
failures = []
passed = 0


def check(name, ok, detail=""):
    global passed
    if ok:
        passed += 1
    else:
        failures.append(f"{name}: {detail}")
        print("FAIL", name, detail, flush=True)


def write(path, text, mode="w"):
    with open(path, mode, newline="") as f:
        f.write(text)


def diff(name, tables, queries):
    env = d.Env(tables)
    for q in queries:
        try:
            exp = env.duck(q)
        except Exception as e:
            check(name, False, "duckdb: " + str(e).splitlines()[0] + " | " + q)
            continue
        try:
            got = env.s2b(q)
        except Exception as e:
            check(name, False, "sql2bin: " + str(e) + " | " + q)
            continue
        r, msg = d.compare(q, exp, got)
        check(name, r is not None, msg + " | " + q)


def run(args, cwd=None):
    return subprocess.run(args, capture_output=True, text=True, cwd=cwd)


def parquet_tests(tmp):
    import datetime as dt
    import decimal as dec
    import pyarrow as pa
    import pyarrow.parquet as pq
    r = random.Random(3)
    n = 50000
    schema = pa.schema([
        pa.field("i32", pa.int32(), nullable=False),
        pa.field("i64", pa.int64()),
        pa.field("f32", pa.float32()),
        pa.field("f64", pa.float64()),
        pa.field("b", pa.bool_()),
        pa.field("s", pa.string()),
        pa.field("d", pa.date32()),
        pa.field("m", pa.decimal128(9, 2)),
        pa.field("big", pa.decimal128(18, 4)),
    ])
    cols = {
        "i32": [r.randint(-1000, 1000) for _ in range(n)],
        "i64": [r.randint(-10**15, 10**15) for _ in range(n)],
        "f32": [r.randint(-1000, 1000) / 8 for _ in range(n)],
        "f64": [r.random() * 1000 for _ in range(n)],
        "b": [r.random() < 0.3 for _ in range(n)],
        "s": [r.choice(["alpha", "beta", "gamma, delta", 'q"t', "ünï"]) + str(r.randint(0, 20)) for _ in range(n)],
        "d": [dt.date(1990, 1, 1) + dt.timedelta(days=r.randint(0, 12000)) for _ in range(n)],
        "m": [dec.Decimal(r.randint(-9999999, 9999999)).scaleb(-2) for _ in range(n)],
        "big": [dec.Decimal(r.randint(-10**14, 10**14)).scaleb(-4) for _ in range(n)],
    }
    table = pa.table(cols, schema=schema)
    queries = [
        "SELECT s, count(*), sum(i32), sum(i64), min(d), max(d), sum(m), sum(big), max(f32), sum(CASE WHEN b THEN 1 ELSE 0 END) FROM t GROUP BY s ORDER BY s",
        "SELECT year(d) AS y, avg(m), min(s), max(s) FROM t WHERE i32 > 0 AND s LIKE 'g%' GROUP BY y ORDER BY y",
        "SELECT i32, i64, s, d, m FROM t WHERE b ORDER BY i64 DESC LIMIT 10",
        "SELECT count(*), count(DISTINCT s), sum(f32) FROM t",
    ]
    variants = [
        dict(compression="snappy", use_dictionary=True, data_page_version="1.0"),
        dict(compression="zstd", use_dictionary=False, data_page_version="2.0"),
        dict(compression="gzip", use_dictionary=True, data_page_version="2.0"),
        dict(compression="none", use_dictionary=["s", "d"], data_page_version="1.0", row_group_size=7000),
    ]
    for i, v in enumerate(variants):
        p = os.path.join(tmp, f"pa{i}.parquet")
        pq.write_table(table, p, **v)
        diff(f"pyarrow parquet {v}", {"t": p}, queries)
    p = os.path.join(tmp, "nulls.parquet")
    pq.write_table(pa.table({"a": [1, None, 3]}), p)
    out = run([S2B, "run", f"SELECT sum(a) FROM '{p}'"])
    check("parquet null error", out.returncode != 0 and "NULL" in out.stderr, out.stderr)
    p2 = os.path.join(tmp, "other.parquet")
    pq.write_table(pa.table({"x": [1, 2]}), p2)
    exe = os.path.join(tmp, "qpq")
    pa0 = os.path.join(tmp, "pa0.parquet")
    run([S2B, f"SELECT count(*) FROM '{pa0}'", "-o", exe])
    out = run([exe, p2])
    check("parquet schema mismatch", out.returncode != 0 and "schema" in out.stderr, out.stderr)
    out = run([exe, os.path.join(tmp, "pa3.parquet")])
    check("parquet other file same schema", out.stdout.strip().endswith(str(n)), out.stdout + out.stderr)


def main():
    tmp = tempfile.mkdtemp(prefix="sql2bin-edge-")
    try:
        p = os.path.join(tmp, "quotes.csv")
        write(p, 'id,name,note,amount\n1,"Smith, John","said ""hi""",10.50\n2,plain,"""",-3.25\n3,"x","a,b,c",0.00\n4,"Ünïcode ✓",ok,7.75\n5," ",empty,1.00\n')
        diff("quotes", {"t": p}, [
            "SELECT id, name, note, amount FROM t ORDER BY id",
            "SELECT name, sum(amount) AS s FROM t GROUP BY name ORDER BY name",
            "SELECT count(*), sum(amount), min(name), max(note) FROM t",
            "SELECT note, length(name) AS n FROM t WHERE note LIKE '%b%' OR name LIKE 'Smith%' ORDER BY 1",
        ])
        p = os.path.join(tmp, "crlf.csv")
        write(p, "k,v,d\r\na,1,2024-01-31\r\nb,2,2024-02-29\r\na,3,1969-12-31\r\nc,4,1900-03-01\r\n")
        diff("crlf", {"t": p}, [
            "SELECT k, sum(v), min(d), max(d) FROM t GROUP BY k ORDER BY k",
            "SELECT d + INTERVAL '1' MONTH AS x, year(d) AS y, month(d) AS m, day(d) AS dd FROM t ORDER BY x",
            "SELECT k FROM t WHERE d < DATE '2000-01-01' ORDER BY k",
        ])
        p = os.path.join(tmp, "notrail.csv")
        write(p, "x,y\n1,a\n2,b\n3,c")
        diff("no trailing newline", {"t": p}, ["SELECT sum(x), max(y), count(*) FROM t", "SELECT y FROM t ORDER BY x DESC"])
        p = os.path.join(tmp, "pipe.csv")
        write(p, "a|b|c\n1|2.5e3|x y\n2|-1.25|z\n3|1e-5|w\n4|inf|q\n")
        diff("pipe and doubles", {"t": p}, ["SELECT a, b, c FROM t ORDER BY a", "SELECT sum(b) FROM t WHERE a < 4", "SELECT max(b), min(b) FROM t"])
        p = os.path.join(tmp, "tab.tsv")
        write(p, "a\tb\n10\ttrue\n20\tfalse\n30\ttrue\n")
        diff("tab and bool", {"t": p}, ["SELECT b, sum(a) FROM t GROUP BY b ORDER BY b", "SELECT a FROM t WHERE b ORDER BY a"])
        p = os.path.join(tmp, "big.csv")
        r = random.Random(42)
        rows = ["id,grp,val,txt"]
        for i in range(400000):
            t = r.choice(["plain", '"with, comma"', '"say ""q"""', '"' + "x" * r.randint(1, 80) + '"'])
            rows.append(f"{i},{r.randint(0, 999)},{r.randint(-100000, 100000) / 100:.2f},{t}")
        write(p, "\n".join(rows) + "\n")
        diff("multi-chunk quotes", {"t": p}, [
            "SELECT grp, count(*), sum(val), min(txt), max(length(txt)) FROM t GROUP BY grp ORDER BY grp",
            "SELECT count(DISTINCT txt), sum(id) FROM t",
            "SELECT id, txt FROM t WHERE val > 999 ORDER BY val DESC, id LIMIT 7",
        ])
        pa_ = os.path.join(tmp, "fact.csv")
        pb_ = os.path.join(tmp, "dim1.csv")
        pc_ = os.path.join(tmp, "dim2.csv")
        write(pa_, "id,k,v\n" + "".join(f"{i},{i % 13},{i % 7}\n" for i in range(5000)) + "".join(f"{i},{i % 13},{i % 7}\n" for i in range(5000, 6000)))
        write(pb_, "k,x,w\n" + "".join(f"{k},{k % 4},b{k}\n" for k in range(13)) + "".join(f"{k},{(k + 1) % 4},bb{k}\n" for k in range(0, 13, 3)))
        write(pc_, "x,y,z\n" + "".join(f"{x},{x * 10 + j},c{j}\n" for x in range(4) for j in range(3)) + "9,1,never\n")
        diff("nested many-to-many joins", {"f": pa_, "d1": pb_, "d2": pc_}, [
            "SELECT d2.z, count(*), sum(f.v), sum(d2.y) FROM f, d1, d2 WHERE f.k = d1.k AND d1.x = d2.x GROUP BY d2.z ORDER BY 1",
            "SELECT d1.w, d2.y, count(*) FROM f, d1, d2 WHERE f.k = d1.k AND d1.x = d2.x AND d2.y > 11 AND f.v < d2.y % 7 GROUP BY 1, 2 ORDER BY 1, 2",
            "SELECT count(*) FROM f JOIN d1 ON f.k = d1.k JOIN d2 ON d2.x = d1.x WHERE d2.z <> 'c1'",
        ])
        p = os.path.join(tmp, "multiline.csv")
        write(p, 'id,txt\n1,"line one\nline two"\n2,simple\n3,"a\r\nb, c"\n')
        diff("quoted newlines", {"t": p}, ["SELECT id, length(txt) AS n FROM t ORDER BY id", "SELECT count(*) FROM t"])
        p = os.path.join(tmp, "empty_result.csv")
        write(p, "a,b\n1,2.50\n2,3.50\n")
        diff("empty results", {"t": p}, [
            "SELECT count(*), sum(b), avg(a), min(a) FROM t WHERE a > 100",
            "SELECT a, count(*) FROM t WHERE a > 100 GROUP BY a",
            "SELECT a FROM t WHERE a > 100 ORDER BY a",
            "SELECT a, b FROM t ORDER BY a LIMIT 1 OFFSET 1",
        ])
        p = os.path.join(tmp, "nohdr.csv")
        write(p, "1,x,2020-01-01\n2,y,2021-06-15\n3,x,2022-12-31\n")
        out = run([S2B, "run", f"SELECT column1, sum(column0) FROM '{p}' GROUP BY column1 ORDER BY 1", "--no-header"])
        check("no header", out.stdout == "column1,sum(column0)\nx,4\ny,2\n", repr(out.stdout + out.stderr))
        p = os.path.join(tmp, "nulls.csv")
        write(p, "a,b\n1,2\n,3\n")
        out = run([S2B, "run", f"SELECT sum(a) FROM '{p}'"])
        check("empty value error", out.returncode != 0 and "NULL" in out.stderr, out.stderr)
        p1 = os.path.join(tmp, "v1.csv")
        p2 = os.path.join(tmp, "v2.csv")
        p3 = os.path.join(tmp, "v3.csv")
        write(p1, "k,v\na,1\nb,2\n")
        write(p2, "k,v\na,10\na,20\n")
        write(p3, "x,y\n1,2\n")
        exe = os.path.join(tmp, "qv")
        out = run([S2B, f"SELECT k, sum(v) FROM '{p1}' GROUP BY k ORDER BY k", "-o", exe])
        check("compile", out.returncode == 0, out.stderr)
        out = run([exe])
        check("run baked path", out.stdout == "k,sum(v)\na,1\nb,2\n", out.stdout + out.stderr)
        out = run([exe, p2])
        check("run other file", out.stdout == "k,sum(v)\na,30\n", out.stdout + out.stderr)
        out = run([exe, p3])
        check("header mismatch", out.returncode != 0 and "header" in out.stderr, out.stderr)
        out = run([exe, "--format", "table"])
        check("table format", "┌" in out.stdout and "2 rows" in out.stdout and "int128" in out.stdout, out.stdout)
        for bad in ["SELECT * FROM t LEFT JOIN u ON t.a = u.a", "SELECT (SELECT 1) FROM t", "SELECT a FROM t WHERE a IS NULL"]:
            out = run([S2B, "--emit-c", bad.replace(" t", f" '{p1}' t", 1).replace("u ON", f"'{p2}' u ON")])
            check("clean error: " + bad, out.returncode == 1 and out.stderr.startswith("sql2bin: ") and "panicked" not in out.stderr, out.stderr)
        out = run([S2B, "--emit-c", f"SELECT k, sum(v) FROM '{p1}' GROUP BY k"])
        check("emit-c", out.returncode == 0 and "int main(" in out.stdout and "scan_0_avx2" in out.stdout, out.stderr)
        p = os.path.join(tmp, "q.csv")
        write(p, "a,b,c\n" + "".join(f"{i % 17},{i * 7 % 101}.{i % 100:02d},s{i % 5}\n" for i in range(300000)))
        q = f"SELECT a, c, sum(b), count(*), min(b), max(c) FROM '{p}' GROUP BY a, c ORDER BY a, c"
        ref = None
        variants = [["-t", "1"], ["-t", "2"], ["-t", "7"], ["--simd", "sse2"], ["--simd", "swar"], ["--simd", "avx2", "-t", "3"]]
        exe = os.path.join(tmp, "qs")
        run([S2B, q, "-o", exe])
        for v in variants:
            out = run([exe] + v)
            if ref is None:
                ref = out.stdout
            check("variant " + " ".join(v), out.returncode == 0 and out.stdout == ref, out.stderr)
        c = run([S2B, "--emit-c", q]).stdout
        cf = os.path.join(tmp, "swar.c")
        write(cf, c)
        exe2 = os.path.join(tmp, "qswar")
        cc = run(["cc", "-O2", "-DSQL2BIN_SWAR", "-pthread", "-w", "-o", exe2, cf, "-lm"])
        check("portable swar build", cc.returncode == 0, cc.stderr)
        out = run([exe2])
        check("portable swar output", out.stdout == ref, out.stderr)
        out = run([S2B, q, "-o", exe, "--portable", "--cc", "gcc"])
        check("gcc portable build", out.returncode == 0, out.stderr)
        out = run([exe])
        check("gcc portable output", out.stdout == ref, out.stderr)
        parquet_tests(tmp)
    finally:
        shutil.rmtree(tmp)
    print(f"edge tests: {passed} passed, {len(failures)} failed")
    for f in failures:
        print("  ", f)
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
