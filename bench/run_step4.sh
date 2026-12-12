#!/bin/bash
# the two Step 4 benchmarks: the CI story (3 repetitions) and query speed at 10,000 and 100,000 events
B=$(cd "$(dirname "$0")" && pwd)
"$B/ci_story.sh" 3
"$B/query_speed.sh" 10000
"$B/query_speed.sh" 100000
echo "done"
