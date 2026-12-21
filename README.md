# sql2bin

![demo](docs/demo.gif)

sql2bin compiles one SQL query into a small native executable. The executable holds a CSV (or Parquet) scanner, filters, hash joins, a hash aggregate and a sort that were generated for that one query: its columns, their types and its expressions. Run it and it prints the answer.

In the recording above, DuckDB and a 35 KB binary built by sql2bin run the same query at the same time on a 4.9 GB CSV file (4 threads each, sharing a 4 core machine). The tables match.

```
$ sql2bin "SELECT region, sum(amount) FROM 'sales.csv' WHERE year = 2025 GROUP BY region ORDER BY 2 DESC" -o q
$ ./q
region,sum(amount)
North,180266.18
Central,179415.30
East,173916.25
West,168604.18
South,146445.11
$ ls -l q
-rwxr-xr-x 35384 q
```

## Install

You need Rust to build sql2bin and a C compiler (clang is preferred, gcc works) on the machine where you compile queries. The generated programs only need libc. Tested on Linux x86-64.

```
git clone https://github.com/zaydmulani09/sql2bin
cd sql2bin
cargo build --release
cp target/release/sql2bin ~/.local/bin/
```

Parquet files compressed with zstd or gzip need `libzstd-dev` or `zlib1g-dev` when the query is compiled. Snappy and uncompressed Parquet need nothing extra.

## Usage

Compile a query, then run the binary as often as you like:

```
$ sql2bin "<query>" -o q          # writes ./q
$ ./q                             # CSV on stdout, same format as DuckDB's COPY ... TO
$ ./q --format table              # box table like the DuckDB shell
$ ./q -t 8                        # thread count (default: all cores)
$ ./q --time                      # print the time of each phase to stderr
$ ./q other.csv                   # same query on another file with the same header
```

One-shot mode compiles into a cache (`~/.cache/sql2bin`) and runs:

```
$ sql2bin run "SELECT product, count(*) AS orders, avg(amount) AS avg_amount, max(order_date) AS last_order FROM 'sales.csv' WHERE order_date >= DATE '2024-07-01' AND region IN ('North', 'East') GROUP BY product ORDER BY orders DESC" -- --format table --time
open            0.095 ms
scan sales      0.407 ms
merge           0.415 ms
sort            0.417 ms
┌───────────┬────────┬────────────────────┬────────────┐
│ product   │ orders │ avg_amount         │ last_order │
│ varchar   │ int64  │ double             │ date       │
├───────────┼────────┼────────────────────┼────────────┤
│ widget    │    109 │ 1287.6111009174313 │ 2025-12-19 │
│ gadget    │    103 │ 1198.2927184466018 │ 2025-12-28 │
│ doohickey │    102 │  1263.943137254902 │ 2025-12-28 │
│ gizmo     │     97 │ 1233.6868041237112 │ 2025-12-27 │
└───────────┴────────┴────────────────────┴────────────┘
  4 rows
done            0.448 ms
```

See the types it inferred, or the C it generates:

```
$ sql2bin schema sales.csv
file: sales.csv
delimiter: ','
header: true
  order_id                 BIGINT
  region                   VARCHAR
  product                  VARCHAR
  year                     BIGINT
  order_date               DATE
  amount                   DECIMAL(9,2)

$ sql2bin --emit-c "SELECT region, sum(amount) FROM 'sales.csv' WHERE year = 2025 GROUP BY region ORDER BY 2 DESC"
...
static inline __attribute__((always_inline)) void row_0(Ctx *cx, const char **fs, const char **fe) {
    const int64_t v3 = p_int(fs[1], fe[1], "year");
    if (!(v3 == INT64_C(2025))) return;
    const str_t v1 = p_str(fs[0], fe[0]);
    const int64_t v5 = p_dec(fs[2], fe[2], 2, 9, "amount");
    const str_t k0 = v1;
    int isnew;
    G *g = ht_get(&cx->ht, hstr(k0), k0, &isnew);
    (void)isnew;
    g->a0 += (i128)v5;
}
...
```

