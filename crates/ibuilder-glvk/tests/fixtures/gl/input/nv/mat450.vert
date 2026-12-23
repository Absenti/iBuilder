#version 450 core
uniform mat4x3 bones[2];
uniform mat3x4 world;
in vec4 p;
void main() { gl_Position = world * (bones[1] * p) + vec4(bones[0][0], 0.0); }
