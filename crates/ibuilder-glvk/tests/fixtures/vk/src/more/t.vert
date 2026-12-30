#version 450
layout(location=0) in vec4 pos;
layout(location=1) in vec3 nrm;
layout(set=0, binding=0) uniform U { mat4 mvp; int shift; } u;
layout(location=0) out vec4 a;
layout(location=1) out vec3 n;
void main(){ a = u.mvp * pos; n = nrm * float(gl_VertexIndex + u.shift); }
