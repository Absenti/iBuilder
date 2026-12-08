#!/usr/bin/env bash
# air-corpus-public.sh [WORK_DIR] [MODE] [BATCH_SIZE] -- large-scale SPIR-V -> AIR census on public open-source corpora.
#
# Fetches pinned open-source corpora outside the tracked tree (never commercial game shaders):
#   1. LunarG/SPIRV-Database (~83k .spv from GL CTS, Dawn/Tint, clspv, Sascha Willems, glslang, bigwheels, naga, nzsl)
#   2. mesa/shader-db fossils (parallel-rdp, sascha-willems, zink-turnip: Godot, Dolphin, Blender, Skia, Unity, etc.)
#      extracted to .spv using ValveSoftware/Fossilize (minimal macOS-safe extractor, no Linux external replayer).
#
# Sorts .spv modules by OpEntryPoint execution model (vert / frag / comp into flat batches of BATCH_SIZE; counts
# geom / tesc / tese / mesh / task / multi / kernel / raytracing separately), builds air_corpus, and runs
# `air_corpus --mode MODE --verify-pso --list` sequentially (one GPU process at a time, 600s timeout + retry per batch).
# Writes per-corpus summaries, xlate-fail-<stage>.tsv, metal-fail-<stage>.tsv, and results.json under WORK_DIR.
#
# Defaults: WORK_DIR=target/air-public, MODE=direct (or argbuf), BATCH_SIZE=2000.
# Needs macOS with a Metal GPU, git, python3, clang++, and cargo.
# Exit status: 0 done, 2 missing tool / bad argument.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="${1:-${CARGO_TARGET_DIR:-$ROOT/target}/air-public}"
MODE="${2:-direct}"
BATCH_SIZE="${3:-2000}"

case "$MODE" in
  direct|argbuf) ;;
  *) echo "air-corpus-public.sh: MODE must be direct or argbuf (got: $MODE)" >&2; exit 2 ;;
esac
case "$BATCH_SIZE" in
  ''|*[!0-9]*) echo "air-corpus-public.sh: BATCH_SIZE must be a number (got: $BATCH_SIZE)" >&2; exit 2 ;;
esac

for tool in git python3 clang++ cargo; do
  command -v "$tool" >/dev/null 2>&1 || { echo "air-corpus-public.sh: $tool is not installed" >&2; exit 2; }
done

LUNARG_REPO="https://github.com/LunarG/SPIRV-Database.git"
LUNARG_COMMIT="7c8b129844d563cb71bbec08dc3c8d0cd5874f46"

SHADERDB_REPO="https://gitlab.freedesktop.org/mesa/shader-db.git"
SHADERDB_COMMIT="6ec450899fb1cb9d6d4829bbf864288c4e7a5dbb"

FOSSILIZE_REPO="https://github.com/ValveSoftware/Fossilize.git"
FOSSILIZE_COMMIT="556da9ff7d7616704dda515756219ab1dab693ec"

mkdir -p "$WORK"

# 1. Fetch LunarG/SPIRV-Database at pinned commit
LUNARG_DIR="$WORK/SPIRV-Database"
if [ ! -d "$LUNARG_DIR/.git" ]; then
  git init -q "$LUNARG_DIR" && git -C "$LUNARG_DIR" remote add origin "$LUNARG_REPO"
fi
if [ "$(git -C "$LUNARG_DIR" rev-parse HEAD 2>/dev/null)" != "$LUNARG_COMMIT" ]; then
  git -C "$LUNARG_DIR" fetch -q --depth 1 origin "$LUNARG_COMMIT" && git -C "$LUNARG_DIR" checkout -q FETCH_HEAD \
    || { echo "air-corpus-public.sh: cannot fetch LunarG/SPIRV-Database $LUNARG_COMMIT" >&2; exit 2; }
fi

# 2. Fetch mesa/shader-db fossils (open-source subsets only) at pinned commit
SHADERDB_DIR="$WORK/shader-db"
if [ ! -d "$SHADERDB_DIR/.git" ]; then
  git clone -q --depth 1 --filter=blob:none --sparse "$SHADERDB_REPO" "$SHADERDB_DIR" \
    || { echo "air-corpus-public.sh: cannot clone mesa/shader-db" >&2; exit 2; }