Options for the compiler:

| option | meaning |
|---|---|
| `-o FILE` | output executable (default `q`) |
| `--emit-c` | print the C program instead of compiling it |
| `--keep-c FILE` | compile and also save the C source |
| `--schema 'amount:decimal(12,2),id:bigint'` | override inferred column types |
| `--table NAME=PATH` | map a bare table name in `FROM` to a file |
| `--header`, `--no-header`, `--delim C` | CSV layout when detection guesses wrong |
| `--decimal-as-double` | infer DOUBLE instead of DECIMAL for numbers with a fraction |
| `--cc PATH`, `--portable` | choose the C compiler, or skip `-march=native` |
| `-v` | timing of each compile step |

Tables can be written as `'file.csv'`, `read_csv('file.csv')`, `read_parquet('file.parquet')`, `'file.parquet'`, or a bare name like `lineitem` that resolves to `lineitem.csv` or `lineitem.parquet` in the current directory.

### SQL that works

* `SELECT` with expressions and aliases, `SELECT *`, `SELECT DISTINCT`
* `WHERE`, `GROUP BY` (expressions, aliases, positions), `HAVING`, `ORDER BY ... ASC|DESC`, `LIMIT`, `OFFSET`
* `count(*)`, `count(x)`, `count(DISTINCT x)`, `sum`, `avg`, `min`, `max`
* inner joins, written as `FROM a, b WHERE a.x = b.y` or `JOIN ... ON`, any number of tables, composite keys
* `+ - * / // %`, comparisons, `AND OR NOT`, `BETWEEN`, `IN (...)`, `LIKE`, `CASE`, `CAST` and `::`
* types BIGINT, DECIMAL(p,s), DOUBLE, DATE, VARCHAR, BOOLEAN
* `DATE 'yyyy-mm-dd'`, `date + INTERVAL 'n' DAY|WEEK|MONTH|YEAR`, `date + n`, `date - date`
* `extract(year|month|day|quarter FROM d)`, `year()`, `month()`, `day()`, `date_part()`
* `abs`, `round`, `floor`, `ceil`, `length`, `substring`, `upper`, `lower`, `concat` and `||`, `greatest`, `least`, `coalesce`

Arithmetic follows DuckDB: `/` returns DOUBLE, decimal results take DuckDB's width and scale rules, integer and decimal overflow stops the program with an error instead of wrapping.

## How it works

1. **Parse and type.** A hand written parser builds the query tree. Column types come from the CSV header plus a sample: the first 4 MB and eight 256 KB windows spread over the file. Numbers with a fraction become DECIMAL(p,s) stored as scaled 64-bit integers, so sums are exact. If a later row does not fit the inferred type, the binary stops and names the value and column. For Parquet the types come from the file footer.

2. **Plan.** WHERE is split into conjuncts. Single-table conditions are pushed to that table's scan. The largest file becomes the probe side. Every other table is a hash join build side, joined in an order where each one is connected by an equality to tables already joined. A dimension table that joins only through another build table is folded into that table's build scan (customer into orders, region into nation into supplier for TPC-H Q5), so the build rows that survive are already filtered. `OR` branches that share a condition (TPC-H Q19) have it pulled out.

3. **Generate C.** Each scanned table gets its own row function with the filters, joins and aggregate updates inlined, and its own scanner. The scanner mmaps the file, cuts it into 4 MB chunks at newline boundaries and hands chunks to threads from an atomic counter. Each 64 byte block is turned into bitmasks of delimiters, newlines and quotes (AVX2 or SSE2, picked at run time with cpuid, or plain 64-bit SWAR on other CPUs). A prefix XOR over the quote mask hides delimiters inside quoted fields. The loop walks the set bits, records start and end only for the columns the query uses and stops looking at delimiters once the last needed column is passed. Columns are parsed lazily: the filter columns first, the rest only for rows that pass, and join-side columns only after a match.

