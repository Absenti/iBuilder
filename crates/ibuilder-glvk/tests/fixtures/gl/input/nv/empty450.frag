#version 450
#define EMPTY_DECL(x)
#define DECL_TEXTURE_REGISTER(name, slot) layout(binding = slot) uniform sampler2D name;
EMPTY_DECL(a);
DECL_TEXTURE_REGISTER(FOWTexture, 6);
struct S { vec4 tint; };;;
in vec2 uv;
out vec4 color;
void main() {
	if (uv.x < 0.0) discard;;
	color = texture(FOWTexture, uv);
};;
