#version 450
layout(isolines) in;
layout(location=0) in vec4 b[];
void main(){ gl_Position = mix(b[0], b[1], gl_TessCoord.x); }
