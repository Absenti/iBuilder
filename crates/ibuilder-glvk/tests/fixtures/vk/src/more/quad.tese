#version 450
layout(quads, equal_spacing, ccw) in;
layout(location=0) in vec4 b[];
void main(){ gl_Position = mix(mix(b[0], b[1], gl_TessCoord.x), mix(b[3], b[2], gl_TessCoord.x), gl_TessCoord.y); }
