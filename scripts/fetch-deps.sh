#!/usr/bin/env bash
# scripts/fetch-deps.sh [device|simulator|all] [--ipa <path-or-url>] -- fetch and prepare every external dependency so a fresh clone of
# this repository can build the IPA (`scripts/package-ipa.sh device|simulator`) with no private checkout or scripts/local.env.
#
# Everything downloaded or built lands under gitignored folders (target/deps/, target/spvc/, target/glslang/, dist/host/, dist/font/).
# Every upstream archive is verified by SHA-256 before unpacking. Re-running skips anything already in place.
#
# What this prepares:
#   1. zsign v1.1.3 (MIT, zhlynn/zsign) + app/patches/zsign-inapp.patch       -> target/deps/zsign/
#   2. OpenSSL 3.6.5000 XCFramework (krzyzanowskim/OpenSSL)                  -> target/deps/OpenSSL.xcframework/
#   3. zstd v1.5.7 (BSD-3-Clause, facebook/zstd)                             -> target/deps/zstd/
#   4. SPIRV-Cross f11ba9f (Apache-2.0, KhronosGroup/SPIRV-Cross)            -> target/spvc/ (scripts/build-spvc.sh)
#   5. glslang 16.6.0 (KhronosGroup/glslang)                                 -> target/glslang/ (scripts/build-glslang.sh)
#   6. Engine source tree (LNPANDY/NX2Apple + seedds/nxnative at the pin in  -> target/deps/engine/
#      sidestore/engine-pin.env): game tables, host sources, Ryujinx shader translator
#   7. Prebuilt engine host + freely licensed shared fonts (from the latest  -> dist/host/host-prebuilt-loadable-ios.dylib
#      GitHub release IPA, or a local/remote --ipa <path-or-url>)               dist/font/*.ttf
#
# --app-only stops after step 5: the engine half (host, engine data, fonts) comes from scripts/fetch-engine-inputs.sh instead (.github/workflows/build-ipa.yml).
#
# Environment overrides:
#   DEPS_DIR      destination for downloaded sources (default <repo>/target/deps)
#   RELEASE_REPO  GitHub owner/repo for the release IPA (default Absenti/iBuilder)
#   HOST_IPA      local path or HTTPS URL to an iBuilderNX .ipa (same as --ipa)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEPS="${DEPS_DIR:-$ROOT/target/deps}"
DL="$DEPS/dl"
RELEASE_REPO="${RELEASE_REPO:-Absenti/iBuilder}"
HOST_IPA="${HOST_IPA:-}"
KIND="device"
APP_ONLY=0

while [ $# -gt 0 ]; do
  case "$1" in
    device|simulator|all) KIND="$1" ;;
    --app-only) APP_ONLY=1 ;;
    --ipa)
      shift
      [ $# -gt 0 ] || { echo "usage: $0 [device|simulator|all] [--app-only] [--ipa <path-or-url>]" >&2; exit 2; }
      HOST_IPA="$1" ;;
    -h|--help)
      sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "usage: $0 [device|simulator|all] [--app-only] [--ipa <path-or-url>]" >&2; exit 2 ;;
  esac
  shift
done

say()  { printf '\033[1m[fetch-deps] %s\033[0m\n' "$*" >&2; }
warn() { printf '\033[33m[fetch-deps] WARNING: %s\033[0m\n' "$*" >&2; }
die()  { printf '\033[31m[fetch-deps] FAIL: %s\033[0m\n' "$*" >&2; exit 1; }

for tool in curl git python3 tar unzip patch cmake shasum; do
  command -v "$tool" >/dev/null || die "missing required tool: $tool"
done

mkdir -p "$DEPS" "$DL"

