#version 450
// Regenerate syn_hs.spv with: glslangValidator -V --target-env vulkan1.1 syn_hs.tesc -o syn_hs.spv
// A synthetic hull shader for the AIR lowering's always-on tests (ibuilder-air tess.rs): every output is a simple
// function of the inputs, the invocation and the patch, that the test recomputes on the CPU.
layout(vertices = 3) out;
layout(location = 0) in vec4 a[];
layout(location = 2) in vec4 c[];
layout(location = 0) out vec4 b[];
layout(location = 1) patch out vec4 pp;
void main() {
    int i = gl_InvocationID;
    // control point 4 is past any patch the test draws: read as zero
    b[gl_InvocationID] = a[i] * 2.0 + c[(i + 1) % 3] + vec4(float(i), float(gl_PrimitiveID), float(gl_PatchVerticesIn), 0.0) + a[4];
    gl_out[gl_InvocationID].gl_Position = gl_in[i].gl_Position.wzyx;
    if (i == 0) {
        gl_TessLevelOuter[0] = 1.0 + abs(a[0].x);
        gl_TessLevelOuter[1] = 2.0;
        gl_TessLevelOuter[2] = 3.5;
        gl_TessLevelOuter[3] = 7.0;
        gl_TessLevelInner[0] = 4.0;
        gl_TessLevelInner[1] = 5.0;
        pp = vec4(gl_PrimitiveID, 1.0, 2.0, 3.0);
    }
}
