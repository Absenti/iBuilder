#!/usr/bin/env python3
"""seed-lists.py -- the games' pipeline seed lists (dm/games/<title ID>/pso_manifest.tsv.gz), taken out of the IPA into one published file.

  python3 -I scripts/seed-lists.py take <App.app>/dm/games [--out dist/seed-lists]   bundle-data.sh: lists -> one file + the app's index, the lists removed
  python3 -I scripts/seed-lists.py check <App.app>/dm/games                          verify-ipa.sh: no list left in the app, an index that is whole
  python3 -I scripts/seed-lists.py online <App.app>/dm/games [--url <base>]          before a release: is the file this app asks for published, byte for byte?

1,546 lists weigh 68 MB of a 113 MB app and a player's phone needs a few of them. They are published together, as the only asset of a release of its own
(tag = the file's name without its extension: docs/RELEASE-PIPELINE.md); the app carries `dm/games/pso_lists.tsv` and asks for the bytes of one game with an
HTTP Range request (Engine/SeedLists.swift), checked against the SHA-256 below.

The published file is the gzipped lists one after the other, in title ID order, a list several games share once. Its name holds its SHA-256: the same lists
give the same file and name on any machine, another content is another release, and nothing published is ever replaced.

pso_lists.tsv (tab separated, `#` comments):
  file   <name>  <bytes>  <sha256>            the published file
  url    <https://...>                        where it is
  <id>   <offset> <bytes> <sha256> <rows> <git blob sha1> <stages> <programs>
         rows: the data lines, as the engine counts them; the blob names the list in the engine's own repository (ibuilder_profile::refresh);
         stages: `geo` / `tess` when an `S` row names such a shader, else `-`; programs: the ids of a collection's other programs that have a list, or `-`
  G      <id> <vertex key> <geometry key>     the mesh pairs of the lists that have some: an input of the shader BUILD, so they stay in the app
  P      <id> <programs>                      a collection whose first program has no list of its own: the other programs' lists are asked for it
"""
import argparse
import gzip
import hashlib
import os
import re
import sys
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
INDEX = "pso_lists.tsv"
LISTS = ("pso_manifest.tsv.gz", "pso_manifest.tsv")   # the first a folder has is the one the engine reads
REPO = os.environ.get("SEED_LISTS_REPO", "Absenti/iBuilder")
ID = re.compile(r"^[0-9A-F]{16}$")
HEX64 = re.compile(r"^[0-9a-f]{64}$")
# what the app refuses to download for one list (Engine/SeedListsLogic.swift, maxListBytes)
MAX_LIST = 16 << 20


def die(msg):
    sys.exit(f"seed-lists: FAIL: {msg}")


def data_lines(text):
    """The lines the engine counts (nvn_mtl.m warm_parse, ibuilder_pipeline::seedlist::count_rows): not empty, not a `#` comment."""
    return [ln for ln in text.split(b"\n") if ln and not ln.startswith(b"#")]


def stages(lines):
    """The shader stages the `S` rows name that a game page's switches ask about (Engine/GameGfxFeatureDetector.swift, applyPsoStage)."""
    found = set()
    for ln in lines:
        c = ln.split(b"\t")
        if c[0] == b"S" and len(c) >= 3:
            s = c[2].strip().lower()
            if s in (b"2", b"gs", b"geometry"):
                found.add("geo")
            elif s in (b"hull", b"domain", b"hs", b"ds", b"tess_control", b"tess_eval"):
                found.add("tess")
    return ",".join(sorted(found)) or "-"


def programs(game_dir):
    """The other programs a collection's game.tsv names (`programs  1=<id> 2=<id>`): their lists go with the game's own (shaderpack::merge_program_lists)."""
    try:
        with open(os.path.join(game_dir, "game.tsv"), encoding="utf-8") as f:
            for line in f:
                if line.startswith("programs\t"):
                    ids = [p.split("=", 1)[1].upper() for p in line[9:].split("#")[0].split() if "=" in p]
                    return [i for i in ids if ID.match(i)]
    except OSError:
        pass
    return []


