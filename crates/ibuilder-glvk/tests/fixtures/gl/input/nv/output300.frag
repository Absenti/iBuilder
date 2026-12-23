#version 300 es
precision mediump float;
#define WRITE gl_FragColor
vec4 color() { return 0.25.rrrr + vec4(0.5.xx, 0.0.r, 0.5); }
void main() { WRITE = color(); }