4. **Aggregate.** Group keys and aggregate states live in a struct generated for the query, in an open addressing hash table whose probe and equality code is specialized to the key types. Each thread fills a table of about 8 MB. When it is full the entries are flushed into 64 hash partitions and the table starts over, so high-cardinality GROUP BY stays in cache. At the end the partitions are merged in parallel. `count(DISTINCT x)` runs as two levels of grouping.

5. **Join.** Build sides are scanned in parallel into per-thread arrays, then indexed with chained buckets filled by an atomic exchange. Many-to-many joins work.

6. **Finish.** HAVING, sort (or a per-thread heap for ORDER BY ... LIMIT), and output. Doubles print with the shortest repr that round-trips, decimals with their scale, CSV quoting matches DuckDB.

7. **Compile.** `clang -O3 -march=native`, cold code marked as cold, sections garbage collected and stripped. Typical binaries are 25 to 70 KB and take 0.6 to 2 s to compile.

Parquet: the footer is read with a small Thrift compact protocol reader, row groups are the unit of parallel work, pages can be PLAIN or dictionary encoded, v1 or v2, snappy (decoder built in), zstd, gzip or uncompressed.

## Correctness

`tests/run_tests.sh` builds TPC-H style data with `scripts/gen_tpch.py` (lineitem, orders, customer, part, supplier, nation, region, with quoted and comma-containing comments) and compares every result with DuckDB 2.0.1 reading the same file with the same column types:

* 13 TPC-H queries (Q1, Q3, Q5, Q6, Q10, Q12, Q14, Q19, and Q4, Q7, Q9, Q13, Q18 rewritten without subqueries) on CSV and on Parquet
* 250 random queries from `tests/qgen.py` on CSV and 100 on zstd Parquet with small row groups, covering joins, DISTINCT, HAVING, CASE, LIKE, IN, date math, casts, top-k and projections
* 66 edge cases: quoting, CRLF, missing final newline, tab and pipe files, quoted newlines, empty results, many-to-many joins, headerless files, the AVX2, SSE2 and SWAR scanners, gcc builds, pyarrow-written Parquet with every codec and both page versions, and the error messages

Latest run on this machine (SF 0.01, also checked at SF 1): TPC-H 13 of 13 identical, random CSV 217 identical and 33 equal within 1e-9 relative error, random Parquet 92 identical and 8 within 1e-9, edge cases 66 of 66, 0 failures. The full suite was run three times in a row with the same result. Every "within 1e-9" case is a `sum` over DOUBLE values: DuckDB adds doubles in a thread dependent order and its last bits change from run to run, so those are compared with a tolerance. Everything else, including DECIMAL sums and dates, must match byte for byte.

One detail found along the way: DuckDB rounds `avg()` of a DECIMAL differently depending on whether the same query also asks for `sum()` or `count()` of that column (it then reuses the sum and divides in double), and `avg()` of BIGINT differently with and without GROUP BY. sql2bin copies those rules so the last digit matches.

## Measured results

Machine: 4 vCPU Intel Xeon at 2.3 GHz with AVX-512, 15 GB RAM, shared with other jobs (load average shown below each table). TPC-H style data from `scripts/gen_tpch.py`. Every system used 4 threads and read the same CSV files with the same column types. Times are medians of 5 runs (3 at 10 GB) after one warm-up run, so files were in the page cache where they fit; the 10 GB set (13 GB with all tables) does not fully fit in 15 GB of RAM, which affects every system there. "sql2bin run" is only the binary; compile time is listed separately. ClickHouse is ClickHouse 26.12 through chdb 4.5.1 using `file()`, which is clickhouse-local's engine. Postgres 16 first loads the CSV files with `\copy` (time given) and then answers from its tables, so its query column is not comparable as a "query a CSV file" time. Queries are in `bench/queries.sql`; raw data in `bench/results.json`.

### 1 GB (lineitem.csv 1.04 GB, all tables 1.29 GB)

