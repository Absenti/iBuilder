#version 450 core
layout(location = 0) in vec4 position;
uniform vec4 planes[2];
void main() {
    gl_Position = position;
    gl_ClipDistance[0] = dot(position, planes[0]);
    gl_ClipDistance[1] = dot(position, planes[1]);
}
