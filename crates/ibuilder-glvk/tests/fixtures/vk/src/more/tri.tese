#version 450
layout(triangles, fractional_odd_spacing, cw) in;
layout(location=0) in vec4 b[];
layout(location=1) in vec3 m[];
layout(location=2) patch in vec4 centre;
layout(set=0, binding=1) uniform sampler2D height;
layout(location=0) out vec4 col;
void main(){
  vec4 p = gl_TessCoord.x*b[0] + gl_TessCoord.y*b[1] + gl_TessCoord.z*b[2];
  int i = gl_PrimitiveID * 3 + 1;
  col = centre + vec4(m[0] + m[1] + m[2], float(i));
  gl_Position = p + textureLod(height, p.xy, 0.0);
}
