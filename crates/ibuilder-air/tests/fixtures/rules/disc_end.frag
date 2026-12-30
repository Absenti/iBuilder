#version 450
// two discards and one return of the first's pixels, then a sample before the second: the exit takes the last place that is safe, before main's return
layout(location = 0) in vec4 v0;
layout(location = 0) out vec4 o0;
layout(location = 1) out vec4 o1;
layout(set = 0, binding = 0) uniform sampler2D fp_t0;
void main()
{
    bool a = v0.x < 0.3;
    if (a) discard;
    if (a) return;
    bool b = v0.y < 0.25;
    if (b) discard;
    o0 = vec4(v0.xy, 0.0, 1.0);
    o1 = texture(fp_t0, v0.zw);
}
