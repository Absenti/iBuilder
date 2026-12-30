#version 450
layout(location=0) in vec4 pos;
layout(set=0, binding=0) uniform U { mat4 mvp; int n; } u;
layout(location=0) out vec4 col;
void main(){ col = pos * float(u.n + gl_InstanceIndex); gl_Position = u.mvp * pos; }
