#!/bin/sh
# Host tests of app/c (macOS). SPVC_INC = SPIRV-Cross's include dir (spirv_cross_c.h); OUT = a scratch folder.
# A compile error is a failure of this script (review r5 M9): the old binaries are removed first, and nothing hides the compiler's exit status, so a stale binary can never print "ALL OK".
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
: "${SPVC_INC:?set SPVC_INC to the folder of spirv_cross_c.h}" "${OUT:?set OUT to a scratch folder}"
mkdir -p "$OUT"
rm -f "$OUT/spvc_test" "$OUT/relaxed_signing_test" "$OUT/host_profile_test"
clang -O1 -g -Wall -I"$SPVC_INC" "$HERE/spvc_cli_test.c" -Wl,-undefined,dynamic_lookup -o "$OUT/spvc_test"
clang -O1 -g -Wall -Werror "$HERE/relaxed_signing_test.c" -o "$OUT/relaxed_signing_test"
clang -O1 -g -Wall -Werror "$HERE/host_profile_test.c" -o "$OUT/host_profile_test"
[ -x "$OUT/spvc_test" ] && [ -x "$OUT/relaxed_signing_test" ] && [ -x "$OUT/host_profile_test" ] || { echo "run.sh: a test binary was not built" >&2; exit 1; }
TMPDIR="$OUT" "$OUT/spvc_test"; "$OUT/relaxed_signing_test"; "$OUT/host_profile_test"
