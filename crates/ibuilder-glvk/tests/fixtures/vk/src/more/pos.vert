#version 450
layout(location=0) in vec4 pos;
layout(location=0) out vec4 a;
void main(){ a = pos; gl_Position = pos; }
