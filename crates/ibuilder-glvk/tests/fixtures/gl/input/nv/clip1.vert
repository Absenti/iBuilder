#version 450 core
uniform vec4 plane;
in vec4 position;
out vec2 uv;
void main() { gl_Position = position; uv = position.xy; gl_ClipDistance[0] = dot(position, plane); }
