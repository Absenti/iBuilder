#version 450
layout(location=0) in vec4 col;
layout(push_constant) uniform P { vec4 k; int i; } pc;
layout(location=0) out vec4 o;
layout(location=1) out vec4 o1;
void main(){ int j = pc.i * 65536; o = col + pc.k + float(j >> 16); o1 = col; }