| query | sql2bin compile | sql2bin run | binary | DuckDB | ClickHouse (chdb) | Postgres (after load) |
|---|---|---|---|---|---|---|
| Q1 | 0.90 s | 196 ms | 46 KB | 889 ms | 1.49 s | 1.81 s |
| Q6 | 0.63 s | 124 ms | 26 KB | 713 ms | 1.17 s | 342 ms |
| Q3 | 1.19 s | 271 ms | 46 KB | 980 ms | 1.52 s | 705 ms |
| Q5 | 2.11 s | 256 ms | 70 KB | 921 ms | 1.48 s | 622 ms |
| Q18-like | 0.98 s | 577 ms | 38 KB | 993 ms | 1.29 s | 7.42 s |

Postgres needed 14 s to load the CSV files and 2 s for VACUUM ANALYZE. Load average: sql2bin 2.8, DuckDB 2.5 to 3.1, ClickHouse 3.5 to 5.1, Postgres 4.2 to 5.1.

### 5 GB (lineitem.csv 5.18 GB, all tables 6.42 GB)

| query | sql2bin compile | sql2bin run | binary | DuckDB | ClickHouse (chdb) | Postgres (after load) |
|---|---|---|---|---|---|---|
| Q1 | 0.88 s | 955 ms | 46 KB | 4.48 s | 6.96 s | 7.29 s |
| Q6 | 0.78 s | 594 ms | 26 KB | 3.61 s | 5.16 s | 1.20 s |
| Q3 | 1.12 s | 1.44 s | 46 KB | 4.40 s | 6.61 s | 3.25 s |
| Q5 | 1.64 s | 1.54 s | 70 KB | 4.26 s | 5.93 s | 2.86 s |
| Q18-like | 0.88 s | 3.80 s | 38 KB | 5.06 s | 4.74 s | 19.74 s |

Postgres needed 73 s to load and 9 s for VACUUM ANALYZE. Load average: sql2bin 2.9 to 3.1, DuckDB 3.1 to 3.4, ClickHouse 5.0 to 5.9, Postgres 5.9 to 8.5.

### 10 GB (lineitem.csv 10.45 GB, all tables 12.97 GB)

| query | sql2bin compile | sql2bin run | binary | DuckDB | ClickHouse (chdb) | Postgres (after load) |
|---|---|---|---|---|---|---|
| Q1 | 0.84 s | 2.29 s | 46 KB | 8.81 s | 12.03 s | 12.29 s |
| Q6 | 0.59 s | 1.35 s | 26 KB | 8.21 s | 8.86 s | 1.92 s |
| Q3 | 1.20 s | 2.96 s | 46 KB | 9.34 s | 17.53 s | 6.61 s |
| Q5 | 1.66 s | 3.17 s | 70 KB | 9.20 s | 20.00 s | 6.79 s |
| Q18-like | 0.97 s | 9.51 s | 38 KB | 12.95 s | 14.72 s | 32.24 s |

Postgres needed 144 s to load and 22 s for VACUUM ANALYZE. Load average: sql2bin 3.2 to 3.5, DuckDB 3.3 to 3.5, ClickHouse 3.5 to 4.0, Postgres 4.0 to 4.2.

What the numbers say:

* On a raw CSV, the compiled binary was 3.8 to 6.1 times faster than DuckDB on the scan, filter and aggregate queries (Q1, Q6) and 2.8 to 3.6 times faster on the join queries (Q3, Q5). If you add the compile time (0.6 to 2.1 s), DuckDB is ahead on the 1 GB file for a single run; sql2bin catches up after two to four runs of the same binary, and on the 5 and 10 GB files it is ahead on the first run.
* The high-cardinality group by (Q18-like, 2 to 19 million groups after a join) is the closest case: 1.3 to 1.7 times faster than DuckDB.
* Postgres beats DuckDB on the selective queries once the data is loaded, but loading took far longer than any query.
* ClickHouse and Postgres were measured in an earlier pass with a higher load average than the sql2bin and DuckDB runs, so compare them with care.
* On Parquet DuckDB wins. At SF 1 (200 MB Parquet file, snappy) Q1 took 98 ms with sql2bin against 60 ms with DuckDB, and Q6 36 ms against 29 ms. sql2bin decodes whole column chunks with a plain C snappy decoder and does not skip row groups or pages using statistics.

