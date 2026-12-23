#version 320 es
precision highp float;
#define RECT sampler2DRect
precision highp RECT; precision mediump sampler2D;
uniform sampler2D tex;
out vec4 c;
void main() { c = texture(tex, vec2(0.5)); }
