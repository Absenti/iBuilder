#version 450
layout(vertices=4) out;
layout(location=0) in vec4 a[];
layout(location=1) in vec3 n[];
layout(location=0) out vec4 b[];
void main(){
  b[gl_InvocationID] = a[gl_InvocationID] + vec4(n[gl_InvocationID], 0);
  gl_TessLevelOuter[0]=4; gl_TessLevelOuter[1]=4; gl_TessLevelOuter[2]=4; gl_TessLevelOuter[3]=4; gl_TessLevelInner[0]=2; gl_TessLevelInner[1]=2;
}
