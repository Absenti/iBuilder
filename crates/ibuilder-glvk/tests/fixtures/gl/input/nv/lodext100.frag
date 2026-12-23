#version 100
#extension GL_EXT_shader_texture_lod : enable
precision highp float;
uniform sampler2D tex;
uniform samplerCube sky;
void main() { gl_FragColor = texture2DLodEXT(tex, vec2(0.5), 1.0) + textureCubeLodEXT(sky, vec3(1.0), 2.0); }
