#version 450
// a helper with the name of a function of Metal's own library
layout(location = 0) in vec3 dir;
layout(location = 1) in vec2 uv;
layout(set = 0, binding = 1) uniform sampler2D albedo;
layout(location = 0) out vec4 color;
float length_squared(vec3 v) { return dot(v, v); }
float saturate(float x) { return clamp(x, 0.0, 1.0); }
void main() { color = texture(albedo, uv) * saturate(length_squared(dir)); }
