#version 450
// more samplers than textures before a combined image sampler: its texture and its sampler take one slot number, free in both classes
layout(set = 0, binding = 0) uniform texture2D t;
layout(set = 0, binding = 1) uniform sampler s0;
layout(set = 0, binding = 2) uniform sampler s1;
layout(set = 0, binding = 3) uniform sampler2D c;
layout(set = 0, binding = 4) uniform texture2D last;
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 o;
void main() { o = texture(sampler2D(t, s0), uv) + texture(sampler2D(last, s1), uv) + texture(c, uv); }
