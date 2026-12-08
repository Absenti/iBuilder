#!/usr/bin/env bash
# make-source.sh -- add (or replace) one version of iBuilderNX in the SideStore / AltStore source, from a real IPA.
#
#   scripts/make-source.sh <ipa> [options]
#
#   --source FILE     the source to update            (default: apps.json; written in place, atomically)
#   --out FILE        write the result there instead of in place (the source is not touched)
#   --repo OWNER/REPO the GitHub repository that hosts the release (default: $SOURCE_REPO, else the placeholder OWNER/REPO, with a warning).
#                     It also replaces every OWNER/REPO in the source file (sourceURL, iconURL, website).
#   --tag TAG         the release tag the IPA is uploaded to   (default: v<version>-<build>, e.g. v0.1.0-202611290610)
#   --url URL         the whole downloadURL, when it is not  https://github.com/<repo>/releases/download/<tag>/<ipa file name>
#   --date DATE       ISO 8601 date of the version           (default: the UTC time in the build number, else now)
#   --notes TEXT      release notes (version.localizedDescription), French
#   --keep N          keep the newest N versions            (default 10)
#   --validate        only validate the source (--source), print nothing else, no IPA argument
#
# What is read from the IPA (never modified): CFBundleIdentifier (must equal the app's bundleIdentifier), CFBundleShortVersionString -> version,
# CFBundleVersion -> buildVersion (package-ipa.sh injects UTC YYYYMMDDHHMM: strictly increasing), MinimumOSVersion -> minOSVersion, the file's size, its sha256,
# the entitlements of the signature of the executable (codesign, or ldid) -> appPermissions.entitlements, the Info.plist *UsageDescription keys -> appPermissions.privacy.
# AltStore refuses an install whose permissions differ from the IPA's, so appPermissions is always rewritten from the IPA.
#
# Format: https://faq.altstore.io/developers/make-a-source (SideStore reads the same format; docs.sidestore.io has no page on it). That page lists no `sha256` for a version;
# it is written anyway (as in the legacy apps.json of this project: clients that do not know the key ignore it) and is what scripts/release-local.sh and the CI check.
# Exit status: 0 done / valid, 1 error, 2 usage. Needs python3 (standard library only); codesign or ldid for the entitlements.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
IPA=""; SOURCE="$ROOT/apps.json"; OUT=""; REPO="${SOURCE_REPO:-}"; TAG=""; URL=""; DATE=""; NOTES=""; KEEP=10; VALIDATE=0
usage() { sed -n '2,25p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2; exit 2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --source) SOURCE="${2:?}"; shift ;;
    --out) OUT="${2:?}"; shift ;;
    --repo) REPO="${2:?}"; shift ;;
    --tag) TAG="${2:?}"; shift ;;
    --url) URL="${2:?}"; shift ;;
    --date) DATE="${2:?}"; shift ;;
    --notes) NOTES="${2:?}"; shift ;;
    --keep) KEEP="${2:?}"; shift ;;
    --validate) VALIDATE=1 ;;
    -h|--help) usage ;;
    -*) echo "make-source.sh: unknown option $1" >&2; usage ;;
    *) [ -z "$IPA" ] || { echo "make-source.sh: one IPA only" >&2; usage; }; IPA="$1" ;;
  esac
  shift
done
[ -f "$SOURCE" ] || { echo "make-source.sh: no source at $SOURCE" >&2; exit 1; }
[[ "$KEEP" =~ ^[1-9][0-9]*$ ]] || { echo "make-source.sh: --keep wants a positive number" >&2; exit 2; }
if [ "$VALIDATE" = 0 ]; then
  [ -n "$IPA" ] || usage
  [ -f "$IPA" ] || { echo "make-source.sh: no such IPA: $IPA" >&2; exit 1; }
fi
[ "$VALIDATE" = 1 ] || [ -n "$REPO" ] || echo "make-source.sh: warning: no --repo / SOURCE_REPO: the downloadURL keeps the placeholder OWNER/REPO (set it before publishing)" >&2

