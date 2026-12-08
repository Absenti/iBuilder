#!/bin/bash
# run-full.sh under a disk guard: the run is killed (and its folder removed) if the free space of the data volume falls under MIN_FREE_GIB (default 8) -- the machine is shared and a
# full Ocarina stage 3 needs ~22 GB at its peak. usage: full-guard.sh NAME [run-full.sh options...]; env as run-full.sh (IBUILDER_BIN), MIN_FREE_GIB
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
NAME=${1:?name}
MIN=${MIN_FREE_GIB:-8}
free_gib() { df -k /System/Volumes/Data | awk 'NR==2 {printf "%d", $4/1048576}'; }
echo "free before: $(free_gib) GiB"
bash "$WT/tools/shaders-ocarina/run-full.sh" "$@" > "$A/$NAME.run.out" 2>&1 &
RUN=$!
LOW=""
while kill -0 $RUN 2>/dev/null; do
  f=$(free_gib)
  if [ "$f" -lt "$MIN" ]; then
    LOW="$f"
    pkill -f "target/agent/docs/games/oot.nup --out $A/docs/$NAME " 2>/dev/null
    pkill -P $RUN 2>/dev/null
    sleep 2
    rm -rf "$A/docs/$NAME"
    break
  fi
  sleep 5
done
wait $RUN 2>/dev/null
[ -n "$LOW" ] && echo "ABORTED: free space fell to ${LOW} GiB (< ${MIN}); $NAME removed"
cat "$A/$NAME.run.out" | tail -30
echo "free after: $(free_gib) GiB"