fi
git -C "$SHADERDB_DIR" sparse-checkout set fossils/parallel-rdp fossils/sascha-willems fossils/zink-turnip licenses
if [ "$(git -C "$SHADERDB_DIR" rev-parse HEAD 2>/dev/null)" != "$SHADERDB_COMMIT" ]; then
  git -C "$SHADERDB_DIR" fetch -q --depth 1 origin "$SHADERDB_COMMIT" && git -C "$SHADERDB_DIR" checkout -q FETCH_HEAD \
    || { echo "air-corpus-public.sh: cannot fetch mesa/shader-db $SHADERDB_COMMIT" >&2; exit 2; }
fi

# 3. Fetch Fossilize and build minimal SPIR-V extractor (avoids Linux-only external replayer)
FOZ_SRC="$WORK/Fossilize"
if [ ! -d "$FOZ_SRC/.git" ]; then
  git init -q "$FOZ_SRC" && git -C "$FOZ_SRC" remote add origin "$FOSSILIZE_REPO"
fi
if [ "$(git -C "$FOZ_SRC" rev-parse HEAD 2>/dev/null)" != "$FOSSILIZE_COMMIT" ]; then
  git -C "$FOZ_SRC" fetch -q --depth 1 origin "$FOSSILIZE_COMMIT" && git -C "$FOZ_SRC" checkout -q FETCH_HEAD \
    || { echo "air-corpus-public.sh: cannot fetch Fossilize $FOSSILIZE_COMMIT" >&2; exit 2; }
  git -C "$FOZ_SRC" submodule update --init --depth 1 miniz rapidjson khronos >/dev/null 2>&1 \
    || git -C "$FOZ_SRC" submodule update --init --recursive --depth 1 >/dev/null 2>&1
fi

FOZ_BIN="$WORK/foz_extract"
if [ ! -x "$FOZ_BIN" ]; then
  cat <<'EOF' > "$WORK/foz_extract.cpp"
#include "fossilize.hpp"
#include "fossilize_db.hpp"
#include <cstdio>
#include <fstream>
#include <memory>
#include <string>
#include <vector>

struct Extractor : Fossilize::StateCreatorInterface {
    std::string out_dir;
    std::string prefix;
    size_t count = 0;

    bool enqueue_create_shader_module(Fossilize::Hash hash, const VkShaderModuleCreateInfo *ci, VkShaderModule *mod) override {
        *mod = reinterpret_cast<VkShaderModule>(1);
        if (!ci || !ci->pCode || ci->codeSize < 20) return true;
        char buf[64];
        std::snprintf(buf, sizeof(buf), "%016llx", static_cast<unsigned long long>(hash));
        std::string path = out_dir + "/" + prefix + "__" + buf + ".spv";
        std::ofstream os(path, std::ios::binary);
        os.write(reinterpret_cast<const char *>(ci->pCode), static_cast<std::streamsize>(ci->codeSize));
        ++count;
        return true;
    }
    bool enqueue_create_sampler(Fossilize::Hash, const VkSamplerCreateInfo *, VkSampler *o) override { *o = (VkSampler)1; return true; }
    bool enqueue_create_descriptor_set_layout(Fossilize::Hash, const VkDescriptorSetLayoutCreateInfo *, VkDescriptorSetLayout *o) override { *o = (VkDescriptorSetLayout)1; return true; }
    bool enqueue_create_pipeline_layout(Fossilize::Hash, const VkPipelineLayoutCreateInfo *, VkPipelineLayout *o) override { *o = (VkPipelineLayout)1; return true; }
    bool enqueue_create_render_pass(Fossilize::Hash, const VkRenderPassCreateInfo *, VkRenderPass *o) override { *o = (VkRenderPass)1; return true; }
    bool enqueue_create_render_pass2(Fossilize::Hash, const VkRenderPassCreateInfo2 *, VkRenderPass *o) override { *o = (VkRenderPass)1; return true; }
    bool enqueue_create_compute_pipeline(Fossilize::Hash, const VkComputePipelineCreateInfo *, VkPipeline *o) override { *o = (VkPipeline)1; return true; }
    bool enqueue_create_graphics_pipeline(Fossilize::Hash, const VkGraphicsPipelineCreateInfo *, VkPipeline *o) override { *o = (VkPipeline)1; return true; }
    bool enqueue_create_raytracing_pipeline(Fossilize::Hash, const VkRayTracingPipelineCreateInfoKHR *, VkPipeline *o) override { *o = (VkPipeline)1; return true; }
};

