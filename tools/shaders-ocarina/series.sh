#!/bin/bash
# a series of cold compiles of Ocarina's own libraries (the first shader_seen names) at several QoS / worker counts, with the load average before each
A=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}/target/agent
IMG=$A/docs/cold/shaders/0400486024DEC000/b-ce42b3f44d72.img
N=$A/names.seen-names.txt
run() { # workers qos count tag
  echo "== $(uptime | sed 's/.*load averages/load/') workers=$1 qos=$2 count=$3"
  "$A/qos/mtlqos" "$IMG" "$N" "$3" "$1" "$2" "$4-$RANDOM" | tail -1
}
case "${1:-all}" in
all)
  run 1 ui-init 24 s1
  run 2 ui-init 32 s2
  run 4 ui-init 48 s4
  run 6 ui-init 48 s6
  run 2 utility 32 u2
  run 2 background 24 b2
  run 4 background 32 b4
  run 1 ui-init 24 s1b
  ;;
prio)  # the service's thread priorities while 2 background workers compile
  "$A/qos/mtlqos" "$IMG" "$N" 16 2 background prio-$RANDOM > "$A/qos/prio.out" 2>&1 &
  p=$!; sleep 4
  for i in 1 2 3; do
    for s in $(pgrep MTLCompilerService); do ps -M -p "$s" | awk -v s="$s" 'NR>1 && $4+0 > 5 {print "service", s, $0}'; done
    sleep 2
  done
  kill $p 2>/dev/null; wait $p 2>/dev/null
  "$A/qos/mtlqos" "$IMG" "$N" 16 2 ui-init prio-$RANDOM > "$A/qos/prio2.out" 2>&1 &
  p=$!; sleep 4
  for i in 1 2 3; do
    for s in $(pgrep MTLCompilerService); do ps -M -p "$s" | awk -v s="$s" 'NR>1 && $4+0 > 5 {print "service-ui", s, $0}'; done
    sleep 2
  done
  wait $p; tail -1 "$A/qos/prio2.out"
  ;;
esac
