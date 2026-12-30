#!/usr/bin/env python3
"""licenses.py -- the licence texts of what the IPA embeds: licenses/ in this repository, Licenses/ in the app.

  python3 -I scripts/licenses.py check <folder> [--root <checkout>]   is a licence folder whole?  (package-ipa, verify-ipa.sh, verify-export-ipa.sh)
  python3 -I scripts/licenses.py lock                                 does licenses/rust-crates.txt name the crates the iOS library links today?
  python3 -I scripts/licenses.py collect [--fetched <folder>]         maintainer: write licenses/ again from the sources the build uses

`licenses/components.tsv` is the list the app shows (Réglages > Licences), one row a text:

  file<TAB>name<TAB>version<TAB>licence        (what each one is for is in NOTICE.md, which travels with them)

Every text is a copy of a file of the sources this app is built from (the engine tree, target/deps, the vendored crates, the cargo registry, the NuGet
package of the .NET runtime, the headers that hold their own licence), or, when the sources carry none, of the project's own repository at the version
used (FETCHED below).  None is written from memory, and a component without a text says so in its file.
"""
import argparse
import glob
import html
import json
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
INDEX = "components.tsv"
NOTICE = "NOTICE.md"
CRATES = "rust-crates.txt"

# What must be in every IPA whatever the list says: a list that lost a row would otherwise pass its own check.
REQUIRED = [
    "ibuildernx.txt", "ibuildernx-mit.txt", "oozextract.txt", "nxnative.txt", "nx2apple.txt", "ryujinx.txt", "dotnet-runtime.txt", "spirv-cross.txt", "glslang.txt", "zstd.txt", "openssl.txt",
    "zsign.txt", "zlib-minizip.txt", "dav1d.txt", "libvpx.txt", "opus.txt", "fonts.txt", CRATES,
]

# Texts the sources on disk do not carry, read from the project's own repository (`collect --fetched <folder>` holds them under these names).
FETCHED = {
    "openssl-3.6.5.txt": "https://raw.githubusercontent.com/openssl/openssl/openssl-3.6.5/LICENSE.txt",
    "deko3d.txt": "https://raw.githubusercontent.com/devkitPro/deko3d/master/LICENSE",
    "russh-0.66.1.txt": "https://raw.githubusercontent.com/warp-tech/russh/v0.66.1/LICENSE.txt",
    "alloc-stdlib.txt": "https://raw.githubusercontent.com/dropbox/rust-alloc-no-stdlib/master/LICENSE",
    "rust-mit.txt": "https://raw.githubusercontent.com/rust-lang/rust/1.100.0/LICENSE-MIT",
    "rust-copyright.txt": "https://raw.githubusercontent.com/rust-lang/rust/1.100.0/COPYRIGHT",
}
# crates.io packages published without their licence file -> the fetched text of their repository
CRATE_TEXTS = {"russh": "russh-0.66.1.txt", "russh-cryptovec": "russh-0.66.1.txt", "russh-util": "russh-0.66.1.txt", "alloc-stdlib": "alloc-stdlib.txt"}
# the crates the Rust standard library links on iOS (its COPYRIGHT-library.html lists every platform's and the test tools' too)
STD_CRATES = {"addr2line", "adler2", "cfg-if", "gimli", "hashbrown", "libc", "memchr", "miniz_oxide", "object", "rustc-demangle"}
LICENCE_FILE = re.compile(r"^(licen[cs]es?|copying|copyright|notice|unlicense)([-_.].*)?$", re.I)


def die(msg):
    sys.exit(f"licenses: FAIL: {msg}")


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