fetch_pinned() { # <filename> <url> <expected-sha256>
  local file="$DL/$1" url="$2" want="$3" got
  if [ ! -f "$file" ]; then
    say "downloading $1"
    curl -fsSL --retry 3 -o "$file.part" "$url" && mv "$file.part" "$file" || die "failed to download $url"
  fi
  got="$(shasum -a 256 "$file" | cut -d' ' -f1)"
  [ "$got" = "$want" ] || die "$file has sha256 $got, expected $want (delete $file and retry)"
}

# ---- 1. zsign v1.1.3 + MIT in-memory / dylib-entitlements patch
ZSIGN_TAG="v1.1.3"
ZSIGN_SHA="a18493f399208dde3293efd753642cdda05e0506c3b05270ad6eb893d0a061af"
# .patched holds the sha256 of the patch it was built with: a changed app/patches/zsign-inapp.patch re-extracts and re-patches
ZSIGN_PATCH_SHA="$(shasum -a 256 "$ROOT/app/patches/zsign-inapp.patch" | cut -d' ' -f1)"
ZSIGN_STAMP="$ZSIGN_TAG $ZSIGN_PATCH_SHA"
if [ "$(cat "$DEPS/zsign/.patched" 2>/dev/null)" != "$ZSIGN_STAMP" ]; then
  say "1. zsign $ZSIGN_TAG"
  fetch_pinned "zsign-$ZSIGN_TAG.tar.gz" "https://github.com/zhlynn/zsign/archive/refs/tags/$ZSIGN_TAG.tar.gz" "$ZSIGN_SHA"
  rm -rf "$DEPS/zsign.tmp"; mkdir -p "$DEPS/zsign.tmp"
  tar -xzf "$DL/zsign-$ZSIGN_TAG.tar.gz" -C "$DEPS/zsign.tmp"
  mv "$DEPS/zsign.tmp/zsign-${ZSIGN_TAG#v}" "$DEPS/zsign.tmp/src-root"
  ( cd "$DEPS/zsign.tmp/src-root" && patch -p1 --batch --forward --no-backup-if-mismatch < "$ROOT/app/patches/zsign-inapp.patch" ) \
    || die "failed to apply app/patches/zsign-inapp.patch"
  printf '%s\n' "$ZSIGN_STAMP" > "$DEPS/zsign.tmp/src-root/.patched"
  rm -rf "$DEPS/zsign"; mv "$DEPS/zsign.tmp/src-root" "$DEPS/zsign"; rm -rf "$DEPS/zsign.tmp"
else
  say "1. zsign $ZSIGN_TAG (already present)"
fi

# ---- 2. OpenSSL.xcframework (3.6.5000)
OSSL_TAG="3.6.5000"
OSSL_SHA="f50188506490c643715489217d32e458d06cee5579399ff616f0ce2038169fea"
if [ -f "$DEPS/OpenSSL.xcframework/ios-arm64/OpenSSL.framework/OpenSSL" ] && { [ ! -f "$DEPS/OpenSSL.xcframework/.version" ] || [ "$(cat "$DEPS/OpenSSL.xcframework/.version" 2>/dev/null)" = "$OSSL_TAG" ]; }; then
  [ -f "$DEPS/OpenSSL.xcframework/.version" ] || printf '%s\n' "$OSSL_TAG" > "$DEPS/OpenSSL.xcframework/.version"
  say "2. OpenSSL.xcframework $OSSL_TAG (already present)"
else
  say "2. OpenSSL.xcframework $OSSL_TAG"
  fetch_pinned "OpenSSL-$OSSL_TAG.xcframework.zip" \
    "https://github.com/krzyzanowskim/OpenSSL/releases/download/$OSSL_TAG/OpenSSL.xcframework.zip" "$OSSL_SHA"
  rm -rf "$DEPS/ossl.tmp"; mkdir -p "$DEPS/ossl.tmp"
  unzip -q "$DL/OpenSSL-$OSSL_TAG.xcframework.zip" -d "$DEPS/ossl.tmp"
  [ -d "$DEPS/ossl.tmp/OpenSSL.xcframework" ] || die "OpenSSL.xcframework not found in zip"
  printf '%s\n' "$OSSL_TAG" > "$DEPS/ossl.tmp/OpenSSL.xcframework/.version"
  rm -rf "$DEPS/OpenSSL.xcframework"; mv "$DEPS/ossl.tmp/OpenSSL.xcframework" "$DEPS/OpenSSL.xcframework"
  rm -rf "$DEPS/ossl.tmp"
