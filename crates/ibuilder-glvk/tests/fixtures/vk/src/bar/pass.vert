#version 450
layout(location = 0) in vec4 pos;
layout(location = 1) in vec2 st;
layout(set = 0, binding = 0) uniform Camera { mat4 mvp; } camera;
layout(location = 0) out vec3 dir;
layout(location = 1) out vec2 uv;
vec4 transform(mat4 m, vec4 v) { return m * v; }
void main() { dir = pos.xyz; uv = st; gl_Position = transform(camera.mvp, pos); }
