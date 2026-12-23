#version 320 es
precision highp float;
precision highp int;
uniform sampler2D tex, t2;
uniform highp sampler2DArray arr;
uniform highp sampler2DShadow sh;
uniform ivec2 step_;
in vec2 uv;
out vec4 color;
const int DX = 1, DY = -1;
const ivec2 K = ivec2(DX, DY);
vec4 fxaaOff(sampler2D s, vec2 p, const ivec2 d) { return textureLodOffset(s, p, 0.0, d); }
void main() {
    ivec2 o = step_ * 2;
    color = fxaaOff(tex, uv, o) + textureOffset(tex, uv, K) + textureOffset(tex, uv, o, 0.5) + texelFetchOffset(arr, ivec3(uv * 64.0, 1), 0, o);
    color += textureLodOffset(tex, uv + vec2(texelFetchOffset(t2, ivec2(uv * 8.0), 0, o).xy), 0.0, ivec2(1, 0));
    color += textureProjOffset(tex, vec3(uv, 1.0), o) + textureGradOffset(tex, uv, vec2(0.01), vec2(0.01), o) + vec4(textureOffset(sh, vec3(uv, 0.5), o));
}
