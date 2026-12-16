#!/usr/bin/env bash
# #25 — Opt-in Profile-Guided Optimization (PGO) helper for Clang/LLVM & Rust ARM64 builds.
# Modes:
#   scripts/build-pgo.sh env-generate [prof_dir]        -> prints CFLAGS/RUSTFLAGS for instrumented build
#   scripts/build-pgo.sh merge [prof_dir] [out]         -> merges Rust .profraw via rustup's llvm-profdata
#   scripts/build-pgo.sh merge-clang [prof_dir] [out]   -> merges Clang .profraw via xcrun llvm-profdata
#   scripts/build-pgo.sh env-use [rust.profdata] [clang.profdata] -> prints CFLAGS/RUSTFLAGS for PGO-optimized build
#   (env-generate writes Clang raw profiles to <prof_dir>/clang and Rust ones to <prof_dir>/rust)
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODE="${1:-help}"
PROF_DIR="${2:-$REPO_ROOT/build/pgo-raw}"
PROF_DATA="${3:-$REPO_ROOT/build/pgo-merged.profdata}"

find_rust_llvm_profdata() {
  local sysroot target candidate
  sysroot="$(rustc --print sysroot 2>/dev/null || true)"
  target="$(rustc -vV 2>/dev/null | awk '/^host:/{print $2}')"
  candidate="$sysroot/lib/rustlib/$target/bin/llvm-profdata"
  if [[ -x "$candidate" ]]; then
    echo "$candidate"
    return 0
  fi
  echo "[pgo] rustup llvm-profdata not found at $candidate (run: rustup component add llvm-tools)" >&2
  return 1
}

case "$MODE" in
  env-generate)
    mkdir -p "$PROF_DIR/clang" "$PROF_DIR/rust"
    echo "export PGO_CFLAGS='-fprofile-generate=$PROF_DIR/clang'"
    echo "export PGO_RUSTFLAGS='-Cprofile-generate=$PROF_DIR/rust'"
    ;;
  merge)
    shopt -s nullglob
    RUST_DIR="$PROF_DIR/rust"
    [[ -d "$RUST_DIR" ]] || RUST_DIR="$PROF_DIR"
    raws=("$RUST_DIR"/*.profraw)
    if [[ ${#raws[@]} -eq 0 ]]; then
      echo "[pgo] no Rust .profraw files found in $RUST_DIR" >&2
      exit 1
    fi
    RUST_PROFDATA="$(find_rust_llvm_profdata)"
    mkdir -p "$(dirname "$PROF_DATA")"
    "$RUST_PROFDATA" merge -output="$PROF_DATA" "${raws[@]}"
    echo "[pgo] merged ${#raws[@]} Rust profiles -> $PROF_DATA"
    ;;
  merge-clang)
    shopt -s nullglob
    CLANG_DIR="$PROF_DIR/clang"
    [[ -d "$CLANG_DIR" ]] || CLANG_DIR="$PROF_DIR"
    raws=("$CLANG_DIR"/*.profraw)
    if [[ ${#raws[@]} -eq 0 ]]; then
      echo "[pgo] no Clang .profraw files found in $CLANG_DIR" >&2
      exit 1
    fi
    CLANG_OUT="${3:-$REPO_ROOT/build/pgo-clang.profdata}"
    mkdir -p "$(dirname "$CLANG_OUT")"
    xcrun llvm-profdata merge -output="$CLANG_OUT" "${raws[@]}"
    echo "[pgo] merged ${#raws[@]} Clang profiles -> $CLANG_OUT"
    ;;
  env-use)
    RUST_DATA="${2:-$PROF_DATA}"
    CLANG_DATA="${3:-$REPO_ROOT/build/pgo-clang.profdata}"
    if [[ ! -f "$RUST_DATA" && ! -f "$CLANG_DATA" ]]; then
      echo "[pgo] profile data not found: $RUST_DATA / $CLANG_DATA" >&2
      exit 1
    fi
    if [[ -f "$CLANG_DATA" ]]; then
      echo "export PGO_CFLAGS='-fprofile-use=$CLANG_DATA -Wno-profile-instr-unprofiled -Wno-profile-instr-out-of-date'"
    fi
    if [[ -f "$RUST_DATA" ]]; then
      echo "export PGO_RUSTFLAGS='-Cprofile-use=$RUST_DATA'"
    fi
    ;;
  *)
    echo "Usage: $0 {env-generate [prof_dir] | merge [prof_dir] [out.profdata] | merge-clang [prof_dir] [out.profdata] | env-use [rust.profdata] [clang.profdata]}" >&2
    exit 2
    ;;
esac
