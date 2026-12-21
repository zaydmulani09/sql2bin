import random
import sys

L_INT = ["l_orderkey", "l_partkey", "l_suppkey", "l_linenumber", "l_quantity"]
L_DEC = ["l_extendedprice", "l_discount", "l_tax"]
L_STR = ["l_returnflag", "l_linestatus", "l_shipinstruct", "l_shipmode", "l_comment"]
L_DATE = ["l_shipdate", "l_commitdate", "l_receiptdate"]

L_GROUP = [
    "l_returnflag", "l_linestatus", "l_shipmode", "l_shipinstruct", "l_linenumber", "year(l_shipdate)", "month(l_receiptdate)",
    "extract(year FROM l_commitdate)", "CASE WHEN l_quantity < 25 THEN 'low' ELSE 'high' END", "l_discount", "l_tax",
    "substring(l_shipmode, 1, 2)", "l_quantity // 10", "lower(l_returnflag)", "l_returnflag || l_linestatus",
    "CAST(l_linenumber AS VARCHAR)", "l_linenumber % 3", "date_part('quarter', l_shipdate)", "l_receiptdate - l_shipdate",
    "CASE l_shipmode WHEN 'AIR' THEN 1 WHEN 'RAIL' THEN 2 ELSE 3 END", "l_shipdate > DATE '1995-06-17'",
    "length(l_shipinstruct)", "upper(substr(l_comment, 1, 1))",
]
O_GROUP = ["o_orderstatus", "o_orderpriority", "year(o_orderdate)", "o_shippriority", "month(o_orderdate)"]
C_GROUP = ["c_mktsegment", "c_nationkey"]
N_GROUP = ["n_name", "n_regionkey"]
P_GROUP = ["p_mfgr", "p_brand", "p_size % 7", "substring(p_type, 1, 5)", "p_container"]

L_AGG_ARGS_NUM = [
    "l_quantity", "l_extendedprice", "l_discount", "l_tax", "l_extendedprice * (1 - l_discount)", "l_quantity * l_tax",
    "l_extendedprice + l_tax", "CASE WHEN l_shipmode = 'AIR' THEN l_extendedprice ELSE 0 END", "abs(l_discount - 0.05)",
    "round(l_extendedprice, 1)", "floor(l_extendedprice)", "l_receiptdate - l_shipdate", "l_orderkey % 100",
    "l_quantity * 2 - l_linenumber", "greatest(l_quantity, 20)", "least(l_tax, l_discount)",
    "CAST(l_quantity AS DECIMAL(10,2)) * 1.5", "-l_quantity", "l_partkey",
]
L_AGG_ARGS_DBL = ["l_quantity / 3", "CAST(l_extendedprice AS DOUBLE)", "l_discount * 1e0"]
L_MINMAX = L_INT + L_DEC + L_STR + L_DATE + ["substring(l_comment, 3, 4)", "l_shipdate + 7", "CAST(l_shipdate AS VARCHAR)"]
O_AGG = ["o_totalprice", "o_shippriority", "o_custkey"]
C_AGG = ["c_acctbal", "c_custkey"]
P_AGG = ["p_retailprice", "p_size"]

MODES = ["MAIL", "SHIP", "AIR", "RAIL", "TRUCK", "FOB", "REG AIR"]
INSTR = ["DELIVER IN PERSON", "COLLECT COD", "NONE", "TAKE BACK RETURN"]
WORDS = ["furiously", "quickly", "carefully", "ironic", "final", "pending", "regular", "special", "deposits", "requests"]


def rdate(r):
    y = r.randint(1992, 1998)
    m = r.randint(1, 12)
    d = r.randint(1, 28)
    return f"DATE '{y:04d}-{m:02d}-{d:02d}'"


