import subprocess
import sys

import duckdb

path, table, query = sys.argv[1], sys.argv[2], sys.argv[3]
cols = []
for line in subprocess.run(["sql2bin", "schema", path], capture_output=True, text=True, check=True).stdout.splitlines():
    if line.startswith("  "):
        cols.append(line.split(None, 1))
spec = "{" + ", ".join(f"'{n}': '{t.strip()}'" for n, t in cols) + "}"
con = duckdb.connect()
con.execute("SET threads=4")
con.execute(f"CREATE VIEW {table} AS SELECT * FROM read_csv('{path}', columns={spec}, header=true, auto_detect=false)")
con.sql(query).show()
