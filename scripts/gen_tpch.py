import os
import sys
import duckdb

WORDS = ["furiously", "quickly", "carefully", "blithely", "slyly", "ironic", "final", "pending", "regular", "express",
         "special", "bold", "even", "silent", "unusual", "deposits", "requests", "packages", "accounts", "theodolites",
         "pinto beans", "foxes", "ideas", "instructions", "dependencies", "excuses", "platelets", "asymptotes", "courts", "dolphins"]

NATIONS = [(0, "ALGERIA", 0), (1, "ARGENTINA", 1), (2, "BRAZIL", 1), (3, "CANADA", 1), (4, "EGYPT", 4), (5, "ETHIOPIA", 0),
           (6, "FRANCE", 3), (7, "GERMANY", 3), (8, "INDIA", 2), (9, "INDONESIA", 2), (10, "IRAN", 4), (11, "IRAQ", 4),
           (12, "JAPAN", 2), (13, "JORDAN", 4), (14, "KENYA", 0), (15, "MOROCCO", 0), (16, "MOZAMBIQUE", 0), (17, "PERU", 1),
           (18, "CHINA", 2), (19, "ROMANIA", 3), (20, "SAUDI ARABIA", 4), (21, "VIETNAM", 2), (22, "RUSSIA", 3),
           (23, "UNITED KINGDOM", 3), (24, "UNITED STATES", 1)]
REGIONS = ["AFRICA", "AMERICA", "ASIA", "EUROPE", "MIDDLE EAST"]


def comment(key, salt):
    w = "[" + ",".join("'" + x + "'" for x in WORDS) + "]"
    parts = []
    for i in range(4):
        parts.append(f"list_element({w}, (hash({key}, {salt * 10 + i}) % {len(WORDS)})::INT + 1)")
    sep = f"CASE WHEN hash({key}, {salt}9) % 7 = 0 THEN ', ' WHEN hash({key}, {salt}9) % 11 = 0 THEN ' \"' ELSE ' ' END"
    return f"{parts[0]} || ' ' || {parts[1]} || {sep} || {parts[2]} || ' ' || {parts[3]}"