fi

# ---- 3. zstd v1.5.7
ZSTD_TAG="v1.5.7"
ZSTD_SHA="37d7284556b20954e56e1ca85b80226768902e2edabd3b649e9e72c0c9012ee3"
if [ -f "$DEPS/zstd/lib/zstd.h" ] && { [ ! -f "$DEPS/zstd/.version" ] || [ "$(cat "$DEPS/zstd/.version" 2>/dev/null)" = "$ZSTD_TAG" ]; }; then
  [ -f "$DEPS/zstd/.version" ] || printf '%s\n' "$ZSTD_TAG" > "$DEPS/zstd/.version"
  say "3. zstd $ZSTD_TAG (already present)"
else
  say "3. zstd $ZSTD_TAG"
  fetch_pinned "zstd-$ZSTD_TAG.tar.gz" "https://github.com/facebook/zstd/archive/refs/tags/$ZSTD_TAG.tar.gz" "$ZSTD_SHA"
  rm -rf "$DEPS/zstd.tmp"; mkdir -p "$DEPS/zstd.tmp"
  tar -xzf "$DL/zstd-$ZSTD_TAG.tar.gz" -C "$DEPS/zstd.tmp"
  printf '%s\n' "$ZSTD_TAG" > "$DEPS/zstd.tmp/zstd-${ZSTD_TAG#v}/.version"
  rm -rf "$DEPS/zstd"; mv "$DEPS/zstd.tmp/zstd-${ZSTD_TAG#v}" "$DEPS/zstd"; rm -rf "$DEPS/zstd.tmp"
fi

# ---- 4 & 5. SPIRV-Cross + glslang static libraries
case "$KIND" in
  device)    LIB_KINDS=(ios) ;;
  simulator) LIB_KINDS=(sim) ;;
  all)       LIB_KINDS=(ios sim) ;;
esac
say "4. SPIRV-Cross (${LIB_KINDS[*]})"
"$ROOT/scripts/build-spvc.sh" "${LIB_KINDS[@]}"
say "5. glslang (${LIB_KINDS[*]})"
"$ROOT/scripts/build-glslang.sh" "${LIB_KINDS[@]}"

if [ "$APP_ONLY" = 1 ]; then
  say "done (--app-only: steps 6-7 skipped; install the engine half with scripts/fetch-engine-inputs.sh)"
  exit 0
fi

# ---- 6. Engine tree (NX2Apple + nxnative at sidestore/engine-pin.env)
PIN_ENV="$ROOT/sidestore/engine-pin.env"
NX2APPLE_REF="e39f6123f7ead678acda9c3cc7fa04cd7e5205de"
if [ -f "$PIN_ENV" ]; then
  # shellcheck disable=SC1090
  . "$PIN_ENV"
fi
ENGINE_DIR="$DEPS/engine"
if [ ! -d "$ENGINE_DIR/dm/games" ] || [ ! -d "$ENGINE_DIR/dm/third_party/ryujinx/src" ]; then
  say "6. engine tree (NX2Apple ${NX2APPLE_REF:0:8} + nxnative)"
  NX_DIR="$DEPS/nx2apple"
  if [ ! -d "$NX_DIR/.git" ]; then
    git clone --filter=blob:none --no-checkout https://github.com/LNPANDY/NX2Apple "$NX_DIR"
    git -C "$NX_DIR" sparse-checkout set tools patches
  fi
  git -C "$NX_DIR" checkout -q "$NX2APPLE_REF"
  ( cd "$NX_DIR" && python3 tools/engine.py sync ) || die "NX2Apple engine.py sync failed"
  rm -rf "$ENGINE_DIR"
  cp -cR "$NX_DIR/engine" "$ENGINE_DIR" 2>/dev/null || cp -R "$NX_DIR/engine" "$ENGINE_DIR"
  rm -rf "$ENGINE_DIR/.git"