ENT_FILE=""
if [ "$VALIDATE" = 0 ]; then
  # entitlements of the executable's signature, as XML; empty file when neither tool can read them
  W="$(mktemp -d "${TMPDIR:-/tmp}/make-source.XXXXXX")"; trap 'rm -rf "$W"' EXIT
  unzip -q -o "$IPA" -d "$W/x" 'Payload/*.app/Info.plist' 'Payload/*.app/*' 2>/dev/null || unzip -q -o "$IPA" -d "$W/x"
  # the first .app, whole: `echo … | cut -d' '` cut a path with a space in it ($TMPDIR, or the app's name), and the entitlements came out empty
  APPS=("$W"/x/Payload/*.app); APP="${APPS[0]}"
  EXE="$(plutil -extract CFBundleExecutable raw "$APP/Info.plist" 2>/dev/null || true)"
  ENT_FILE="$W/entitlements.plist"; : > "$ENT_FILE"
  if [ -n "$EXE" ] && [ -f "$APP/$EXE" ]; then
    codesign -d --entitlements :- "$APP/$EXE" > "$ENT_FILE" 2>/dev/null || : > "$ENT_FILE"
    if ! grep -q '<key>' "$ENT_FILE" && command -v ldid >/dev/null; then ldid -e "$APP/$EXE" > "$ENT_FILE" 2>/dev/null || : > "$ENT_FILE"; fi
  fi
fi

python3 -I - "$SOURCE" "$OUT" "$IPA" "$REPO" "$TAG" "$URL" "$DATE" "$NOTES" "$KEEP" "$VALIDATE" "$ENT_FILE" <<'PY'
import sys, os, json, re, zipfile, hashlib, plistlib, datetime, tempfile
source, out, ipa, repo, tag, url, date, notes, keep, validate, ent_file = sys.argv[1:12]
keep = int(keep); validate = validate == "1"
SEMVER_ISH = re.compile(r"^\d+(\.\d+){0,2}([-+][0-9A-Za-z.-]+)?$")
def die(msg): print("make-source.sh: " + msg, file=sys.stderr); sys.exit(1)

def check(doc):
    errs = []
    def need(c, where, msg):
        if not c: errs.append(f"{where}: {msg}")
    need(isinstance(doc, dict), "$", "not an object")
    if errs: return errs
    need(isinstance(doc.get("name"), str) and doc["name"], "name", "required string")
    need(isinstance(doc.get("apps"), list) and doc["apps"], "apps", "required non-empty array")
    ids = set()
    for i, a in enumerate(doc.get("apps") or []):
        w = f"apps[{i}]"
        for k in ("name", "bundleIdentifier"):
            need(isinstance(a.get(k), str) and a[k], f"{w}.{k}", "required string")
        for k in ("developerName", "localizedDescription", "iconURL"):
            need(isinstance(a.get(k), str) and a[k], f"{w}.{k}", "required string (listed without an optional tag by AltStore)")
        need(a.get("category", "other") in ("developer","entertainment","games","lifestyle","other","photo-video","social","utilities"), f"{w}.category", "not a valid category")
        need(isinstance(a.get("versions"), list), f"{w}.versions", "required array")
        seen = set()
        for j, v in enumerate(a.get("versions") or []):
            vw = f"{w}.versions[{j}]"
            need(isinstance(v.get("version"), str) and SEMVER_ISH.match(v.get("version","")), vw + ".version", "required, CFBundleShortVersionString")
            need(isinstance(v.get("buildVersion"), str) and re.fullmatch(r"\d+(\.\d+)*", v.get("buildVersion","")), vw + ".buildVersion", "required, CFBundleVersion (digits and dots)")
            need(isinstance(v.get("date"), str) and re.match(r"^\d{4}-\d{2}-\d{2}", v.get("date","")), vw + ".date", "required ISO 8601")
            need(isinstance(v.get("downloadURL"), str) and v["downloadURL"].startswith("https://") and v["downloadURL"].endswith(".ipa"), vw + ".downloadURL", "required https URL of an .ipa")
            need(isinstance(v.get("size"), int) and not isinstance(v.get("size"), bool) and v["size"] > 0, vw + ".size", "required, bytes")
            need(isinstance(v.get("sha256"), str) and re.fullmatch(r"[0-9a-f]{64}", v.get("sha256","")), vw + ".sha256", "64 lowercase hex digits")
            need(isinstance(v.get("minOSVersion", ""), str), vw + ".minOSVersion", "string")
            key = (v.get("version"), v.get("buildVersion")); need(key not in seen, vw, "duplicate version+build"); seen.add(key)
        need(a.get("bundleIdentifier") not in ids, w, "duplicate bundleIdentifier"); ids.add(a.get("bundleIdentifier"))
        p = a.get("appPermissions")
        need(isinstance(p, dict) and isinstance(p.get("entitlements"), list) and isinstance(p.get("privacy"), dict), f"{w}.appPermissions", "needs entitlements (array) and privacy (object)")
    nids = set()
    for i, n in enumerate(doc.get("news") or []):
        w = f"news[{i}]"
        for k in ("title", "identifier", "caption", "date"):
            need(isinstance(n.get(k), str) and n[k], f"{w}.{k}", "required string")
        need(n.get("identifier") not in nids, w + ".identifier", "not unique"); nids.add(n.get("identifier"))
    return errs

def load(path):
    try:
        with open(path, encoding="utf-8") as f: return json.load(f)
    except (OSError, ValueError) as e: die(f"{path}: {e}")

doc = load(source)
if validate:
    errs = check(doc)
    for e in errs: print("FAIL " + e, file=sys.stderr)
    if errs: sys.exit(1)
    print(f"OK {source}: {len(doc['apps'])} app(s), {sum(len(a['versions']) for a in doc['apps'])} version(s)")
    sys.exit(0)

# ---- read the IPA
with zipfile.ZipFile(ipa) as z:
    names = [n for n in z.namelist() if re.fullmatch(r"Payload/[^/]+\.app/Info\.plist", n)]
    if len(names) != 1: die(f"{ipa}: expected exactly one Payload/*.app/Info.plist, found {len(names)}")
    info = plistlib.loads(z.read(names[0]))
h = hashlib.sha256(); size = 0
with open(ipa, "rb") as f:
    for chunk in iter(lambda: f.read(1 << 20), b""): h.update(chunk); size += len(chunk)
bundle = info.get("CFBundleIdentifier"); version = info.get("CFBundleShortVersionString"); build = str(info.get("CFBundleVersion", ""))
minos = info.get("MinimumOSVersion", "")
if not (version and build): die("Info.plist has no CFBundleShortVersionString / CFBundleVersion")
priv = {k: str(info[k]) for k in sorted(info) if k.endswith("UsageDescription")}
ents = None
try:
    raw = open(ent_file, "rb").read()
    if b"<key>" in raw or b"<plist" in raw:
        d = plistlib.loads(raw)
        ents = sorted(k for k in d if k not in ("application-identifier", "com.apple.developer.team-identifier", "keychain-access-groups"))
except Exception:
    ents = None

# ---- the source
if repo:
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9._-]+", repo): die(f"--repo {repo!r} is not OWNER/REPO")
    doc = json.loads(json.dumps(doc).replace("OWNER/REPO", repo))
apps = [a for a in doc["apps"] if a.get("bundleIdentifier") == bundle]
if not apps: die(f"the IPA is {bundle}, the source has no app with that bundleIdentifier")
app = apps[0]
if not date:
    m = re.fullmatch(r"(\d{4})(\d{2})(\d{2})(\d{2})(\d{2})", build)
    date = f"{m[1]}-{m[2]}-{m[3]}T{m[4]}:{m[5]}:00Z" if m else datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
tag = tag or f"v{version}-{build}"
if not url:
    url = f"https://github.com/{repo or 'OWNER/REPO'}/releases/download/{tag}/{os.path.basename(ipa).replace(' ', '.')}"
entry = {"version": version, "buildVersion": build, "date": date,
         "localizedDescription": notes or f"iBuilderNX {version} (build {build}).",
         "downloadURL": url, "size": size, "sha256": h.hexdigest(), "minOSVersion": minos}
if not minos: del entry["minOSVersion"]
vs = [v for v in app["versions"] if not (v.get("version") == version and v.get("buildVersion") == build)]
vs.append(entry)
vs.sort(key=lambda v: (int(re.sub(r"\D", "", v["buildVersion"]) or 0), v["date"]), reverse=True)  # the first entry is the latest
app["versions"] = vs[:keep]
if ents is not None:
    app["appPermissions"] = {"entitlements": ents, "privacy": priv}
else:
    if not isinstance(app.get("appPermissions"), dict):
        # never publish invented entitlements: AltStore / SideStore compare the source's list with the IPA's
        print("FAIL could not read the entitlements of the signature (codesign / ldid) and the source has no appPermissions to keep", file=sys.stderr)
        sys.exit(1)
    print("make-source.sh: warning: could not read the entitlements of the signature (codesign / ldid): appPermissions left as it is", file=sys.stderr)
    app["appPermissions"]["privacy"] = priv
errs = check(doc)
if errs:
    for e in errs: print("FAIL " + e, file=sys.stderr)
    sys.exit(1)
dest = out or source
fd, tmp = tempfile.mkstemp(dir=os.path.dirname(os.path.abspath(dest)), suffix=".tmp")
with os.fdopen(fd, "w", encoding="utf-8") as f: json.dump(doc, f, ensure_ascii=False, indent=2); f.write("\n")
os.replace(tmp, dest)
print(json.dumps(entry, ensure_ascii=False, indent=2))
print(f"appPermissions: {json.dumps(app['appPermissions'], ensure_ascii=False)}", file=sys.stderr)
print(f"wrote {dest} ({len(app['versions'])} version(s), validated)", file=sys.stderr)
PY
