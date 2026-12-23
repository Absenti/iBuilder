#define LOWPREC lowp
precision LOWPREC float; // default
precision /* c */ mediump /* d */ int; varying vec2 v;
uniform sampler2D t;
LOWPREC vec4 tint(LOWPREC vec4 c) { return c; }
void main() { gl_FragColor = tint(texture2D(t, v)); }
