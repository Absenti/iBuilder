#version 450
// #4513: a loop between a discard and an operation of the whole quad: it runs unless every lane is discarded, and one discard ends the shader
layout(location = 0) in vec4 v0;
layout(location = 0) out vec4 o0;
layout(set = 0, binding = 0) uniform sampler2D fp_t0;
layout(set = 0, binding = 1, std140) uniform C { vec4 k[8]; } fp_c1;
void main()
{
    bool a = all(bvec2(fract(gl_FragCoord.y * 0.25) < 0.5, v0.x > 0.2));
    if (a) discard;
    vec4 s = vec4(0.0);
    int n = int(v0.y * 7.9) & 7;
    int i = 0;
    do { s += fp_c1.k[i & 7]; i++; } while (i < n && i < 8);
    vec4 t = texture(fp_t0, s.xy * 0.125 + v0.zw);
    bool b = t.x < 0.1;
    if (b) discard;
    vec4 g = dFdx(s) + t;
    o0 = s * 0.125 + g;
}
