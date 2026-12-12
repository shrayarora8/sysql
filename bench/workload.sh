#!/bin/bash
# usage: workload.sh N K [RATE]
# starts N programs, every K-th is the target and the rest are /bin/true
# the target is /bin/date, or with TARGET=curl a curl to a closed local port (the Codecov pattern, harmless)
# with RATE, starts about RATE programs per second instead of as fast as possible
# N=0 means stay idle for 30 seconds
N=$1; K=$2; RATE=$3
if ((N == 0)); then sleep 30; exit; fi
for ((i = 1; i <= N; i++)); do
    if ((i % K == 0)); then
        if [[ $TARGET == curl ]]; then
            curl -s -m 0.2 http://127.0.0.1:9/ > /dev/null
        else
            /bin/date > /dev/null
        fi
    else
        /bin/true
    fi
    if [[ -n $RATE ]] && ((i % 100 == 0)); then
        sleep "$(echo "scale=3; 100 / $RATE" | bc)"
    fi
done
