#version 120
varying vec2 uv;
float trunc(float x) { return x < 0.0 ? -floor(abs(x)) : floor(x); }
float bias(float t, float b) { return t / (((1.0 / b - 2.0) * (1.0 - t)) + 1.0); }
void main() { float v = bias(fract(uv.x), 0.5) + trunc(uv.y); gl_FragColor = vec4(v); }
