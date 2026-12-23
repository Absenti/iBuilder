#version 450 core
uniform sampler1D s1;
uniform sampler1DArray s1a;
uniform sampler2D s2;
uniform ivec2 step_;
in vec4 uv;
out vec4 color;
void main() {
    const ivec2 o = step_ * 2;
    color = textureOffset(s1, uv.x, o.x) + textureOffset(s1a, uv.xy, o.x) + textureOffset(s2, uv.xy, o) + texelFetchOffset(s2, ivec2(uv.xy), 0, o)
          + textureProjOffset(s1, uv.xy, o.x) + textureProjLodOffset(s2, uv.xyz, 1.0, o) + textureProjGradOffset(s2, uv, vec2(0.01), vec2(0.01), o);
}
