#version 450 core
#extension GL_EXT_scalar_block_layout : enable
#define POINT (3 + 2)
struct Pair { float a; vec2 b; };
layout(std140) layout(binding = POINT) uniform Uninst {
    mat4 mtxPVW;
    layout(row_major) mat3 rm3;
    vec4 arr[3];
    bool flag;
    Pair pair;
    Pair pairs[2];
};
layout(std140, row_major) uniform BlockA { mat4 shared_m; mat3x4 m3x4; } instA;
uniform layout(std140, binding = 7) BlockB { mat4 shared_m; } instB;
layout(scalar) uniform Tight { mat2 m2; layout(row_major) mat2x3 m2x3r; };
out vec4 color;
void main() {
    color = mtxPVW[0] + vec4(rm3[0], 0.0) + arr[0] + float(flag) + pair.a + pairs[1].a + instA.shared_m[0] + instA.m3x4[0] + instB.shared_m[0] + vec4(m2[0], m2x3r[0].xy);
}
