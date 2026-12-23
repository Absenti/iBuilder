#version 320 es
precision highp float;
in vec2 uv;
uniform bool on;
out vec4 color;
void main() { color = vec4(uv, 0.0, on ? 1.0 : 0.5); gl_FragDepth = uv.x; }
