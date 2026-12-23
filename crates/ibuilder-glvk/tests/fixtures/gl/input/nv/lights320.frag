#version 320 es
precision highp float;
struct Light { vec4 color; bool enabled; float unused; };
uniform Light lights[2];
out vec4 color;
void main() { color = mix(mix(lights[0].color, lights[1].color, 0.5), vec4(1.0), lights[1].enabled); }