To reproduce: `python3 scripts/gen_tpch.py 6.4 data/b6.4`, then `python3 bench/run_bench.py 5GB=data/b6.4` (needs `pip install duckdb chdb` and Postgres 16 binaries in `/usr/lib/postgresql/16/bin`).

## Limits

* No NULLs. An empty numeric or date field stops the program with a message. An empty string field is read as an empty string, where DuckDB would read NULL, so `count`, `min` and `count(DISTINCT)` over string columns with empty values differ. Parquet columns that contain nulls are rejected.
* No subqueries, CTEs, UNION, outer joins, cross joins, window functions or `IS NULL`. Only one distinct expression per query in `count(DISTINCT ...)`.
* Join order is a simple heuristic (largest file probes, filtered and smaller tables first). There are no statistics and no cost model.
* A quoted field with a newline inside forces a single-threaded scan of that file, and it is only detected if one appears in the first 4 MB.
* Types are inferred from a sample. A value later in the file that does not fit (more decimal places, a letter in a number column) stops the binary with an error, and `--schema` fixes it.
* `date + INTERVAL` gives a TIMESTAMP at midnight, as in DuckDB, but TIMESTAMP and TIME columns are not supported.
* LIKE without ESCAPE, `substring` and `length` count bytes for `_` and positions, so non-ASCII text can differ from DuckDB there.
* Parquet: flat schemas only, PLAIN, dictionary and RLE boolean encodings; DELTA and BYTE_STREAM_SPLIT encodings, LZ4 and Brotli, INT96 and TIMESTAMP, and decimals wider than 18 digits are not supported.
* The binary is tied to the file layout it was compiled for. It checks the CSV header (or Parquet schema) on start and refuses a file that differs.
* Linux only (mmap, madvise). SIMD paths are for x86-64; other CPUs use the SWAR path, which was tested on x86-64 with `-DSQL2BIN_SWAR` but not on real ARM hardware.
* Compiling takes about a second because of `clang -O3`. For a one-off query on a small file, DuckDB answers before sql2bin finishes compiling.

## Related work

* [DuckDB](https://duckdb.org) is a vectorized interpreter: one engine runs every query, operating on batches of values. It reads CSV and Parquet directly, supports all of SQL, and was the reference for every result here.
* [ClickHouse](https://clickhouse.com) and [chdb](https://github.com/chdb-io/chdb) are vectorized as well and JIT compile some expressions with LLVM.
* [PostgreSQL](https://www.postgresql.org/docs/current/jit.html) can JIT compile expressions and tuple deforming with LLVM, inside the server.
* HyPer ([Neumann, VLDB 2011](https://www.vldb.org/pvldb/vol4/p539-neumann.pdf)) and [Umbra](https://umbra-db.com) compile whole query plans to machine code inside the database. They do not produce a program you can copy and run on its own.
* LegoBase ([Klonatos et al., VLDB 2014](https://www.vldb.org/pvldb/vol7/p853-klonatos.pdf)) and the functional pearl "A SQL to C Compiler in 500 Lines of Code" ([Rompf and Amin, ICFP 2015](https://www.cs.purdue.edu/homes/rompf/papers/rompf-icfp15.pdf)) generate C from SQL. They are research systems and are not packaged as a tool for CSV files.
* Spark's [whole-stage code generation](https://www.databricks.com/blog/2016/05/23/apache-spark-as-a-compiler-joining-a-billion-rows-per-second-on-a-laptop.html) fuses operators into generated JVM code at run time.
* [q](https://github.com/harelba/q), [textql](https://github.com/dinedal/textql), [xsv](https://github.com/BurntSushi/xsv) and [qsv](https://github.com/dathere/qsv) query or slice CSV files from the command line through SQLite or fixed commands, without generating code per query.

## License

MIT, see [LICENSE](LICENSE).
