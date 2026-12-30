#version 450
layout(location=0) in vec4 pos;
layout(set=0, binding=0) uniform U { vec4 v; } u[21];
layout(location=0) out vec4 a;
void main(){ a = pos + u[20].v + u[0].v; }
