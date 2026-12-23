#version 320 es
precision highp float;
layout(location = 0) in vec4 pos;
void main() { gl_Position = pos + vec4(3.0, 0.0, 0.0, 0.0); }
