#pragma once
#include <cstddef>
#include <cstdint>

extern "C" {

// Translates a validated SPIR-V binary module into a loadable Apple .metallib container
// matching the nxnative Metal ABI.
//
// binding_mode:
//   0 = Direct ([[buffer(N)]], [[texture(N)]], [[sampler(N)]])
//   1 = ArgumentBuffer (spvDescriptorSetBuffer<set> at [[buffer(set)]])
//
// Returns 0 on success (caller frees *out_buf via air_ffi_free), non-zero on error
// with a diagnostic message in err_buf.
int air_ffi_translate_spirv(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    const char *entry_name, uint8_t binding_mode,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap);

// One member of the reflection's spvDescriptorSetBuffer0 (`<key>.json` `bindings[]`): the MSL path's layout, which the
// engine binds by. With a layout, every set-0 slot the translator emits must be named here (by the name SPIRV-Cross gives
// it: the variable's OpName, `<name>Smplr` for a combined image-sampler's sampler, `<smp>_w` for a border twin,
// `dm_border`) at exactly `arg_id`, and every member here must be emitted, or translation fails.
struct AirArgSlotC {
  const char *name;  // msl_name
  int32_t arg_id;    // [[id(arg_id)]]
  int32_t n;         // array length the reflection records, 0 when it records none
};

// argbuf0_layout_count < 0: no layout given (only expected_argbuf0_slots, when >= 0, is checked).

// flags bitmask for air_ffi_translate_spirv_ex (and ps_bx / ps_bf / vs_bv):
//   bit 0 (0x01): emit_vs_depth_variants (main0 GL depth rewrite + main0_z near=0)
//   bit 1 (0x02): enable_border_emu (dm_border + <smp>_w + function_constant(216) dm_border_off)
//   bit 2 (0x04): enable_blend_zero (dm_blend [[buffer(28)]] + function_constant(217) dm_blend_off)
//   bit 3 (0x08): emit_vs_geometry_capture (append main0_gs for vertex shaders)
//   bit 4 (0x10): rewrite_vp_base_instance (rewrite (*vp_c0)._m0[100].y to [[base_instance]])
//   bit 5 (0x20): early_fragment_tests (mark main0 fragment metadata with early_fragment_tests; ps_bx: main0_l, ps_bf: main0_f)
//   bit 6 (0x40): emit_ps_early_variant (emit main0_early twin in fragment shaders)
//   bit 7 (0x80): enable_metalwa (Apple AGX workarounds KK3/KK9)
//   bit 8 (0x100): emit_vs_discard (append main0_discard for vertex shaders)
//   bit 9 (0x200): enable_loop_guard (dm_loop [[buffer(28)]] containment for compute loops)
//   bit 10 (0x400): enable_zsnap (dm_zsnap FragCoord.z snap for fragment shaders)
//   bit 11 (0x800): enable_atomic_fadd (dm_atomic_add_f32 lowering for float-add CAS loops)
//   bit 12 (0x1000): flip_vert_y (negate gl_Position.y in vertex shaders, for Vulkan --flip-vert-y)
//   bit 13 (0x2000): fixup_clipspace (gl_Position.z = 0.5*z + 0.5*w on entry_name without _z, for OpenGL --fixup-clipspace)
//   bit 14 (0x4000): use_opname_for_user_attr (emit user(<OpName>) instead of user(locn<N>) for vertex outputs and fragment inputs, for OpenGL)
//   bit 15 (0x8000): discard_late (a fragment shader's discards set a flag, and its return discards once)
//   bit 16 (0x10000): ps_bx: mark main0_u with early_fragment_tests
//   bit 17 (0x20000): per_vertex (a pixel shader's dm_pv<L>_<v> inputs are vertex_value<float4>; min_major 26)
// tg_spill: the reflection's `tg_spill`, the bytes of shared memory each workgroup of a compute shader takes in the host's
// dm_tg [[buffer(30)]] instead of threadgroup memory (0: threadgroup memory). Any other count than the shader's own fails.
// discard_shape (here, in ps_bx and in ps_bf): null, or what the MSL's discard_unify made of the shader (unify_discards)
// typed_mask: a fragment shader's main0_u in the same library, as bits 2 to 6 of bx_mask below (0: none)
int air_ffi_translate_spirv_ex(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    const char *entry_name, uint8_t binding_mode,
    uint32_t flags,
    int32_t layer_from_loc, uint32_t layer_from_comp,
    int32_t expected_argbuf0_slots,
    const AirArgSlotC *argbuf0_layout, int32_t argbuf0_layout_count,
    const uint32_t *vs_pad_locs, size_t vs_pad_count,
    uint32_t tg_spill, const char *discard_shape, uint8_t typed_mask,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap);

// bx_mask bits for air_ffi_translate_ps_bx:
//   bit 0 (0x01): emit main0_a (alpha test)
//   bit 1 (0x02): emit main0_l (logic op)
//   bit 2 (0x04): emit main0_u (typed outputs)
//   bit 3 (0x08): entry_u_alpha
//   bit 4 (0x10): entry_u_logic
//   bit 5 (0x20): entry_u_dual
//   bit 6 (0x40): entry_u_depth
int air_ffi_translate_ps_bx(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    uint32_t flags,
    uint8_t bx_mask,
    int32_t expected_argbuf0_slots,
    const AirArgSlotC *argbuf0_layout, int32_t argbuf0_layout_count,
    const char *discard_shape,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap);

struct AirFetchCallC {
  uint32_t fc;
  const char *tex_name;
  uint32_t kind;         // 0 = varying, 1 = proj, 2 = frag_pos, 3 = tiled
  uint32_t varying_locn; // for kind 0 or 1
  int32_t frag_pos[6];   // for kind 2: [slot0, vec0, cmp0, slot1, vec1, cmp1]
};

int air_ffi_translate_ps_bf(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    uint32_t flags,
    int32_t expected_argbuf0_slots,
    const AirArgSlotC *argbuf0_layout, int32_t argbuf0_layout_count,
    const char *discard_shape,
    const AirFetchCallC *calls, size_t call_count,
    const uint32_t *fo_colors, size_t fo_count,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap);

struct AirVsShadowRuleC {
  uint32_t location;
  uint32_t float_slot;
  int32_t other_slot;    // -1 if none
  uint8_t other_is_sint; // 1 for int4, 0 for uint4
};

int air_ffi_translate_vs_bv(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    const char *entry_name, const char *entry_z_name,
    uint32_t flags,
    int32_t expected_argbuf0_slots,
    const AirArgSlotC *argbuf0_layout, int32_t argbuf0_layout_count,
    const uint32_t *vs_pad_locs, size_t vs_pad_count,
    const AirVsShadowRuleC *shadows, size_t shadow_count,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap);

}  // extern "C"