def gen(sf, out, tables):
    os.makedirs(out, exist_ok=True)
    c = duckdb.connect()
    c.execute("SET preserve_insertion_order=false")
    nsupp = max(int(10000 * sf), 10)
    ncust = max(int(150000 * sf), 10)
    nord = max(int(1500000 * sf), 10)
    npart = max(int(200000 * sf), 10)
    def copy(name, sql):
        if name not in tables:
            return
        path = os.path.join(out, name + ".csv")
        c.execute(f"COPY ({sql}) TO '{path}' (HEADER, DELIMITER ',')")
        print(name, os.path.getsize(path), flush=True)
    copy("region", "SELECT * FROM (VALUES " + ",".join(f"({i}, '{n}', 'region {n.lower()} comment')" for i, n in enumerate(REGIONS)) + ") t(r_regionkey, r_name, r_comment)")
    copy("nation", "SELECT * FROM (VALUES " + ",".join(f"({k}, '{n}', {r}, 'nation {n.lower()}')" for k, n, r in NATIONS) + ") t(n_nationkey, n_name, n_regionkey, n_comment)")
    copy("supplier", f"""SELECT i AS s_suppkey, 'Supplier#' || lpad(i::VARCHAR, 9, '0') AS s_name,
        'addr ' || (hash(i, 1) % 100000)::VARCHAR AS s_address, (hash(i, 2) % 25)::INT AS s_nationkey,
        lpad(((hash(i, 2) % 25) + 10)::VARCHAR, 2, '0') || '-' || (100 + hash(i, 3) % 900)::VARCHAR || '-' || (1000 + hash(i, 4) % 9000)::VARCHAR AS s_phone,
        ((hash(i, 5) % 1099999)::BIGINT - 99999)::DECIMAL(15,2) / 100 AS s_acctbal, {comment('i', 6)} AS s_comment
        FROM range(1, {nsupp + 1}) r(i)""")
    copy("customer", f"""SELECT i AS c_custkey, 'Customer#' || lpad(i::VARCHAR, 9, '0') AS c_name,
        'addr ' || (hash(i, 11) % 100000)::VARCHAR AS c_address, (hash(i, 12) % 25)::INT AS c_nationkey,
        lpad(((hash(i, 12) % 25) + 10)::VARCHAR, 2, '0') || '-' || (100 + hash(i, 13) % 900)::VARCHAR || '-' || (1000 + hash(i, 14) % 9000)::VARCHAR AS c_phone,
        ((hash(i, 15) % 1099999)::BIGINT - 99999)::DECIMAL(15,2) / 100 AS c_acctbal,
        list_element(['AUTOMOBILE','BUILDING','FURNITURE','MACHINERY','HOUSEHOLD'], (hash(i, 16) % 5)::INT + 1) AS c_mktsegment,
        {comment('i', 17)} AS c_comment
        FROM range(1, {ncust + 1}) r(i)""")
    copy("part", f"""SELECT i AS p_partkey,
        list_element({str(WORDS[:20])}, (hash(i, 41) % 20)::INT + 1) || ' ' || list_element({str(WORDS[:20])}, (hash(i, 42) % 20)::INT + 1) AS p_name,
        'Manufacturer#' || (1 + hash(i, 43) % 5)::VARCHAR AS p_mfgr,
        'Brand#' || (1 + hash(i, 43) % 5)::VARCHAR || (1 + hash(i, 44) % 5)::VARCHAR AS p_brand,
        list_element(['STANDARD','SMALL','MEDIUM','LARGE','ECONOMY','PROMO'], (hash(i, 45) % 6)::INT + 1) || ' ' ||
        list_element(['ANODIZED','BURNISHED','PLATED','POLISHED','BRUSHED'], (hash(i, 46) % 5)::INT + 1) || ' ' ||
        list_element(['TIN','NICKEL','BRASS','STEEL','COPPER'], (hash(i, 47) % 5)::INT + 1) AS p_type,
        (1 + hash(i, 48) % 50)::INT AS p_size,
        list_element(['SM','LG','MED','JUMBO','WRAP'], (hash(i, 49) % 5)::INT + 1) || ' ' ||
        list_element(['CASE','BOX','BAG','JAR','PKG','PACK','CAN','DRUM'], (hash(i, 50) % 8)::INT + 1) AS p_container,
        ((90000 + (i % 20001) * 10 + i % 1000)::DECIMAL(15,2) / 100)::DECIMAL(15,2) AS p_retailprice,
        {comment('i', 51)} AS p_comment
        FROM range(1, {npart + 1}) r(i)""")
    c.execute(f"""CREATE TEMP TABLE o AS SELECT i AS o_orderkey, (1 + hash(i, 21) % {ncust})::BIGINT AS o_custkey,
        (DATE '1992-01-01' + (hash(i, 22) % 2405)::INT) AS o_orderdate, (1 + hash(i, 23) % 7)::INT AS nl
        FROM range(1, {nord + 1}) r(i)""")
    c.execute(f"""CREATE TEMP VIEW l AS SELECT o_orderkey AS l_orderkey, (1 + hash(o_orderkey, k, 31) % {npart})::BIGINT AS l_partkey,
        (1 + hash(o_orderkey, k, 32) % {nsupp})::BIGINT AS l_suppkey, k AS l_linenumber,
        (1 + hash(o_orderkey, k, 33) % 50)::BIGINT AS l_quantity,
        (o_orderdate + (1 + hash(o_orderkey, k, 34) % 121)::INT) AS l_shipdate,
        (o_orderdate + (30 + hash(o_orderkey, k, 35) % 61)::INT) AS l_commitdate,
        hash(o_orderkey, k, 36) AS hp, hash(o_orderkey, k, 37) AS hd, hash(o_orderkey, k, 38) AS ht, hash(o_orderkey, k, 39) AS hr,
        o_orderdate
        FROM o, range(1, 8) r(k) WHERE k <= nl""")
    copy("orders", f"""SELECT o_orderkey, o_custkey,
        CASE WHEN o_orderdate + 121 <= DATE '1995-06-17' THEN 'F' WHEN o_orderdate > DATE '1995-06-17' THEN 'O' ELSE 'P' END AS o_orderstatus,
        ((hash(o_orderkey, 24) % 50000000)::BIGINT + 85000)::DECIMAL(15,2) / 100 AS o_totalprice,
        o_orderdate,
        list_element(['1-URGENT','2-HIGH','3-MEDIUM','4-NOT SPECIFIED','5-LOW'], (hash(o_orderkey, 25) % 5)::INT + 1) AS o_orderpriority,
        'Clerk#' || lpad((1 + hash(o_orderkey, 26) % 1000)::VARCHAR, 9, '0') AS o_clerk, 0 AS o_shippriority,
        {comment('o_orderkey', 27)} AS o_comment
        FROM o""")
    copy("lineitem", f"""SELECT l_orderkey, l_partkey, l_suppkey, l_linenumber, l_quantity,
        (l_quantity * (90000 + (l_partkey % 20001) * 10 + l_partkey % 1000)::DECIMAL(15,2) / 100)::DECIMAL(15,2) AS l_extendedprice,
        ((hd % 11)::DECIMAL(15,2) / 100)::DECIMAL(15,2) AS l_discount,
        ((ht % 9)::DECIMAL(15,2) / 100)::DECIMAL(15,2) AS l_tax,
        CASE WHEN l_shipdate + (1 + hr % 30)::INT <= DATE '1995-06-17' THEN (CASE WHEN hr % 2 = 0 THEN 'R' ELSE 'A' END) ELSE 'N' END AS l_returnflag,
        CASE WHEN l_shipdate > DATE '1995-06-17' THEN 'O' ELSE 'F' END AS l_linestatus,
        l_shipdate, l_commitdate, l_shipdate + (1 + hr % 30)::INT AS l_receiptdate,
        list_element(['DELIVER IN PERSON','COLLECT COD','NONE','TAKE BACK RETURN'], (hp % 4)::INT + 1) AS l_shipinstruct,
        list_element(['REG AIR','AIR','RAIL','SHIP','TRUCK','MAIL','FOB'], (hp % 7)::INT + 1) AS l_shipmode,
        {comment('l_orderkey * 8 + l_linenumber', 4)} AS l_comment
        FROM l""")


if __name__ == "__main__":
    sf = float(sys.argv[1])
    out = sys.argv[2]
    tables = sys.argv[3].split(",") if len(sys.argv) > 3 else ["region", "nation", "supplier", "customer", "part", "orders", "lineitem"]
    gen(sf, out, tables)
