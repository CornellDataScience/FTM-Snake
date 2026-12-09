#!/bin/bash
# Local benchmark: release server + netem + one steering bot + headless-Chrome player.
#   tools/bench.sh <seconds> "<query>" "<netem args>" [server flags...]
# e.g. tools/bench.sh 60 "predict=1" "--sd 16" --PAXOS --nodes 5 --width 45 --height 45 --apples 20
cd "$(dirname "$0")/.."
SECS=$1; QUERY=$2; NETEM=$3; shift 3
FLAGS=${@:---PAXOS --nodes 5 --width 45 --height 45 --apples 20}
SNAKE_BIND_ADDRESS=127.0.0.1:18080 ./target/release/server $FLAGS > /tmp/bench-server.log 2>&1 & SP=$!
node tools/netem.mjs 18081 127.0.0.1:18080 $NETEM > /tmp/bench-netem.log 2>&1 & NP=$!
sleep 1
(sleep 3; node tools/lagbot.mjs ws://127.0.0.1:18080 1 $((SECS + 5)) > /tmp/bench-bot.log 2>&1) & BP=$!
node tools/lagbrowser.mjs 127.0.0.1:18081 "$SECS" "$QUERY"
kill $SP $NP $BP 2>/dev/null; wait 2>/dev/null
