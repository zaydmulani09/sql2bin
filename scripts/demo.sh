#!/usr/bin/env bash
set -e
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ROOT/target/release:$PATH"
cd "$ROOT/data/b6.4"
Q="SELECT l_shipmode, sum(l_extendedprice) AS revenue FROM 'lineitem.csv' WHERE l_shipdate >= DATE '1995-01-01' GROUP BY l_shipmode ORDER BY 2 DESC"
QD="${Q//\'lineitem.csv\'/lineitem}"
type_line() {
  printf '\033[1;32m$\033[0m '
  local s="$1"
  for ((i = 0; i < ${#s}; i++)); do printf '%s' "${s:$i:1}"; sleep 0.012; done
  printf '\n'
}
clear
type_line "ls -lh lineitem.csv"
ls -lh lineitem.csv | awk '{print $1, $5, $9}'
sleep 1
type_line "sql2bin \"$Q\" -o q"
start=$(date +%s.%N)
sql2bin "$Q" -o q
end=$(date +%s.%N)
printf 'compiled in %.2f s\n' "$(echo "$end - $start" | bc)"
sleep 1.5
SOCK="sql2bin-demo-$$"
tmux -L "$SOCK" -f /dev/null new-session -d -s race -x 100 -y 30 "RACE_SHOW='duckdb: same query on lineitem.csv' python3 $ROOT/scripts/race.py DuckDB 2.0, 4 threads -- python3 $ROOT/scripts/duck_query.py lineitem.csv lineitem \"$QD\"; tmux -L $SOCK wait-for -S d1; sleep 60"
tmux -L "$SOCK" set -g status off
tmux -L "$SOCK" split-window -h -t race "RACE_SHOW='./q --format table' python3 $ROOT/scripts/race.py sql2bin binary ./q, 4 threads -- ./q --format table; tmux -L $SOCK wait-for -S d2; sleep 60"
( tmux -L "$SOCK" wait-for d1; tmux -L "$SOCK" wait-for d2; sleep 4; tmux -L "$SOCK" kill-server ) &
tmux -L "$SOCK" attach -t race || true
wait
clear
type_line "ls -l q"
ls -l q | awk '{print $1, $5, $9}'
sleep 1
type_line "sql2bin --emit-c \"...\" | grep -A16 'void row_0'"
sql2bin --emit-c "$Q" | grep -A16 'void row_0(Ctx'
sleep 4
rm -f q