int main(int argc, char **argv) {
    if (argc < 4) return 2;
    std::unique_ptr<Fossilize::DatabaseInterface> db(Fossilize::create_stream_archive_database(argv[1], Fossilize::DatabaseMode::ReadOnly));
    if (!db || !db->prepare()) return 1;
    size_t n = 0;
    if (!db->get_hash_list_for_resource_tag(Fossilize::RESOURCE_SHADER_MODULE, &n, nullptr)) return 0;
    std::vector<Fossilize::Hash> hashes(n);
    if (!db->get_hash_list_for_resource_tag(Fossilize::RESOURCE_SHADER_MODULE, &n, hashes.data())) return 1;
    Extractor ex{argv[2], argv[3], 0};
    Fossilize::StateReplayer replayer;
    std::vector<uint8_t> blob;
    for (auto h : hashes) {
        size_t sz = 0;
        if (!db->read_entry(Fossilize::RESOURCE_SHADER_MODULE, h, &sz, nullptr, Fossilize::PAYLOAD_READ_NO_FLAGS)) continue;
        blob.resize(sz);
        if (!db->read_entry(Fossilize::RESOURCE_SHADER_MODULE, h, &sz, blob.data(), Fossilize::PAYLOAD_READ_NO_FLAGS)) continue;
        (void)replayer.parse(ex, db.get(), blob.data(), blob.size());
    }
    return 0;
}
EOF
  clang -O2 -c "$FOZ_SRC/miniz/miniz.c" -I"$FOZ_SRC/miniz" -o "$WORK/miniz.o" || exit 2
  clang++ -O2 -std=c++14 -fno-exceptions \
    -I"$FOZ_SRC" -I"$FOZ_SRC/khronos" -I"$FOZ_SRC/rapidjson/include" -I"$FOZ_SRC/miniz" \
    "$WORK/foz_extract.cpp" \
    "$FOZ_SRC/fossilize.cpp" \
    "$FOZ_SRC/fossilize_db.cpp" \
    "$FOZ_SRC/fossilize_application_filter.cpp" \
    "$FOZ_SRC/varint.cpp" \
    "$FOZ_SRC/path.cpp" \
    "$WORK/miniz.o" \
    -lpthread -o "$FOZ_BIN" || exit 2
fi

FOSSILS_SPV="$WORK/fossils-spv"
if [ ! -d "$FOSSILS_SPV" ] || [ -z "$(ls -A "$FOSSILS_SPV" 2>/dev/null)" ]; then
  rm -rf "$FOSSILS_SPV" && mkdir -p "$FOSSILS_SPV"
  while IFS= read -r f; do
    rel="${f#"$SHADERDB_DIR/fossils/"}"
    pfx="$(printf '%s' "${rel%.foz}" | tr '/' '_')"
    "$FOZ_BIN" "$f" "$FOSSILS_SPV" "$pfx" || true
  done < <(find "$SHADERDB_DIR/fossils" -name '*.foz' | sort)
fi

# 4. Build air_corpus
(cd "$ROOT" && cargo build -q --profile test-fast -p ibuilder-air --bin air_corpus) || exit 2
BIN="${CARGO_TARGET_DIR:-$ROOT/target}/test-fast/air_corpus"

# 5. Sort by stage and run batched air_corpus sequentially (single GPU, 600s timeout + retry)
python3 - "$BIN" "$WORK" "$MODE" "$BATCH_SIZE" <<'PY'
import os, sys, struct, subprocess, shutil, tempfile, time, json
from collections import Counter, defaultdict

bin_path, work, mode, batch_size = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])