else
  say "6. engine tree (already present)"
fi

# ---- 7. Prebuilt engine host + freely licensed shared fonts (from release IPA)
NEED_HOST=0
NEED_FONT=0
[ "$KIND" != simulator ] && [ ! -f "$ROOT/dist/host/host-prebuilt-loadable-ios.dylib" ] && NEED_HOST=1
{ [ ! -d "$ROOT/dist/font" ] || ! ls "$ROOT/dist/font"/*.ttf >/dev/null 2>&1; } && NEED_FONT=1

if [ "$NEED_HOST" = 1 ] || [ "$NEED_FONT" = 1 ]; then
  say "7. prebuilt engine host & shared fonts"
  if [ "$NEED_HOST" = 1 ] && [ -n "${HOST_DYLIB_URL:-}" ]; then
    HOST_DL="$DL/host-prebuilt-loadable-ios.dylib"
    say "   downloading pinned host dylib from $HOST_DYLIB_URL"
    curl -fsSL --retry 3 -o "$HOST_DL.part" "$HOST_DYLIB_URL" && mv "$HOST_DL.part" "$HOST_DL" \
      || die "failed to download $HOST_DYLIB_URL"
    if [ -n "${HOST_DYLIB_SHA256:-}" ]; then
      got="$(shasum -a 256 "$HOST_DL" | cut -d' ' -f1)"
      [ "$got" = "$HOST_DYLIB_SHA256" ] || die "sha256 mismatch for host dylib: got $got, want $HOST_DYLIB_SHA256"
    fi
    mkdir -p "$ROOT/dist/host"
    cp "$HOST_DL" "$ROOT/dist/host/host-prebuilt-loadable-ios.dylib"
    say "   installed dist/host/host-prebuilt-loadable-ios.dylib"
    NEED_HOST=0
  fi

  IPA_FILE=""
  IPA_SHA_URL=""
  if [ "$NEED_HOST" = 1 ] || [ "$NEED_FONT" = 1 ]; then
    if [ -n "$HOST_IPA" ]; then
      case "$HOST_IPA" in
        http://*|https://*)
          IPA_FILE="$DL/release.ipa"
          say "   downloading IPA from $HOST_IPA"
          curl -fsSL --retry 3 -o "$IPA_FILE.part" "$HOST_IPA" && mv "$IPA_FILE.part" "$IPA_FILE" \
            || die "failed to download $HOST_IPA" ;;
        *)
          [ -f "$HOST_IPA" ] || die "--ipa file not found: $HOST_IPA"
          IPA_FILE="$HOST_IPA" ;;
      esac
    else
      API_URL="https://api.github.com/repos/$RELEASE_REPO/releases?per_page=10"
      REL_INFO="$(curl -fsSL "$API_URL" 2>/dev/null | python3 -c '
import json, sys
for rel in json.load(sys.stdin):
    if rel.get("draft") or rel.get("prerelease"):
        continue
    ipa = sha = ""
    for a in rel.get("assets", []):
        name = a.get("name", "")
        if name.endswith(".ipa"):
            ipa = a["browser_download_url"]
        elif name.endswith(".ipa.sha256"):
            sha = a["browser_download_url"]
    if ipa:
        print(ipa + "\t" + sha)
        sys.exit(0)
' || true)"
      IPA_URL="${REL_INFO%%	*}"
      IPA_SHA_URL="${REL_INFO#*	}"
      [ "$IPA_SHA_URL" != "$REL_INFO" ] || IPA_SHA_URL=""
      if [ -n "$IPA_URL" ]; then
        IPA_FILE="$DL/$(basename "$IPA_URL")"
        if [ ! -f "$IPA_FILE" ]; then
          say "   downloading release IPA: $IPA_URL"
          curl -fsSL --retry 3 -o "$IPA_FILE.part" "$IPA_URL" && mv "$IPA_FILE.part" "$IPA_FILE" \
            || die "failed to download $IPA_URL"
        fi
      fi
    fi

    if [ -n "$IPA_FILE" ] && [ -f "$IPA_FILE" ]; then
      WANT_IPA_SHA="${HOST_IPA_SHA256:-}"
      if [ -z "$WANT_IPA_SHA" ] && [ -n "$IPA_SHA_URL" ]; then
        WANT_IPA_SHA="$(curl -fsSL "$IPA_SHA_URL" 2>/dev/null | awk '{print $1}' | head -1 || true)"
      fi
      if [ -n "$WANT_IPA_SHA" ]; then
        got="$(shasum -a 256 "$IPA_FILE" | cut -d' ' -f1)"
        [ "$got" = "$WANT_IPA_SHA" ] || die "sha256 mismatch for $(basename "$IPA_FILE"): got $got, want $WANT_IPA_SHA"
      elif [ "${CI:-}" = true ]; then
        die "missing sha256 for $(basename "$IPA_FILE") in CI (set HOST_IPA_SHA256 or ensure .sha256 asset is reachable)"
      fi
      TMP_IPA="$(mktemp -d "${TMPDIR:-/tmp}/ibuilder-ipa.XXXXXX")"
      trap 'rm -rf "${TMP_IPA:-}"' EXIT
      unzip -q "$IPA_FILE" "Payload/*.app/host-prebuilt.dylib" "Payload/*.app/dm/font/*" -d "$TMP_IPA" 2>/dev/null || true
      APP_DIR="$(find "$TMP_IPA/Payload" -maxdepth 1 -name '*.app' -print -quit 2>/dev/null || true)"
      if [ "$NEED_HOST" = 1 ] && [ -n "$APP_DIR" ] && [ -f "$APP_DIR/host-prebuilt.dylib" ]; then
        mkdir -p "$ROOT/dist/host"
        cp "$APP_DIR/host-prebuilt.dylib" "$ROOT/dist/host/host-prebuilt-loadable-ios.dylib"
        say "   extracted dist/host/host-prebuilt-loadable-ios.dylib"
        NEED_HOST=0
      fi
      if [ "$NEED_FONT" = 1 ] && [ -n "$APP_DIR" ] && ls "$APP_DIR/dm/font"/*.ttf >/dev/null 2>&1; then
        mkdir -p "$ROOT/dist/font"
        cp "$APP_DIR/dm/font"/*.ttf "$ROOT/dist/font/"
        for lic in "$APP_DIR/dm/font"/LICENSE*; do [ -f "$lic" ] && cp "$lic" "$ROOT/dist/font/"; done
        say "   extracted $(ls "$ROOT/dist/font"/*.ttf | wc -l | tr -d ' ') shared fonts into dist/font/"
        NEED_FONT=0
      fi
      rm -rf "$TMP_IPA"
    fi
  fi

  if [ "$NEED_HOST" = 1 ]; then
    die "host-prebuilt.dylib not found (pass --ipa <path-or-url> with a 0.2.0+ IPA, or set HOST_DYLIB_URL + HOST_DYLIB_SHA256, or --skip-host)"
  fi
  if [ "$NEED_FONT" = 1 ] && [ "${ALLOW_NO_FONTS:-0}" != 1 ]; then
    die "shared fonts not found in release IPA (generate them with scripts/make-free-fonts.py, pass --ipa <0.2.0+.ipa>, or set ALLOW_NO_FONTS=1)"
  fi
else
  say "7. prebuilt engine host & shared fonts (already present)"
fi

say "done. Build the IPA with: scripts/package-ipa.sh $KIND"