def pred_l(r):
    k = r.randint(0, 19)
    if k == 0:
        return f"l_quantity {r.choice(['<', '<=', '>', '>=', '=', '<>'])} {r.randint(1, 50)}"
    if k == 1:
        return f"l_discount BETWEEN 0.0{r.randint(0, 5)} AND 0.0{r.randint(5, 9)}"
    if k == 2:
        return f"l_shipdate {r.choice(['<', '>=', '>'])} {rdate(r)}"
    if k == 3:
        a = r.sample(MODES, r.randint(1, 3))
        return f"l_shipmode {r.choice(['IN', 'NOT IN'])} (" + ", ".join(f"'{x}'" for x in a) + ")"
    if k == 4:
        w = r.choice(WORDS)
        return f"l_comment {r.choice(['LIKE', 'NOT LIKE'])} '{r.choice(['%' + w + '%', w + '%', '%' + w, '%' + w[:3] + '_' + w[4:] + '%'])}'"
    if k == 5:
        return "l_commitdate < l_receiptdate"
    if k == 6:
        return f"l_extendedprice > {r.randint(1000, 90000)}.{r.randint(0, 99):02d}"
    if k == 7:
        return f"l_returnflag = '{r.choice('ARN')}'"
    if k == 8:
        return f"(l_tax = 0.0{r.randint(0, 8)} OR l_linenumber = {r.randint(1, 7)})"
    if k == 9:
        return f"NOT (l_shipinstruct = '{r.choice(INSTR)}')"
    if k == 10:
        return f"l_quantity * 2 + l_linenumber > {r.randint(10, 100)}"
    if k == 11:
        return f"year(l_shipdate) = {r.randint(1992, 1998)}"
    if k == 12:
        return f"l_receiptdate - l_shipdate {r.choice(['<', '>'])} {r.randint(1, 30)}"
    if k == 13:
        return f"l_shipdate BETWEEN {rdate(r)} AND {rdate(r)}"
    if k == 14:
        return f"l_extendedprice * (1 - l_discount) < {r.randint(1000, 50000)}"
    if k == 15:
        return f"l_shipdate < DATE '1995-01-01' + INTERVAL '{r.randint(1, 12)}' MONTH"
    if k == 16:
        return f"CASE WHEN l_quantity > 30 THEN l_discount ELSE l_tax END > 0.04"
    if k == 17:
        return f"length(l_comment) > {r.randint(20, 50)}"
    if k == 18:
        return f"l_orderkey % {r.randint(2, 9)} = 0"
    return f"l_linestatus <> '{r.choice('OF')}'"


def pred_o(r):
    k = r.randint(0, 3)
    if k == 0:
        return f"o_orderdate >= {rdate(r)}"
    if k == 1:
        return f"o_orderpriority IN ('1-URGENT', '{r.choice(['2-HIGH', '3-MEDIUM', '5-LOW'])}')"
    if k == 2:
        return f"o_totalprice < {r.randint(1000, 500000)}"
    return f"o_orderstatus = '{r.choice('FOP')}'"


def agg(r, num_args, minmax):
    k = r.randint(0, 9)
    if k == 0:
        return "count(*)"
    if k == 1:
        return f"count({r.choice(minmax)})"
    if k in (2, 3, 4):
        return f"sum({r.choice(num_args)})"
    if k == 5:
        return f"avg({r.choice(num_args)})"
    if k == 6:
        return f"min({r.choice(minmax)})"
    if k == 7:
        return f"max({r.choice(minmax)})"
    if k == 8:
        return f"count(DISTINCT {r.choice(['l_returnflag', 'l_linenumber', 'l_shipmode', 'l_suppkey', 'l_quantity'])})"
    return f"sum({r.choice(num_args)}) - min({r.choice(num_args)})"


