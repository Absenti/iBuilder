#version 110
#if (__VERSION__ >= 130)
out vec4 o_out[1];
#define gl_FragColor (o_out[0])
#endif
uniform sampler2DShadow u_shadow;
varying vec4 v_uv;
void main() { gl_FragColor = shadow2DProj(u_shadow, v_uv) * shadow2D(u_shadow, vec3(v_uv.xy, v_uv.z)); }