def run_dir_with_split(bdir, timeout_s=600, depth=0):
    try:
        p = subprocess.run(
            [bin_path, "--mode", mode, "--verify-pso", "--list", bdir],
            capture_output=True, text=True, timeout=timeout_s
        )
        if p.returncode == 0:
            return p.stdout
    except subprocess.TimeoutExpired:
        print(f"  timeout ({timeout_s}s) on {os.path.basename(bdir)} (depth={depth}); splitting batch", flush=True)
    entries = sorted(os.path.join(bdir, f) for f in os.listdir(bdir) if f.endswith(".spv"))
    if len(entries) <= 1:
        if len(entries) == 1:
            try:
                p = subprocess.run(
                    [bin_path, "--mode", mode, "--verify-pso", "--list", bdir],
                    capture_output=True, text=True, timeout=30
                )
                if p.returncode == 0:
                    return p.stdout
            except subprocess.TimeoutExpired:
                pass
            return f"METAL-FAIL\t{entries[0]}\tverify_pso TIMEOUT (>30s Metal hang)\nair_corpus {bdir}: total=1 translated=1 (100.0%) metal_ok=0 avg_metallib=0B wall=30000ms\n"
        return ""
    n_chunks = 10 if len(entries) > 20 else len(entries)
    chunk_sz = max(1, (len(entries) + n_chunks - 1) // n_chunks)
    next_timeout = max(30, timeout_s // 2)
    chunks_out = []
    tmp = tempfile.mkdtemp(prefix="air_pub_split_")
    try:
        for ci in range(0, len(entries), chunk_sz):
            sub = os.path.join(tmp, f"c{ci:04d}")
            os.makedirs(sub)
            for src in entries[ci:ci + chunk_sz]:
                os.symlink(os.path.realpath(src), os.path.join(sub, os.path.basename(src)))
            chunks_out.append(run_dir_with_split(sub, next_timeout, depth + 1))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return "\n".join(chunks_out)

EXEC_MODELS = {
    0: "vert", 1: "tesc", 2: "tese", 3: "geom", 4: "frag", 5: "comp", 6: "kernel",
    5267: "task", 5268: "mesh", 5364: "task", 5365: "mesh",
}

HARNESS_PATTERNS = (
    "enough components for the pixel format",
    "mismatching vertex",
    "return type is void",
    "inputprimitivetopology",
    "not compatible with a mtlpixelformat",
    "color attachment",
    "cannot be read using mtlattributeformat",
)

def is_harness_fp(msg):
    low = msg.lower()
    if low.startswith("verify_pso rc=6: fragment input(s) `user(locn"):
        return True
    return any(p in low for p in HARNESS_PATTERNS)

def classify_spv(path):
    try:
        with open(path, "rb") as f:
            data = f.read(65536)
    except OSError:
        return "unreadable"
    if len(data) < 20 or len(data) % 4 != 0:
        return "invalid"
    if struct.unpack_from("<I", data, 0)[0] != 0x07230203:
        return "invalid"
    i, n = 20, len(data)
    entries = []
    while i + 4 <= n:
        w0 = struct.unpack_from("<I", data, i)[0]
        wc, op = w0 >> 16, w0 & 0xFFFF
        if wc == 0 or i + wc * 4 > n:
            break
        if op == 15 and wc >= 2:
            entries.append(struct.unpack_from("<I", data, i + 4)[0])
        elif op in (54, 55, 56, 248):
            break
        i += wc * 4
    if not entries:
        return "no_entry"
    if len(entries) > 1:
        return "multi"
    em = entries[0]
    if em in EXEC_MODELS:
        return EXEC_MODELS[em]
    if 5313 <= em <= 5318:
        return "raytracing"
    return f"other_{em}"

def run_corpus(name, src_root):
    out_dir = os.path.join(work, f"run-{name}-{mode}")
    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)
    os.makedirs(out_dir, exist_ok=True)
    counts = Counter()
    by_stage = defaultdict(list)
    for root, _, files in os.walk(src_root):
        for fn in sorted(files):
            if not fn.endswith(".spv"):
                continue
            full = os.path.abspath(os.path.join(root, fn))
            st = classify_spv(full)
            counts[st] += 1
            if st in ("vert", "frag", "comp"):
                by_stage[st].append(full)
    print(f"=== {name} ({mode}) stage counts: {dict(sorted(counts.items()))} ===", flush=True)
    with open(os.path.join(out_dir, "counts.json"), "w") as f:
        json.dump(dict(counts), f, indent=2, sort_keys=True)

    results = {}
    for st in ("vert", "frag", "comp"):
        items = sorted(by_stage[st])
        tot = tr = mok = 0
        tr_fails, mt_fails = Counter(), Counter()
        tr_ex, mt_ex = defaultdict(list), defaultdict(list)
        mf_lines, xf_lines, sum_lines = [], [], []
        for bi in range(0, len(items), batch_size):
            bdir = os.path.join(out_dir, st, f"batch_{bi // batch_size:03d}")
            os.makedirs(bdir, exist_ok=True)
            link_map = {}
            for idx, src in enumerate(items[bi:bi + batch_size]):
                rel = os.path.relpath(src, os.path.abspath(src_root)).replace(os.sep, "__")
                if len(rel) > 200:
                    rel = f"{bi+idx:06d}__{rel[-180:]}"
                dst = os.path.join(bdir, rel)
                if not os.path.exists(dst):
                    os.symlink(src, dst)
                link_map[dst] = src
            out_txt = run_dir_with_split(bdir, timeout_s=600)
            for line in out_txt.splitlines():
                if line.startswith("METAL-FAIL\t"):
                    parts = line.split("\t", 2)
                    if len(parts) == 3:
                        rp = link_map.get(parts[1], os.path.realpath(parts[1]))
                        mf_lines.append(f"{rp}\t{parts[2]}")
                        mt_fails[parts[2]] += 1
                        if len(mt_ex[parts[2]]) < 3:
                            mt_ex[parts[2]].append(rp)
                elif line.startswith("XLATE-FAIL\t"):
                    parts = line.split("\t", 2)
                    if len(parts) == 3:
                        rp = link_map.get(parts[1], os.path.realpath(parts[1]))
                        xf_lines.append(f"{rp}\t{parts[2]}")
                        tr_fails[parts[2]] += 1
                        if len(tr_ex[parts[2]]) < 3:
                            tr_ex[parts[2]].append(rp)
                elif line.startswith("air_corpus "):
                    sum_lines.append(line)
                    for tok in line.split():
                        if tok.startswith("total="): tot += int(tok.split("=")[1])
                        elif tok.startswith("translated="): tr += int(tok.split("=")[1])
                        elif tok.startswith("metal_ok="): mok += int(tok.split("=")[1])
        with open(os.path.join(out_dir, f"metal-fail-{st}.tsv"), "w") as f:
            f.write("\n".join(mf_lines) + ("\n" if mf_lines else ""))
        with open(os.path.join(out_dir, f"xlate-fail-{st}.tsv"), "w") as f:
            f.write("\n".join(xf_lines) + ("\n" if xf_lines else ""))
        with open(os.path.join(out_dir, f"summary-{st}.txt"), "w") as f:
            f.write("\n".join(sum_lines) + "\n")
        real_mt = sum(v for k, v in mt_fails.items() if not is_harness_fp(k))
        fp_mt = sum(v for k, v in mt_fails.items() if is_harness_fp(k))
        print(f"  {st:4s}: total={tot:6d} translated={tr:6d} metal_ok={mok:6d} metal_real_fail={real_mt:5d} harness_fp={fp_mt:5d}", flush=True)
        results[st] = {
            "total": tot, "translated": tr, "metal_ok": mok,
            "metal_real_fail": real_mt, "harness_fp": fp_mt,
            "translate_fails": [[k, v, tr_ex[k]] for k, v in tr_fails.most_common()],
            "metal_fails": [[k, v, mt_ex[k], is_harness_fp(k)] for k, v in mt_fails.most_common()],
        }
    with open(os.path.join(out_dir, "results.json"), "w") as f:
        json.dump(results, f, indent=2)

run_corpus("fossils", os.path.join(work, "fossils-spv"))
run_corpus("lunarg", os.path.join(work, "SPIRV-Database", "vulkan"))
print(f"done; reports under {work}/run-{{fossils,lunarg}}-{mode}/results.json")
PY
