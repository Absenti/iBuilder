#version 450
// A pixel shader that reads its attributes as the triangle's vertices hold them (Ampere's LDTRAM): one at the three vertices, one at the third alone, beside an interpolated one, and in a branch
// after a discard. Its constants are powers of two: a product and a sum then give the same bits in one operation or in two
layout(location = 0) in vec4 v0;
layout(location = 67) flat in vec4 dm_pv1_0;
layout(location = 68) flat in vec4 dm_pv1_1;
layout(location = 69) flat in vec4 dm_pv1_2;
layout(location = 75) flat in vec4 dm_pv3_2;
layout(location = 0) out vec4 o0;
layout(location = 1) out vec4 o1;
layout(set = 0, binding = 0) uniform sampler2D fp_t0;
layout(set = 0, binding = 1, std140) uniform C { vec4 k[8]; } fp_c1;
void main()
{
    vec4 s = texture(fp_t0, v0.xy * 4.0);
    if (s.w + v0.z < 0.25) discard;
    vec4 e = dm_pv1_1 - dm_pv1_0;
    vec4 f = dm_pv1_2 - dm_pv1_0;
    o0 = vec4(e.x, f.y, dm_pv1_0.z, 1.0) * 0.5;
    o1 = s;
    if (floatBitsToUint(dm_pv3_2.x) > 7u && fp_c1.k[3].x > 0.0)
        o1 = vec4(e.yz, dm_pv3_2.yw) + s * 0.25;
}
