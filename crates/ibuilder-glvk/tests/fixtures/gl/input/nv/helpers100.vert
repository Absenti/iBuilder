#version 100
attribute vec2 pos;
uniform mat4 m;
highp mat4 transpose(highp mat4 x) { return x * 2.0; }
vec2 select(vec2 a, vec2 b, bvec2 mask) { return mask.x ? a : b; }
void main() { gl_Position = transpose(m) * vec4(select(pos, -pos, lessThan(pos, vec2(0.0))), 0.0, 1.0); }