def take(games, out):
    entries, pairs, blob, at = [], [], [], {}
    offset = 0
    ids = sorted(d for d in os.listdir(games) if ID.match(d) and os.path.isdir(os.path.join(games, d)))
    if os.path.exists(os.path.join(games, INDEX)):
        die(f"{games} already has an {INDEX}: the lists were taken out of this app before")
    for i in ids:
        here = [n for n in LISTS if os.path.isfile(os.path.join(games, i, n))]
        if not here:
            continue
        with open(os.path.join(games, i, here[0]), "rb") as f:
            raw = f.read()
        text = gzip.decompress(raw) if raw[:2] == b"\x1f\x8b" else raw
        if raw[:2] != b"\x1f\x8b":
            raw = gzip.compress(raw, 9, mtime=0)
        lines = data_lines(text)
        if not lines:
            continue   # a list with no row says nothing: the game is as one without a list
        if len(raw) > MAX_LIST:
            die(f"the list of {i} is {len(raw)} bytes, more than the app takes ({MAX_LIST}): raise maxListBytes in SeedListsLogic.swift with MAX_LIST")
        sha = hashlib.sha256(raw).hexdigest()
        if sha not in at:
            at[sha] = offset
            blob.append(raw)
            offset += len(raw)
        git = hashlib.sha1(b"blob %d\0" % len(raw) + raw).hexdigest()
        entries.append([i, at[sha], len(raw), sha, len(lines), git, stages(lines)])
        for ln in lines:
            c = ln.split(b"\t")
            if c[0] == b"G" and len(c) >= 3:
                pairs.append(f"G\t{i}\t{c[1].decode()}\t{c[2].decode()}")
    if not entries:
        die(f"no list in {games}")
    data = b"".join(blob)
    sha = hashlib.sha256(data).hexdigest()
    stem = f"pso-lists-{sha[:16]}"
    have = {e[0] for e in entries}
    lines = [
        "# The pipeline seed lists this app downloads when a game needs its own (scripts/seed-lists.py says what the columns are).",
        f"file\t{stem}.bin\t{len(data)}\t{sha}",
        f"url\thttps://github.com/{REPO}/releases/download/{stem}/{stem}.bin",
    ]
    for e in entries:
        others = [p for p in programs(os.path.join(games, e[0])) if p in have and p != e[0]]
        lines.append("\t".join(map(str, e + [",".join(others) or "-"])))
    for i in ids:
        others = [p for p in programs(os.path.join(games, i)) if p in have and p != i]
        if i not in have and others:
            lines.append(f"P\t{i}\t{','.join(others)}")
    os.makedirs(out, exist_ok=True)
    path = os.path.join(out, stem + ".bin")
    with open(path + ".part", "wb") as f:
        f.write(data)
    os.replace(path + ".part", path)
    with open(path + ".sha256", "w", encoding="utf-8") as f:
        f.write(f"{sha}  {stem}.bin\n")
    with open(os.path.join(games, INDEX), "w", encoding="utf-8") as f:
        f.write("\n".join(lines + pairs) + "\n")
    # the index is written: the lists leave the app, and so does a folder that held nothing else
    for i in ids:
        d = os.path.join(games, i)
        for n in LISTS:
            if os.path.isfile(os.path.join(d, n)):
                os.remove(os.path.join(d, n))
        if not os.listdir(d):
            os.rmdir(d)
    # the file of an earlier app made here, whose lists were others, goes: the one left is the one to publish (docs/RELEASE-PIPELINE.md takes it by its pattern)
    for n in os.listdir(out):
        if re.fullmatch(r"pso-lists-[0-9a-f]{16}\.bin(\.sha256|\.part)?", n) and not n.startswith(stem):
            os.remove(os.path.join(out, n))
    print(f"seed-lists: {len(entries)} lists ({len(blob)} different), {len(data)} bytes, out of the app and into {os.path.relpath(path, ROOT)}")


