#version 450
layout(location=0) in vec4 col;
layout(set=0, binding=0) uniform F { vec4 k; } f;
layout(set=0, binding=1) uniform sampler2D tex;
layout(location=0) out vec4 o;
vec4 twice(vec4 v){ return texture(tex, v.xy) * f.k; }
void main(){ o = twice(col); }
