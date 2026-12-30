#version 450
// #1723: `discard; return;` several times over. A return behind the conditions of two earlier discards goes too, and the last one gives its place to the one exit
layout(location = 0) in vec4 v0;
layout(location = 0) out vec4 o0;
layout(set = 0, binding = 1, std140) uniform C { vec4 k[8]; } fp_c1;
void main()
{
    vec4 p = floor(gl_FragCoord * 0.5);
    bool a = mod(p.x + p.y, 3.0) < 1.0;
    if (a) discard;
    bool b = v0.x < fp_c1.k[0].y * 0.5;
    if (b) discard;
    bool c = v0.y > 0.75;
    if (a) { if (b) { o0 = v0; return; } }
    if (b) { o0 = vec4(0.5); return; }
    o0 = vec4(v0.xyz * (c ? 2.0 : 1.0), 1.0);
}
