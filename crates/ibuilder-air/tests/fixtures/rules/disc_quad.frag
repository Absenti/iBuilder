#version 450
// #4115: a pixel discarded, and returned, before a sample its neighbours take their mip level from. The discards raise dm_disc, one exit comes after the last sample. Its constants are powers of two: a product and a sum then give the same bits in one operation or in two
layout(location = 0) in vec4 v0;
layout(location = 1) in vec4 v1;
layout(location = 0) out vec4 o0;
layout(location = 1) out vec4 o1;
layout(set = 0, binding = 0) uniform sampler2D fp_t0;
layout(set = 0, binding = 1, std140) uniform C { vec4 k[8]; } fp_c1;
void main()
{
    bool a = fract(gl_FragCoord.x * 0.25 + v1.x * 0.015625) >= 0.5;
    if (a) discard;
    if (a) { o0 = vec4(1.0); return; }
    vec4 s = texture(fp_t0, v0.xy * 4.0);
    bool b = !(s.x * 0.5 + v1.y > 0.4 + fp_c1.k[1].x * 0.125);
    if (b) discard;
    if (b) return;
    vec4 t = texture(fp_t0, s.xy * 2.0 + v0.zw);
    vec4 d = vec4(dFdx(t.x), dFdy(s.y), fwidth(v1.z), 1.0);
    o0 = s + t;
    o1 = d * 0.25 + fp_c1.k[2];
}
