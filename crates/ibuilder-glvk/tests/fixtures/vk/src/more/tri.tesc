#version 450
layout(vertices=3) out;
layout(location=0) in vec4 a[];
layout(location=1) in vec3 n[];
layout(set=0, binding=0) uniform U { vec4 level; int bias; } u;
layout(location=0) out vec4 b[];
layout(location=1) out vec3 m[];
layout(location=2) patch out vec4 centre;
void main(){
  b[gl_InvocationID] = a[gl_InvocationID];
  m[gl_InvocationID] = n[gl_InvocationID];
  int k = gl_InvocationID + u.bias;
  centre = (a[0] + a[1] + a[2]) / 3.0 + float(k);
  gl_TessLevelOuter[0]=u.level.x; gl_TessLevelOuter[1]=u.level.y; gl_TessLevelOuter[2]=u.level.z; gl_TessLevelInner[0]=u.level.w;
}
