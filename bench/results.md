### 1GB (lineitem.csv 1.04 GB, all tables 1.29 GB)

| query | sql2bin compile | sql2bin run | binary | DuckDB | ClickHouse (chdb) | Postgres (after load) |
|---|---|---|---|---|---|---|
| Q1 | 0.90 s | 196 ms | 46 KB | 889 ms | 1.49 s | 1.81 s |
| Q6 | 0.63 s | 124 ms | 26 KB | 713 ms | 1.17 s | 342 ms |
| Q3 | 1.19 s | 271 ms | 46 KB | 980 ms | 1.52 s | 705 ms |
| Q5 | 2.11 s | 256 ms | 70 KB | 921 ms | 1.48 s | 622 ms |
| Q18-like | 0.98 s | 577 ms | 38 KB | 993 ms | 1.29 s | 7.42 s |

Postgres needed 14 s to COPY the CSV files in and 2 s for VACUUM ANALYZE before the first query.
Load average during each system's runs: sql2bin 2.75-2.52, duckdb 2.52-3.09, clickhouse 3.54-5.12, postgres 5.12-4.23.

### 5GB (lineitem.csv 5.18 GB, all tables 6.42 GB)

| query | sql2bin compile | sql2bin run | binary | DuckDB | ClickHouse (chdb) | Postgres (after load) |
|---|---|---|---|---|---|---|
| Q1 | 0.88 s | 955 ms | 46 KB | 4.48 s | 6.96 s | 7.29 s |
| Q6 | 0.78 s | 594 ms | 26 KB | 3.61 s | 5.16 s | 1.20 s |
| Q3 | 1.12 s | 1.44 s | 46 KB | 4.40 s | 6.61 s | 3.25 s |
| Q5 | 1.64 s | 1.54 s | 70 KB | 4.26 s | 5.93 s | 2.86 s |
| Q18-like | 0.88 s | 3.80 s | 38 KB | 5.06 s | 4.74 s | 19.74 s |

Postgres needed 73 s to COPY the CSV files in and 9 s for VACUUM ANALYZE before the first query.
Load average during each system's runs: sql2bin 2.92-3.14, duckdb 3.14-3.38, clickhouse 5.03-5.87, postgres 5.87-8.53.

### 10GB (lineitem.csv 10.45 GB, all tables 12.97 GB)

| query | sql2bin compile | sql2bin run | binary | DuckDB | ClickHouse (chdb) | Postgres (after load) |
|---|---|---|---|---|---|---|
| Q1 | 0.84 s | 2.29 s | 46 KB | 8.81 s | 12.03 s | 12.29 s |
| Q6 | 0.59 s | 1.35 s | 26 KB | 8.21 s | 8.86 s | 1.92 s |
| Q3 | 1.20 s | 2.96 s | 46 KB | 9.34 s | 17.53 s | 6.61 s |
| Q5 | 1.66 s | 3.17 s | 70 KB | 9.20 s | 20.00 s | 6.79 s |
| Q18-like | 0.97 s | 9.51 s | 38 KB | 12.95 s | 14.72 s | 32.24 s |

Postgres needed 144 s to COPY the CSV files in and 22 s for VACUUM ANALYZE before the first query.
Load average during each system's runs: sql2bin 3.19-3.45, duckdb 3.45-3.32, clickhouse 3.50-3.99, postgres 3.99-4.18.

