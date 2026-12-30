#!/usr/bin/env bash
# tools/make_vk_fixtures.sh: tests/fixtures/vk/{in,in2} from tests/fixtures/vk/src (glslangValidator -V, spirv-as, src/material.py), then tests/fixtures/vk/expected from
# the engine's own vk_shaders.py through tools/oracle.py. Needs NXNATIVE (a checkout of the engine), glslangValidator and spirv-as on PATH; SPIRV_CROSS defaults to the
# engine's pinned dm/gfx/tools/spirv_cross_bin/spirv-cross. The more/ set also needs spirv-link, spirv-dis and spirv-opt.
set -euo pipefail
HERE="$(cd "$(dirname "$0")/.." && pwd)"
F="$HERE/tests/fixtures/vk"
: "${NXNATIVE:?set NXNATIVE to a checkout of the engine}"
export SPIRV_CROSS="${SPIRV_CROSS:-$NXNATIVE/dm/gfx/tools/spirv_cross_bin/spirv-cross}"
rm -rf "$F/in" "$F/in2" "$F/expected"
mkdir -p "$F/in/sub" "$F/in2"
glslangValidator -V -o "$F/in/a.vert" "$F/src/a.vert" >/dev/null
glslangValidator -V -o "$F/in/b.frag" "$F/src/b.frag" >/dev/null
glslangValidator -V -o "$F/in/sub/c" "$F/src/c.comp" >/dev/null
glslangValidator -V -o "$F/in/sub/d.frag" "$F/src/d.frag" >/dev/null
glslangValidator -V -o "$F/in/sub/k.frag" "$F/src/k.frag" >/dev/null
glslangValidator -V -o "$F/in/h.geom" "$F/src/h.geom" >/dev/null
glslangValidator -V -o "$F/in/m.frag" "$F/src/m.frag" >/dev/null
spirv-as -o "$F/in/e.geom" "$F/src/e.geom.spvasm"
spirv-as -o "$F/in/sub/f.vert" "$F/src/f.vert.spvasm"
glslangValidator -V -o "$F/g.spv" "$F/src/g.vert" >/dev/null
python3 -I "$F/src/material.py" "$F/g.spv" "$F/in/sub/g.material.bin"
rm "$F/g.spv"
printf 'not a shader\n' > "$F/in/readme.txt"
cp "$F/in/a.vert" "$F/in2/again.vert"   # the same module in a second root: listed once, under its first path
python3 -I -B "$HERE/tools/oracle.py" vk "$F/in" "$F/in2" "$F/expected"
rm -f "$F/expected/vk/vk_shaders.metallib"

# more/: tessellation stages, modules with several entry points (the Python cuts them apart with spirv-opt, on PATH) and the other containers
M="$F/src/more"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
rm -rf "$F/more" "$F/expected-more"
mkdir -p "$F/more/tess" "$F/more/multi" "$F/more/box"
for s in t.vert scratch.vert push.vert pos.vert tri.tese quad.tese plain.tesc; do glslangValidator -V -o "$F/more/tess/$s" "$M/$s" >/dev/null; done
# Metal has no isolines: the Python stops there, so this one is not for the oracle (tests/vk_oracle.rs gives it to the crate alone)
glslangValidator -V -o "$F/more/iso.tese" "$M/iso.tese" >/dev/null
for s in tri quad matrix; do glslangValidator -V -o "$T/$s.tesc" "$M/$s.tesc" >/dev/null; done
python3 -I "$M/more.py" modes "$T/tri.tesc" "$F/more/tess/tri.tesc" Triangles SpacingFractionalOdd VertexOrderCw
python3 -I "$M/more.py" modes "$T/quad.tesc" "$F/more/tess/quad.tesc" Quads SpacingEqual VertexOrderCcw
python3 -I "$M/more.py" modes "$T/matrix.tesc" "$F/more/tess/matrix.tesc" Triangles SpacingEqual VertexOrderCw
# one module of five stages (SPIR-V 1.0 and 1.5: from 1.4 an entry point lists every global it uses), and one whose two stages are both named main
for env in vulkan1.0 vulkan1.2; do
    i=0
    for s in vmain:m_vert.vert fmain:m_frag.frag other:m_frag2.frag cs:m_comp.comp gs:pass.geom; do
        i=$((i + 1))
        glslangValidator -V --target-env $env -e "${s%%:*}" --source-entrypoint main -o "$T/$i.spv" "$M/${s#*:}" >/dev/null
    done
    spirv-link --target-env $env "$T"/[1-5].spv -o "$F/more/multi/$env.spv"
done
glslangValidator -V -o "$T/v.spv" "$M/t.vert" >/dev/null
spirv-as -o "$F/more/multi/same-name.spv" "$M/same-name.spvasm"
for n in 1 2 3 4 5 6 7; do
    glslangValidator -V -DN=$n -S frag -o "$T/$n.spv" "$M/box.frag" >/dev/null
done
python3 -I "$M/more.py" boxes "$T" "$F/more/box"
python3 -I -B "$HERE/tools/oracle.py" vk "$F/more/tess" "$F/more/multi" "$F/more/box" "$F/expected-more"
rm -f "$F/expected-more/vk/vk_shaders.metallib"

# bar/: Pixelbite's CRAB archives (Space Marshals 3), with a fragment shader whose helpers have the names of Metal's own functions and one with two inputs at one location
B="$F/src/bar"
rm -rf "$F/bar" "$F/expected-bar"
mkdir -p "$F/bar"
glslangValidator -V -o "$T/lit.spv" "$B/lit.frag" >/dev/null
glslangValidator -V -o "$T/pass.spv" "$B/pass.vert" >/dev/null
spirv-as -o "$T/same.spv" "$B/same-slot.frag.spvasm"
sed 's/^OpDecorate %in1 Location 0$/&\nOpDecorate %in1 Component 2/' "$B/same-slot.frag.spvasm" | spirv-as -o "$T/split.spv" -
python3 -I "$B/crab.py" "$T" "$F/bar"
python3 -I -B "$HERE/tools/oracle.py" vk "$F/bar" "$F/expected-bar"
rm -f "$F/expected-bar/vk/vk_shaders.metallib"
