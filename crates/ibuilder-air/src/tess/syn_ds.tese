#version 450
// Regenerate syn_ds.spv with: glslangValidator -V --target-env vulkan1.1 syn_ds.tese -o syn_ds.spv
// A synthetic domain shader for the AIR lowering's always-on tests (ibuilder-air tess.rs): the barycentric blend of the
// patch's control points and of their positions, plus its patch input, that the test recomputes on the CPU.
layout(triangles, equal_spacing, ccw) in;
layout(location = 0) in vec4 b[];
layout(location = 1) patch in vec4 pp;
layout(location = 0) out vec4 o;
layout(location = 1) out vec4 t;
void main() {
    vec3 u = gl_TessCoord;
    o = u.x * b[0] + u.y * b[1] + u.z * b[2] + pp * float(gl_PrimitiveID) + b[5];
    t = vec4(u, float(gl_PatchVerticesIn));
    gl_Position = u.x * gl_in[0].gl_Position + u.y * gl_in[1].gl_Position + u.z * gl_in[2].gl_Position;
}
