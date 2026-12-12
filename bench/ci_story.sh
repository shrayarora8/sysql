#!/bin/bash
# usage: ci_story.sh [REPS]
# A stand-in CI job starts many short programs with 20 curls hidden inside (the Codecov pattern).
# For each watcher: did it catch every curl, how much CPU did it use, and how long did the job take?
#   normal job: 10,000 programs at 500 per second     busy job: 100,000 programs as fast as possible
# appends to ci_story.csv
B=$(cd "$(dirname "$0")" && pwd)
source "$B/common.sh"
S=~/sysql-target/release/sysql
O=/tmp/osq
OUT=$B/ci_story.csv
[[ -n $SMALL ]] && OUT=/tmp/ci_story_small.csv
REPS=${1:-3}
export TARGET=curl
[[ -f $OUT ]] || echo "job,watcher,rep,record_cpu_s,job_s,curls_found,curls_expected,true_found,true_expected" > "$OUT"

job() { /usr/bin/time -f "%e" -o "$1" "$B/workload.sh" $ARGS; }

nobody() {
    local D; D=$(mktemp -d)
    job "$D/t"
    echo "0,$(cat "$D/t"),,"
    rm -rf "$D"
}

# $1 is the RECORD statement; prints cpu,job time,curls,trues
sysql_watch() {
    local D SY BPF C0 C1 curls trues
    D=$(mktemp -d); cd "$D" || exit 1
    $S "$1" > rec.out 2> rec.err &
    SY=$!
    until grep -q Attached rec.err 2>/dev/null; do sleep 0.02; done
    BPF=$(pgrep -n -x bpftrace)
    C0=$(cpu_ns $BPF $SY)
    job "$D/t"
    sleep "$W"
    [[ -d /proc/$BPF ]] || echo "warning: recording ended before measurement" >&2
    C1=$(cpu_ns $BPF $SY)
    wait $SY
    if [[ -f counts.log ]]; then
        curls=$(awk -F'\t' '$4 == "name = curl" {print $5}' counts.log)
        trues=$(awk -F'\t' '$4 == "name = true" {print $5}' counts.log)
    else
        curls=$(grep -c ' curl$' events.log)
        trues=""
    fi
    echo "$(sec $((C1 - C0))),$(cat t),${curls:-0},$trues"
    cd / && rm -rf "$D"
}

# $1 is on or off, for osquery's watchdog (its own CPU limiter)
osquery_watch() {
    local extra="" PIDS C0 C1 curls trues
    [[ $1 == off ]] && extra=--disable_watchdog
    sudo rm -rf $O; mkdir -p $O; echo "{}" > $O/conf.json
    sudo osqueryd --ephemeral --database_path=$O/db --extensions_socket=$O/sock --pidfile=$O/pid \
        --config_path=$O/conf.json --logger_plugin=filesystem --logger_path=$O --disable_events=false \
        --disable_audit=false --audit_allow_config=true --audit_allow_process_events=true \
        --audit_backlog_limit=65536 --events_max=1000000 --events_expiry=3600 $extra --verbose > $O/out.txt 2>&1 &
    until sudo grep -q "Enabling audit rules for the process_events" $O/out.txt 2>/dev/null; do sleep 0.1; done
    sleep 3
    PIDS=$(pgrep -x osqueryd | tr '\n' ' ')
    C0=$(cpu_ns $PIDS)
    job $O/t
    sleep "$W"
    C1=$(cpu_ns $PIDS)
    q() { sudo osqueryi --connect $O/sock --csv "$1" 2> /dev/null | tail -1; }
    curls=$(q "select count(*) from process_events where path = '/usr/bin/curl';")
    # /bin/true is a link, and osquery records where it points
    trues=$(q "select count(*) from process_events where path like '%/gnutrue' or path like '%/true';")
    sudo pkill -x osqueryd; while pgrep -x osqueryd > /dev/null; do sleep 0.2; done
    echo "$(sec $((C1 - C0))),$(cat $O/t),$curls,$trues"
}

for rep in $(seq "$REPS"); do
    for name in normal busy; do
        if [[ $name == normal ]]; then ARGS="10000 500 500"; N=10000; K=500; else ARGS="100000 5000"; N=100000; K=5000; fi
        # SMALL=1 is a quick check of the script itself
        [[ -n $SMALL ]] && { N=$((N / 20)); K=$((K / 20)); ARGS="$N $K"; }
        W=$(drain_wait $N)
        if [[ $name == normal ]]; then EST=$((N / 500)); else EST=$((N / 3000)); fi
        FOR=$((EST * 2 + W + 6))
        row() { local r; r=$("${@:2}"); IFS=, read -r cpu t c tr <<< "$r"; echo "$name,$1,$rep,$cpu,$t,$c,$((N / K)),$tr,$((N - N / K))" | tee -a "$OUT"; }
        row nobody nobody
        row sysql_filter sysql_watch "RECORD processes WHERE name = 'curl' FOR $FOR"
        row sysql_count sysql_watch "RECORD COUNT(*) FROM processes GROUP BY name FOR $FOR"
        row osquery osquery_watch on
        [[ $name == busy ]] && row osquery_no_watchdog osquery_watch off
    done
done