def gen_query(r, joins_ok=True):
    shape = r.random()
    tables = ["lineitem"]
    conds = []
    groups = list(L_GROUP)
    num_args = list(L_AGG_ARGS_NUM)
    minmax = list(L_MINMAX)
    if joins_ok and shape < 0.25:
        tables.append("orders")
        conds.append("l_orderkey = o_orderkey")
        groups += O_GROUP
        num_args += O_AGG
        minmax += O_AGG + ["o_orderdate", "o_clerk"]
        if r.random() < 0.4:
            conds.append(pred_o(r))
        if r.random() < 0.4:
            tables.append("customer")
            conds.append("o_custkey = c_custkey")
            groups += C_GROUP
            num_args += C_AGG
            if r.random() < 0.5:
                tables.append("nation")
                conds.append("c_nationkey = n_nationkey")
                groups += N_GROUP
    elif joins_ok and shape < 0.32:
        tables.append("part")
        conds.append(r.choice(["l_partkey = p_partkey", "p_partkey = l_partkey"]))
        groups += P_GROUP
        num_args += P_AGG
        minmax += ["p_name", "p_type"]
    for _ in range(r.choice([0, 1, 1, 2, 2, 3])):
        conds.append(pred_l(r))
    kind = r.random()
    if kind < 0.12:
        cols = r.sample(L_INT + L_DEC + L_STR[:4] + L_DATE, r.randint(1, 4))
        if len(tables) > 1 and r.random() < 0.5:
            cols.append(r.choice(["o_orderdate", "o_totalprice", "p_brand", "o_orderpriority"][:2] if "orders" in tables else ["p_brand", "p_size"]))
        exprs = cols[:]
        if r.random() < 0.5:
            exprs.append(r.choice(["l_extendedprice * l_discount", "l_quantity + 1", "upper(l_shipmode)", "l_shipdate + 1", "CAST(l_quantity AS DOUBLE) / 7"]))
        sel = ", ".join(f"{e} AS c{i}" for i, e in enumerate(exprs))
        order = ", ".join(str(i + 1) + r.choice(["", " DESC"]) for i in range(len(exprs)))
        q = f"SELECT {sel} FROM {', '.join(tables)}"
        if conds:
            q += " WHERE " + " AND ".join(conds)
        q += f" ORDER BY {order} LIMIT {r.randint(1, 50)}"
        return q
    if kind < 0.18:
        g = r.sample(groups, r.randint(1, 3))
        sel = ", ".join(f"{e} AS c{i}" for i, e in enumerate(g))
        q = f"SELECT DISTINCT {sel} FROM {', '.join(tables)}"
        if conds:
            q += " WHERE " + " AND ".join(conds)
        if r.random() < 0.5:
            q += " ORDER BY " + ", ".join(str(i + 1) for i in range(len(g)))
        return q
    ng = 0 if kind < 0.28 else r.randint(1, 3)
    g = r.sample(groups, ng)
    aggs = []
    distinct_arg = None
    for _ in range(r.randint(1, 4)):
        a = agg(r, num_args, minmax)
        if "DISTINCT" in a:
            arg = a[a.index("DISTINCT") + 9:-1]
            if distinct_arg is None:
                distinct_arg = arg
            a = f"count(DISTINCT {distinct_arg})"
        aggs.append(a)
    if r.random() < 0.15:
        aggs.append(f"sum({r.choice(L_AGG_ARGS_DBL)})")
    exprs = g + aggs
    if r.random() < 0.2 and aggs and aggs[0].startswith(("count", "sum")):
        exprs.append(f"{aggs[0]} * 2")
    sel = ", ".join(f"{e} AS c{i}" for i, e in enumerate(exprs))
    q = f"SELECT {sel} FROM {', '.join(tables)}"
    if conds:
        q += " WHERE " + " AND ".join(conds)
    if g:
        if r.random() < 0.5:
            q += " GROUP BY " + ", ".join(str(i + 1) for i in range(len(g)))
        else:
            q += " GROUP BY " + ", ".join(g)
        if r.random() < 0.25:
            q += r.choice([f" HAVING count(*) > {r.randint(1, 1000)}", f" HAVING sum(l_quantity) > {r.randint(100, 100000)}", " HAVING min(l_discount) < 0.05"])
    if r.random() < 0.7 or (g and r.random() < 0.3):
        order = ", ".join(str(i + 1) + r.choice(["", " DESC"]) for i in range(len(exprs)))
        q += f" ORDER BY {order}"
        if r.random() < 0.3:
            q += f" LIMIT {r.randint(1, 20)}"
    return q


if __name__ == "__main__":
    seed = int(sys.argv[1]) if len(sys.argv) > 1 else 1
    n = int(sys.argv[2]) if len(sys.argv) > 2 else 10
    r = random.Random(seed)
    for _ in range(n):
        print(gen_query(r) + ";")