def read_index(games):
    """The index as (file name, bytes, sha256, url, entries), every claim about its shape checked."""
    p = os.path.join(games, INDEX)
    if not os.path.isfile(p):
        die(f"no {INDEX} in {games}")
    name = size = sha = url = None
    entries, pairs = {}, 0
    with open(p, encoding="utf-8") as f:
        for n, line in enumerate(f, 1):
            c = line.rstrip("\n").split("\t")
            if line.startswith("#") or c == [""]:
                continue
            if c[0] == "file" and len(c) == 4:
                name, size, sha = c[1], int(c[2]), c[3]
            elif c[0] == "url" and len(c) == 2:
                url = c[1]
            elif c[0] == "G" and len(c) == 4 and c[1] in entries:
                pairs += 1
            elif ID.match(c[0]) and len(c) == 8 and HEX64.match(c[3]):
                entries[c[0]] = (int(c[1]), int(c[2]), c[3])
            elif c[0] == "P" and len(c) == 3 and ID.match(c[1]) and all(p in entries for p in c[2].split(",")):
                pass
            else:
                die(f"{INDEX} line {n} has no shape this script writes: {line[:60]!r}")
    if not (name and url and HEX64.match(sha or "") and entries):
        die(f"{INDEX} lacks its file, its url or its lists")
    if name != f"pso-lists-{sha[:16]}.bin" or not url.startswith("https://") or not url.endswith("/" + name):
        die(f"{INDEX}: the name, the fingerprint and the url do not go together")
    for i, (at, n, _) in entries.items():
        if at < 0 or not 0 < n <= MAX_LIST or at + n > size:
            die(f"{INDEX}: the list of {i} is outside the file")
    return name, size, sha, url, entries


def check(games):
    left = [f"{d}/{n}" for d in sorted(os.listdir(games)) for n in LISTS if os.path.isfile(os.path.join(games, d, n))]
    if left:
        die(f"{len(left)} lists are still in the app ({', '.join(left[:3])}...)")
    name, size, _, _, entries = read_index(games)
    print(f"seed-lists: the app asks {name} ({size} bytes) for {len(entries)} lists")


def online(games, base):
    """What the app will do, against the real server: the first, the last and the biggest list, by Range, and their SHA-256."""
    name, size, _, url, entries = read_index(games)
    if base:
        url = base.rstrip("/") + "/" + name
    order = sorted(entries.items(), key=lambda e: e[1][0])
    for i, (at, n, sha) in {order[0], order[-1], max(order, key=lambda e: e[1][1])}:
        r = urllib.request.Request(url, headers={"Range": f"bytes={at}-{at + n - 1}", "User-Agent": "seed-lists"})
        try:
            with urllib.request.urlopen(r, timeout=30) as a:
                if a.status != 206 or a.headers.get("Content-Range") != f"bytes {at}-{at + n - 1}/{size}":
                    die(f"{url}: HTTP {a.status}, {a.headers.get('Content-Range')}: not the {n} bytes asked for")
                got = a.read(n + 1)
        except OSError as e:
            die(f"{url}: {e}: publish it (docs/RELEASE-PIPELINE.md, « Les listes de départ »)")
        if hashlib.sha256(got).hexdigest() != sha:
            die(f"{url}: the list of {i} is not the one this app expects")
    print(f"seed-lists: {url} is published and answers what this app asks")


def main():
    ap = argparse.ArgumentParser(description="the games' pipeline seed lists, out of the IPA")
    sub = ap.add_subparsers(dest="cmd", required=True)
    for c in ("take", "check", "online"):
        s = sub.add_parser(c)
        s.add_argument("games")
        if c == "take":
            s.add_argument("--out", default=os.path.join(ROOT, "dist/seed-lists"))
        if c == "online":
            s.add_argument("--url", default="")
    a = ap.parse_args()
    if not os.path.isdir(a.games):
        die(f"no folder {a.games}")
    if a.cmd == "take":
        take(a.games, a.out)
    elif a.cmd == "check":
        check(a.games)
    else:
        online(a.games, a.url)


if __name__ == "__main__":
    main()
