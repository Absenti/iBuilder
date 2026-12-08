#!/usr/bin/env bash
# check-l10n.sh -- do the language files agree with the key list? (docs/LOCALIZATION.md)
#
#   scripts/check-l10n.sh                     en, es, zh-Hans (and fr, which must be the identity), 8 lines of detail per problem
#   scripts/check-l10n.sh -v                  every problem
#   scripts/check-l10n.sh --langs es zh-Hans  only those
#   scripts/check-l10n.sh --keys <file>       another list than ios-app/HyperCore/Localization/keys.tsv
#
# For each language and each of Localizable / AppShortcuts / InfoPlist .strings it reports
#   missing   a key of the list (kind translate) that the file does not have
#   extra     a key the file has and the list does not
#   format    an entry whose format specifiers differ from the key's (count, order or type of %@ %lld %d %1$@ ...): a crash or garbage on screen
#   syntax    `plutil -lint` failure, a parse error, a duplicate key
# and, for information, how many entries are still identical to the French source.  Exit status: 0 when nothing above, 1 otherwise, 2 when the
# list is missing.  It reads keys.tsv (scripts/l10n-extract.sh writes it): no build, a fraction of a second.
set -euo pipefail
exec python3 -I "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/l10n.py" check "$@"