def rows(folder):
    """The rows of components.tsv, checked for shape."""
    out = []
    for n, line in enumerate(read(os.path.join(folder, INDEX)).splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        c = line.split("\t")
        if len(c) != 4 or not all(c[i].strip() for i in (0, 1, 3)):
            die(f"{INDEX} line {n}: four columns expected (file, name, version, licence), the version alone may be empty")
        if os.path.basename(c[0]) != c[0]:
            die(f"{INDEX} line {n}: {c[0]!r} is not a plain file name")
        out.append(c)
    return out


# ---- check: a folder is whole ------------------------------------------------------------------------------------------------------------


def check(folder):
    """Every text the list names is there and holds a text, every required one is listed, nothing unlisted travels, no local path."""
    problems = []
    if not os.path.isfile(os.path.join(folder, INDEX)):
        return [f"no {INDEX} in {folder}"]
    listed = set()
    for name, title, *_ in rows(folder):
        listed.add(name)
        p = os.path.join(folder, name)
        if not os.path.isfile(p):
            problems.append(f"{name} ({title}) is missing")
        elif os.path.getsize(p) < 200:
            problems.append(f"{name} ({title}) holds {os.path.getsize(p)} bytes: not a licence text")
        elif re.search(r"/Users/|/home/[a-z]", read(p)):
            problems.append(f"{name} names a path of the machine it was collected on")
    problems += [f"{r} is not in {INDEX}" for r in REQUIRED if r not in listed]
    if not os.path.isfile(os.path.join(folder, NOTICE)):
        problems.append(f"{NOTICE} is missing")
    for f in sorted(os.listdir(folder)):
        if f not in listed and f not in (INDEX, NOTICE) and not f.startswith("."):
            problems.append(f"{f} is not in {INDEX}: the app would not show it")
    return problems


# ---- the Rust crates ---------------------------------------------------------------------------------------------------------------------


def ios_crates():
    """The crates.io packages the app's Rust library links on an iPhone (normal dependencies of ibuilder-ffi with the features of build-ios-ffi.sh; no
    build script, no procedural macro: their code is not in the app), as {name version: package}."""
    env = dict(os.environ)
    keg = "/opt/homebrew/opt/rustup/bin"
    if os.path.isdir(keg):
        env["PATH"] = keg + os.pathsep + env.get("PATH", "")
    cmd = ["cargo", "metadata", "--offline", "--locked", "--format-version", "1", "--filter-platform", "aarch64-apple-ios",
           "--manifest-path", os.path.join(ROOT, "crates/ibuilder-ffi/Cargo.toml"), "--features", "real-stages"]
    r = subprocess.run(cmd, capture_output=True, text=True, env=env)
    if r.returncode:
        die("cargo metadata: " + r.stderr.strip()[-400:])
    m = json.loads(r.stdout)
    pk = {p["id"]: p for p in m["packages"]}
    nodes = {n["id"]: n for n in m["resolve"]["nodes"]}
    todo, seen = [p["id"] for p in m["packages"] if p["name"] == "ibuilder-ffi"], set()
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        for d in nodes[i]["deps"]:
            normal = any(k["kind"] is None for k in d["dep_kinds"])
            macro = any("proc-macro" in t["kind"] for t in pk[d["pkg"]]["targets"])
            if normal and not macro:
                todo.append(d["pkg"])
    return {f"{pk[i]['name']} {pk[i]['version']}": pk[i] for i in seen if pk[i]["source"]}


CRATE_LINE = re.compile(r"^  \* (\S+ \S+) \((.*)\)$")


def lock():
    """rust-crates.txt names exactly the crates of the library: a dependency added, removed or updated without `collect` is a failure."""
    want = set(ios_crates())
    have = {m.group(1) for m in map(CRATE_LINE.match, read(os.path.join(ROOT, "licenses", CRATES)).splitlines()) if m}
    out = [f"{c} is linked into the app and has no text in licenses/{CRATES}" for c in sorted(want - have)]
    return out + [f"{c} is in licenses/{CRATES} and not in the app any more" for c in sorted(have - want)]


def grouped(pairs):
    """`(text, who)` pairs, each distinct text once, under everyone who carries it."""
    texts, order = {}, []
    for text, who in pairs:
        key = " ".join(text.split())
        if key not in texts:
            texts[key] = (text.strip("\n"), set())
            order.append(key)
        texts[key][1].add(who)
    out = []
    for key in order:
        text, who = texts[key]
        out += ["=" * 100] + [f"  * {w}" for w in sorted(who)] + ["", text, ""]
    return out


def crates_text(fetched):
    """Every distinct licence text of the crates, once, under the crates that carry it."""
    pairs, bare = [], []
    for who, p in sorted(ios_crates().items()):
        base = os.path.dirname(p["manifest_path"])
        found = []
        for d, dirs, files in os.walk(base):
            dirs.sort()
            inside = LICENCE_FILE.match(os.path.basename(d)) and d != base
            found += [os.path.join(d, f) for f in sorted(files) if LICENCE_FILE.match(f) or (inside and f.endswith(".txt"))]
        if not found and p["name"] in CRATE_TEXTS:
            found = [os.path.join(fetched, CRATE_TEXTS[p["name"]])]
        if not found:
            bare.append(who)
        # the test and binding folders of a bundled C library repeat its own text
        pairs += [(read(f), f"{who} ({p['license']})") for f in found if "/suite/" not in f and "/bindings/" not in f]
    if bare:
        die("no licence text for " + ", ".join(bare) + ": take it from the project's repository (FETCHED, CRATE_TEXTS)")
    head = ["The Rust crates of crates.io linked into the app, with the licence texts their packages carry. A text that several crates share is given once,",
            "under all of them. « A OR B » means the crate may be used under either.", ""]
    return "\n".join(head + grouped(pairs)) + "\n"


def rust_std_text(fetched):
    """The standard library's own notice, and the texts of the crates it links on iOS (from the toolchain's COPYRIGHT-library.html)."""
    page = glob.glob(os.path.expanduser("~/.rustup/toolchains/stable-aarch64-apple-darwin/share/doc/rust/COPYRIGHT-library.html"))
    if not page:
        die("no COPYRIGHT-library.html in the Rust toolchain (rustup component add rust-docs)")
    pairs = []
    for part in re.split(r"<h3[^>]*>", read(page[0]))[1:]:
        head, _, body = part.partition("</h3>")
        name = re.sub(r"[^\w.+-]", "", html.unescape(re.sub("<[^>]+>", "", head)))
        if re.sub(r"-\d+\..*$", "", name) not in STD_CRATES:
            continue
        texts = [html.unescape(re.sub("<[^>]+>", "", pre)) for pre in re.findall(r"<pre>(.*?)</pre>", body, re.S)]
        # the Apache text is in rust-crates.txt, and these crates are offered under MIT too
        pairs += [(t, name) for t in texts if "Apache License" not in t[:200]]
    own = [read(os.path.join(fetched, "rust-copyright.txt")).strip(), "", "=" * 100, "", read(os.path.join(fetched, "rust-mit.txt")).strip(), ""]
    return "\n".join(own + grouped(pairs)) + "\n"


# ---- collect: the texts, from the sources ------------------------------------------------------------------------------------------------


def comment(path, start, end):
    """The licence a source file carries in its own header, from the line holding `start` to the one holding `end`, comment marks removed."""
    lines, on = [], False
    for line in read(path).splitlines():
        on = on or start in line
        if on:
            lines.append(re.sub(r"^\s*(/\*+|\*+/|\*|//)? ?", "", line).rstrip().removesuffix("*/").rstrip())
            if end in line:
                return "\n".join(lines).strip("\n")
    die(f"{path}: no « {start} » ... « {end} »")


def collect(fetched):
    need = [n for n in FETCHED if not os.path.isfile(os.path.join(fetched, n))]
    if need:
        die("missing texts, from the projects' own pages:\n" + "\n".join(f"  curl -fsSL -o {fetched}/{n} {FETCHED[n]}" for n in need))
    engine = os.path.join(ROOT, "target/host-work-next/engine")
    third = os.path.join(engine, "dm/third_party")
    deps = os.path.join(ROOT, "target/deps")

    def one(pattern):
        hit = sorted(glob.glob(os.path.expanduser(pattern)))
        return hit[-1] if hit else die(f"nothing at {pattern}")

    spvc, glslang = one(os.path.join(ROOT, "target/spvc/src/SPIRV-Cross-*")), one(os.path.join(ROOT, "target/glslang/src/glslang-*"))
    dotnet = one("~/.nuget/packages/microsoft.netcore.app.runtime.nativeaot.ios-arm64/9.0.*")
    zs = os.path.join(deps, "zsign/src/third-party")
    zend = "source distribution."
    zstd = next(p for p in ios_crates().values() if p["name"] == "zstd-sys")  # the crate bundles the C library it is versioned after: 2.2.0+zstd.1.6.0
    crates = os.path.join(ROOT, "crates")

    def cat(*parts):
        """Several texts of one component, one after the other, each under the name of the file it comes from."""
        out = []
        for title, text in parts:
            out += ["-" * 100, title, "-" * 100, "", text.strip("\n"), ""]
        return "\n".join(out)

    # two texts of this repository, which no source on disk holds: the licence of the project's own code up to 0.2.7, and what is known of oozextract
    kept = {n: read(os.path.join(ROOT, "licenses", n)) for n in ("ibuildernx-mit.txt", "oozextract.txt")}
    table = [
        ("ibuildernx.txt", "iBuilderNX", "", "GPL-3.0-or-later", read(os.path.join(ROOT, "LICENSE"))),
        ("ibuildernx-mit.txt", "iBuilderNX", "≤ 0.2.7", "MIT", kept["ibuildernx-mit.txt"]),
        ("nxnative.txt", "nxnative", "", "MIT", read(os.path.join(engine, "LICENSE"))),
        ("nx2apple.txt", "NX2Apple", "", "MIT",
         cat(("LICENSE", read(os.path.join(deps, "nx2apple/LICENSE"))), ("NOTICE", read(os.path.join(deps, "nx2apple/NOTICE"))))),
        ("ryujinx.txt", "Ryujinx", "1.3.2", "MIT",
         cat(("Ryujinx.Graphics.Shader, Ryujinx.Common", read(os.path.join(third, "ryujinx/LICENSE.txt"))),
             ("Spv.Generator", read(os.path.join(third, "ryujinx/src/Spv.Generator/LICENSE"))))),
        ("dotnet-runtime.txt", ".NET runtime (NativeAOT)", os.path.basename(dotnet), "MIT",
         cat(("LICENSE.TXT", read(os.path.join(dotnet, "LICENSE.TXT"))), ("THIRD-PARTY-NOTICES.TXT", read(os.path.join(dotnet, "THIRD-PARTY-NOTICES.TXT"))))),
        ("spirv-cross.txt", "SPIRV-Cross", spvc.rsplit("-", 1)[1][:8], "Apache-2.0",
         cat(("LICENSE", read(os.path.join(spvc, "LICENSE"))),
             *((f"LICENSES/{n}", read(os.path.join(spvc, "LICENSES", n))) for n in ("LicenseRef-KhronosFreeUse.txt", "MIT.txt")))),
        ("glslang.txt", "glslang", glslang.rsplit("-", 1)[1], "BSD-3-Clause and others", read(os.path.join(glslang, "LICENSE.txt"))),
        ("spirv-headers.txt", "SPIRV-Headers", "1.4.363.0", "MIT (Khronos)", read(os.path.join(crates, "ibuilder-air/spirv-grammar/LICENSE"))),
        ("spirv2air.txt", "spirv2air", "", "BSD-3-Clause", read(os.path.join(crates, "ibuilder-air/vendor/spirv2air/LICENSE"))),
        ("smol-v.txt", "SMOL-V", "", "MIT or public domain",
         comment(os.path.join(engine, "dm/gfx/tools/smolv/smolv.h"), "This software is available under 2 licenses", "WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.")),
        ("openssl.txt", "OpenSSL", "3.6.5", "Apache-2.0", read(os.path.join(fetched, "openssl-3.6.5.txt"))),
        ("zsign.txt", "zsign", "", "MIT", read(os.path.join(deps, "zsign/LICENSE"))),
        ("zlib-minizip.txt", "zlib and minizip", "1.3.1", "Zlib",
         cat(("zlib", comment(os.path.join(zs, "zlib/zlib.h"), "Copyright (C) 1995", "madler@")),
             ("minizip", comment(os.path.join(zs, "minizip/unzip.h"), "part of the MiniZip project", zend)))),
        ("zstd.txt", "Zstandard", zstd["version"].split("+zstd.")[1], "BSD-3-Clause", read(os.path.join(os.path.dirname(zstd["manifest_path"]), "zstd/LICENSE"))),
        ("lz5.txt", "LZ5", "2.0.1", "BSD-2-Clause", read(os.path.join(crates, "ibuilder-lz5/vendor/LICENSE"))),
        ("lzham.txt", "LZHAM", "", "Public domain", read(os.path.join(crates, "ibuilder-lzham/vendor/LICENSE"))),
        ("oozextract.txt", "oozextract, ooz", "0.5.7", "GPL-3.0-or-later", kept["oozextract.txt"]),
        ("dav1d.txt", "dav1d", "1.5.4", "BSD-2-Clause", read(os.path.join(third, "dav1d/COPYING"))),
        ("libvpx.txt", "libvpx", "1.17.0", "BSD-3-Clause",
         cat(("LICENSE", read(os.path.join(third, "libvpx/LICENSE"))), ("PATENTS", read(os.path.join(third, "libvpx/PATENTS"))))),
        ("opus.txt", "Opus", "1.5.2", "BSD-3-Clause", read(os.path.join(third, "opus/COPYING"))),
        ("stb-vorbis.txt", "stb_vorbis", "1.22", "MIT or public domain", read(os.path.join(third, "stb_vorbis/LICENSE"))),
        ("bcdec.txt", "bcdec", "", "MIT or Unlicense", read(os.path.join(third, "bcdec/LICENSE"))),
        ("vulkan-headers.txt", "Vulkan-Headers", "1.4.363", "Apache-2.0 or MIT",
         cat(("LICENSE.md", read(os.path.join(third, "vulkan-headers/LICENSE.md"))), ("Apache-2.0", read(os.path.join(spvc, "LICENSES/Apache-2.0.txt"))))),
        ("macnativegames.txt", "MacNativeGames", "", "MIT", read(os.path.join(third, "macnativegames/LICENSE"))),
        ("nvn-h.txt", "nvn.h", "", "MIT", comment(os.path.join(engine, "dm/gfx/nvn/include/nvn.h"), "Copyright (c) 2020 h1k421", "SOFTWARE.")),
        ("deko3d.txt", "deko3d", "", "Zlib", read(os.path.join(fetched, "deko3d.txt"))),
        ("sdl.txt", "SDL", "", "Zlib", comment(os.path.join(engine, "dm/host/steam_input.h"), "Copyright (C) 1997", "3. This notice")),
        ("fonts.txt", "DM Sans, Outfit", "", "OFL-1.1",
         cat(("DM Sans", read(os.path.join(ROOT, "ios-app/HyperCore/Fonts/OFL-DMSans.txt"))), ("Outfit", read(os.path.join(ROOT, "ios-app/HyperCore/Fonts/OFL-Outfit.txt"))))),
        ("rust-std.txt", "Rust", "1.100.0", "MIT or Apache-2.0", rust_std_text(fetched)),
        (CRATES, "Rust crates", "", "MIT, Apache-2.0, BSD and others", crates_text(fetched)),
    ]
    out = os.path.join(ROOT, "licenses")
    os.makedirs(out, exist_ok=True)
    for f in os.listdir(out):
        if f.endswith(".txt") or f == INDEX:
            os.remove(os.path.join(out, f))
    lines = ["# The licence texts of what the app embeds, written by scripts/licenses.py collect.  file\tname\tversion\tlicence"]
    for name, title, version, licence, text in table:
        with open(os.path.join(out, name), "w", encoding="utf-8") as f:
            f.write(text.replace("\r\n", "\n").rstrip("\n") + "\n")
        lines.append("\t".join((name, title, version, licence)))
    with open(os.path.join(out, INDEX), "w", encoding="utf-8") as f:
        f.write("\n".join(lines) + "\n")
    print(f"licenses: {len(table)} texts in licenses/")


def main():
    ap = argparse.ArgumentParser(description="the licence texts of what the IPA embeds")
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check")
    c.add_argument("folder")
    sub.add_parser("lock")
    k = sub.add_parser("collect")
    k.add_argument("--fetched", default=os.path.join(ROOT, "target/licenses-fetched"))
    a = ap.parse_args()
    if a.cmd == "collect":
        return collect(os.path.abspath(a.fetched))
    problems = check(a.folder) if a.cmd == "check" else lock()
    for p in problems:
        print(f"licenses: {p}", file=sys.stderr)
    if problems:
        sys.exit(1)
    print("licenses: whole" if a.cmd == "check" else "licenses: rust-crates.txt is the library's")


if __name__ == "__main__":
    main()
