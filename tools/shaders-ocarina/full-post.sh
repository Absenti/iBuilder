#!/bin/bash
# after a full run: the sha256 of the library and of the tables without their time-stamp line, in $A/NAME.sha; then (DELETE=1) the run's folder goes (it holds an 11 GB library)
# usage: full-post.sh NAME   (the run folder is target/agent/docs/NAME)
WT=${IBNX_ROOT:?set IBNX_ROOT to the iBuilderNX checkout}
A=$WT/target/agent
NAME=${1:?name}
P=$A/docs/$NAME/shaders/0400486024DEC000
{
  echo "image $(shasum -a 256 "$P"/b-ce42b3f44d72.img | cut -d' ' -f1) $(stat -f %z "$P"/b-ce42b3f44d72.img) bytes"
  for t in c1_full.tsv cb_extent.tsv; do
    echo "$t $(tail -n +2 "$P/$t" | shasum -a 256 | cut -d' ' -f1)"
  done
  echo "files $(ls "$P" | wc -l)"
} | tee "$A/$NAME.sha"
[ -z "${DELETE:-}" ] || { rm -rf "$A/docs/$NAME"; df -h / | tail -1; }
