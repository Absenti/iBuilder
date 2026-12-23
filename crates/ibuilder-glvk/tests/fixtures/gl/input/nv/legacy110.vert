#version 110
#if (__VERSION__ >= 130)
layout(std140) uniform b_Transform { mat4 u_proj; };
#else
uniform mat4 u_proj;
#endif
#define COLOR gl_FrontColor
attribute vec4 a_pos;
varying vec4 v_uv;
void main() { v_uv = a_pos; COLOR = a_pos; gl_Position = u_proj * a_pos; }
