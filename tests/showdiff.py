import sys
sys.path.insert(0, 'tests')
import difftest as d
env = d.Env(d.tpch_tables(sys.argv[1]))
qs = d.load_sql(sys.argv[2])
for i in map(int, sys.argv[3:]):
    e = env.duck(qs[i]); g = env.s2b(qs[i])
    print(i, qs[i][:400])
    er, gr = e[1], g[1]
    if 'ORDER BY' not in qs[i].upper():
        er = sorted(er); gr = sorted(gr)
    n = 0
    for a, b in zip(er, gr):
        for k, (x, y) in enumerate(zip(a, b)):
            if x != y and n < 2:
                print('   col', k, 'duck', x, 'ours', y); n += 1
