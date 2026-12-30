#version 450
layout(vertices=3) out;
layout(location=0) in mat4 a[];
layout(location=0) out vec4 b[];
void main(){ b[gl_InvocationID] = a[gl_InvocationID][1];
 gl_TessLevelOuter[0]=2; gl_TessLevelOuter[1]=2; gl_TessLevelOuter[2]=2; gl_TessLevelInner[0]=2; }
