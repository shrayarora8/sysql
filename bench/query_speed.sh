#!/bin/bash
# usage: query_speed.sh N
# SysQL and osquery record the same job (N programs at 1,500 per second, 20 of them curl, a rate where
# osquery keeps everything), then each answers the same three questions. Each query: 1 warm-up, then
# the median of 10 runs. Start-up (a query that touches no data) is measured too and subtracted.
# Before timing, osquery is restarted with auditing off on the same database, so the queries
# (which start programs themselves) don't add events to what it is searching.
# appends to query_speed.csv
B=$(cd "$(dirname "$0")" && pwd)
S=~/sysql-target/release/sysql
O=/tmp/osq
OUT=${OUT:-$B/query_speed.csv}
N=$1; K=$((N / 20)); RATE=1500
FOR=$((2 * N / RATE + 30))   # the job runs slower than RATE, so leave room
[[ -f $OUT ]] || echo "events,tool,question,median_ms,startup_ms,minus_startup_ms,rows,skipped" > "$OUT"

ALL=$(mktemp -d); FIL=$(mktemp -d); EMPTY=$(mktemp -d)
sudo pkill -x osqueryd; sudo rm -rf $O; mkdir -p $O; echo "{}" > $O/conf.json
F="--database_path=$O/db --extensions_socket=$O/sock --pidfile=$O/pid --config_path=$O/conf.json --logger_plugin=filesystem --logger_path=$O --disable_events=false --events_max=1000000 --events_expiry=86400"
sudo osqueryd $F --disable_audit=false --audit_allow_config=true --audit_allow_process_events=true --audit_backlog_limit=65536 --verbose > $O/out.txt 2>&1 &
until sudo grep -q "Enabling audit rules for the process_events" $O/out.txt 2>/dev/null; do sleep 0.1; done
sleep 3
(cd "$ALL" && $S "RECORD processes FOR $FOR" > /dev/null 2> rec.err) &
R1=$!
(cd "$FIL" && $S "RECORD processes WHERE name = 'curl' FOR $FOR" > /dev/null 2> rec.err) &
R2=$!
until grep -q Attached "$ALL/rec.err" 2>/dev/null && grep -q Attached "$FIL/rec.err" 2>/dev/null; do sleep 0.05; done
TARGET=curl "$B/workload.sh" "$N" "$K" "$RATE"
wait $R1 $R2
sleep 3
sudo pkill -x osqueryd; while pgrep -x osqueryd > /dev/null; do sleep 0.2; done
sudo osqueryd $F --disable_audit=true --verbose > $O/out2.txt 2>&1 &
until sudo osqueryi --connect $O/sock "select 1;" > /dev/null 2>&1; do sleep 0.2; done

START=$(head -1 "$ALL/history.txt" | cut -d' ' -f1)
BEFORE=$((START - 3600))   # an hour before watching started
SQ=("SELECT time, pid, user FROM processes WHERE name = 'curl'"
    "SELECT name, COUNT(*) FROM processes GROUP BY name ORDER BY count DESC LIMIT 5"
    "SELECT time, pid, user FROM processes WHERE name = 'curl' AND time < $BEFORE")
OQ=("SELECT time, pid, uid FROM process_events WHERE path = '/usr/bin/curl';"
    "SELECT path, COUNT(*) AS c FROM process_events GROUP BY path ORDER BY c DESC LIMIT 5;"
    "SELECT time, pid, uid FROM process_events WHERE path = '/usr/bin/curl' AND time < $BEFORE;")

sq() { (cd "$1" && $S "$2"); }
oq() { sudo osqueryi --connect $O/sock --csv "$1" | grep -v '^Connected'; }
now_us() { local t=${EPOCHREALTIME/./}; echo $((10#$t)); }
us() { local s e; s=$(now_us); "$@" > /dev/null 2>&1; e=$(now_us); echo $((e - s)); }
median() { sort -n | awk '{a[NR] = $1} END {printf "%d\n", (NR % 2 ? a[(NR + 1) / 2] : (a[NR / 2] + a[NR / 2 + 1]) / 2)}'; }
timed() { "$@" > /dev/null 2>&1; for _ in $(seq 10); do us "$@"; done | median; }
ms() { awk -v u="$1" 'BEGIN {printf "%.1f", u / 1000}'; }
put() { echo "$N,$1,$2,$(ms "$3"),$(ms "$4"),$(ms $(($3 - $4))),$5,$6" | tee -a "$OUT"; }

SYSQL_START=$(timed sq "$EMPTY" "SELECT COUNT(*) FROM processes")
OSQ_START=$(timed oq "select 1;")
ANS=${OUT%.csv}_answers_$N.txt; : > "$ANS"
for i in 0 1 2; do
    for dir in "$FIL" "$ALL"; do
        [[ $dir == "$FIL" && $i == 1 ]] && continue   # the filtered log only has curls
        tool=sysql_all; [[ $dir == "$FIL" ]] && tool=sysql_filtered
        out=$(sq "$dir" "${SQ[$i]}" 2>&1)
        rows=$(grep -o '([0-9]* rows\?)' <<< "$out" | tr -dc 0-9)
        skipped=no; grep -q "answered without reading" <<< "$out" && skipped=yes
        echo "== $tool Q$((i + 1))" >> "$ANS"; tail -12 <<< "$out" >> "$ANS"
        put "$tool" "Q$((i + 1))" "$(timed sq "$dir" "${SQ[$i]}")" "$SYSQL_START" "$rows" "$skipped"
    done
    out=$(oq "${OQ[$i]}" 2> /dev/null)
    echo "== osquery Q$((i + 1))" >> "$ANS"; head -8 <<< "$out" >> "$ANS"
    put osquery "Q$((i + 1))" "$(timed oq "${OQ[$i]}")" "$OSQ_START" "$(($(wc -l <<< "$out") - 1))" no
done
sudo pkill -x osqueryd
rm -rf "$ALL" "$FIL" "$EMPTY"
