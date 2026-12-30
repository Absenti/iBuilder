//! nxnative 100a5f2's tests of `dmsh_rewrite.discard_unify` (dm/gfx/tests/test_dmsh_discard_unify.py, without the Metal compile) and of `sparse_storage_inline`
//! (test_dmsh_storage_bounds.py), on the same texts: `tests/data/discard_unify/{fur,dither}.metal` are the test's FUR and DITHER, written out by the Python.
use ibuilder_shader::{blend, side, steps};

fn fur() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/discard_unify/fur.metal"
    ))
    .unwrap()
}

fn dither() -> String {
    std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/data/discard_unify/dither.metal"
    ))
    .unwrap()
}

const EARLY_EXIT: &str =
    "    if (dm_disc)\n    {\n        discard_fragment();\n        return out;\n    }\n";

fn untouched(src: &str) {
    let (out, k) = blend::discard_unify(src);
    assert_eq!(k, 0);
    assert_eq!(out, src);
}

#[test]
fn fur_nested_return_and_second_discard_unified() {
    let fur = fur();
    let (guarded, _) = blend::blend_zero(&fur).unwrap();
    let (cleaned, k1) = blend::discard_outputs(&guarded);
    assert_eq!(k1, 2);
    let (out, k2) = blend::discard_unify(&cleaned);
    assert_eq!(k2, 2);
    assert!(out.contains("    bool dm_disc = false;\n"));
    assert!(out.contains("    dm_disc |= (_146);\n"));
    assert!(out.contains("    dm_disc |= (!_212);\n"));
    assert_eq!(out.matches("discard_fragment();").count(), 1);
    assert_eq!(out.matches("return out;").count(), 2);
    assert!(out.contains(EARLY_EXIT));
    // the implicit-LOD sample between the discards stays outside any discard branch (quad derivatives kept)
    assert!(
        out.find("t0.sample(s0, in.m_37.xy + float2(0.1, 0.2))")
            .unwrap()
            < out.find("discard_fragment();").unwrap()
    );
    // idempotent
    untouched(&out);
}

#[test]
fn standalone_without_prior_discard_outputs() {
    let fur = fur();
    let (out, k) = blend::discard_unify(&fur);
    assert_eq!(k, 2);
    assert_eq!(out.matches("discard_fragment();").count(), 1);
    assert_eq!(out.matches("return out;").count(), 2);
    assert!(!out.contains("out.m_46.x = 0.0;"));
}

#[test]
fn dither_two_top_level_discards_with_intervening_branch() {
    let d = dither();
    let (out, k) = blend::discard_unify(&d);
    assert_eq!(k, 2);
    assert_eq!(out.matches("discard_fragment();").count(), 1);
    assert_eq!(out.matches("return out;").count(), 2);
    assert!(out.contains("    dm_disc |= (!_167);\n"));
    assert!(out.contains("    dm_disc |= (_333);\n"));
}

#[test]
fn last_discard_without_early_return_emits_single_end_discard() {
    let src = dither().replace("    if (_333)\n    {\n        return out;\n    }\n", "");
    let (guarded, _) = blend::blend_zero(&src).unwrap();
    let (out, k) = blend::discard_unify(&guarded);
    assert_eq!(k, 2);
    assert_eq!(out.matches("discard_fragment();").count(), 1);
    assert_eq!(out.matches("return out;").count(), 1);
    assert!(out.contains("    if (dm_disc)\n    {\n        discard_fragment();\n    }\n    dm_blend0(out, dm_blend);\n    return out;\n"));
}

#[test]
fn single_or_no_early_return_is_left_untouched() {
    let d = dither();
    untouched(&d.replace("    if (_333)\n    {\n        discard_fragment();\n    }\n    if (_333)\n    {\n        return out;\n    }\n", ""));
    untouched(
        &d.replace("    if (!_167)\n    {\n        return out;\n    }\n", "")
            .replace("    if (_333)\n    {\n        return out;\n    }\n", ""),
    );
}

#[test]
fn nested_discard_or_else_clause_is_left_untouched() {
    let d = dither();
    let first = "    if (!_167)\n    {\n        discard_fragment();\n    }\n";
    untouched(&d.replace(first, "    if (gl_FragCoord.y > 0.0)\n    {\n        if (!_167)\n        {\n            discard_fragment();\n        }\n    }\n"));
    untouched(&d.replace(
        first,
        "    if (!_167)\n    {\n        discard_fragment();\n    }\n    else\n    {\n    }\n",
    ));
}

#[test]
fn unsafe_intervening_code_is_left_untouched() {
    let d = dither();
    let at = "    float _240 = gl_FragCoord.y;\n";
    for extra in [
        "    for (int i = 0; i < 2; i++) { _240 += 1.0; }\n",
        "    atomic_fetch_add_explicit((device atomic_uint*)0, 1u, memory_order_relaxed);\n",
        "    (*spvDescriptorSet0.fp_s0)._m0[0] = 1u;\n",
        "    if (gl_FragCoord.w > 0.5)\n    {\n        out.m_46 = float4(1.0);\n        return out;\n    }\n",
    ] {
        untouched(&d.replace(at, &format!("{at}{extra}")));
    }
    untouched(&d.replace(at, &format!("    out.m_46.x = 1.0;\n{at}")));
    untouched(&d.replace(
        "    bool _167 = gl_FragCoord.x > 4.0;\n",
        "    bool _167 = gl_FragCoord.x > 4.0;\n    _167 = gl_FragCoord.y > 4.0;\n",
    ));
    let shared = side::shared_body(&fur()).expect("FUR has a shared body");
    untouched(&shared);
}

#[test]
fn single_discard_early_return_deferred_past_implicit_lod_sample() {
    let src = concat!(
        "struct main0_out\n{\n    float4 c [[color(0)]];\n};\n",
        "fragment main0_out main0(texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]], float4 gl_FragCoord [[position]])\n{\n",
        "    main0_out out = {};\n",
        "    bool _1 = gl_FragCoord.x < 0.5;\n",
        "    if (_1)\n    {\n        discard_fragment();\n    }\n",
        "    if (_1)\n    {\n        return out;\n    }\n",
        "    float4 _2 = t0.sample(s0, gl_FragCoord.xy);\n",
        "    out.c = _2;\n",
        "    return out;\n}\n",
    );
    let (out, k) = blend::discard_unify(src);
    assert_eq!(k, 1);
    assert!(out.contains("    bool dm_disc = false;\n"));
    assert!(out.contains("    dm_disc |= (_1);\n"));
    assert!(
        out.find("t0.sample(s0, gl_FragCoord.xy)").unwrap()
            < out.find("discard_fragment();").unwrap()
    );
    assert!(out.find("discard_fragment();").unwrap() < out.find("out.c = _2;").unwrap());
    untouched(&out);
}

#[test]
fn single_discard_void_main0_and_explicit_lod_not_deferred() {
    let void_src = concat!(
        "fragment void main0(texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]], float4 gl_FragCoord [[position]])\n{\n",
        "    bool _1 = gl_FragCoord.x < 0.5;\n",
        "    if (_1)\n    {\n        discard_fragment();\n    }\n",
        "    if (_1)\n    {\n        return;\n    }\n",
        "    float4 _2 = t0.sample(s0, gl_FragCoord.xy);\n",
        "    float _3 = _2.x + 1.0;\n",
        "    return;\n}\n",
    );
    let (out, k) = blend::discard_unify(void_src);
    assert_eq!(k, 1);
    assert!(out.contains("        discard_fragment();\n        return;\n"));
    assert!(
        out.find("t0.sample(s0, gl_FragCoord.xy)").unwrap()
            < out.find("discard_fragment();").unwrap()
    );

    // Explicit level(0.0) does not need deferring for a single discard
    let explicit_lod = void_src.replace(
        "t0.sample(s0, gl_FragCoord.xy)",
        "t0.sample(s0, gl_FragCoord.xy, level(0.0))",
    );
    untouched(&explicit_lod);

    // simd_is_helper_thread acts as a barrier
    let helper_barrier = void_src.replace(
        "    float4 _2 =",
        "    bool _h = simd_is_helper_thread();\n    float4 _2 =",
    );
    untouched(&helper_barrier);
}

#[test]
fn sparse_storage_helpers_plain_static_but_inline_in_a_mesh_stage() {
    let src = "using namespace metal;\n\nstatic inline __attribute__((always_inline))\nuint dmsh_sparse_storage_load(bool c, uint a, uint b)\n{\n    return c ? a : b;\n}\n";
    let plain = steps::sparse_storage_inline(src, "cs");
    assert!(plain.contains("\nstatic\nuint dmsh_sparse_storage_load("));
    assert!(steps::sparse_storage_inline(&plain, "ms").contains(
        "\nstatic inline __attribute__((always_inline))\nuint dmsh_sparse_storage_load("
    ));
    assert_eq!(steps::sparse_storage_inline(&plain, "ps"), plain);
}

#[test]
fn discard_unify_wraps_discard_before_loop_with_convergent_op_in_simd_all() {
    let hw_src = concat!(
        "#include <metal_stdlib>\n#include <simd/simd.h>\n\nusing namespace metal;\n\n",
        "template<typename T>\ninline T spvQuadBroadcast(T value, uint lane)\n{\n    return quad_broadcast(value, lane);\n}\n\n",
        "struct main0_out\n{\n    float4 m_69 [[color(0)]];\n};\n\n",
        "fragment main0_out main0(float4 gl_FragCoord [[position]], device const uint* counts [[buffer(0)]], device const float* data [[buffer(1)]])\n{\n",
        "    main0_out out = {};\n",
        "    uint idx = uint(gl_FragCoord.x) + uint(gl_FragCoord.y) * 16u;\n",
        "    uint _193 = counts[idx];\n",
        "    bool _199 = _193 != 0u;\n",
        "    if (!_199)\n    {\n        discard_fragment();\n    }\n",
        "    if (!_199)\n    {\n        out.m_69.x = 0.0;\n        return out;\n    }\n",
        "    bool _278 = gl_FragCoord.y < 15.0;\n",
        "    if (!_278)\n    {\n        discard_fragment();\n    }\n",
        "    if (!_278)\n    {\n        out.m_69.x = 0.0;\n        return out;\n    }\n",
        "    float acc = 0.0;\n",
        "    if (_193 > 0u)\n    {\n        uint i = 0u;\n        do\n        {\n            acc += data[i & 255u];\n            i++;\n        } while (!(i >= _193));\n    }\n",
        "    float q = spvQuadBroadcast(acc, 3u);\n",
        "    out.m_69 = float4(acc + q, 0.0, 0.0, 1.0);\n",
        "    return out;\n}\n",
    );
    let (guarded, _) = blend::blend_zero(hw_src).unwrap();
    let (cleaned, k1) = blend::discard_outputs(&guarded);
    assert_eq!(k1, 2);
    let (out, k2) = blend::discard_unify(&cleaned);
    assert_eq!(k2, 2);
    assert_eq!(blend::discard_late(&out).1, 0);
    untouched(&out);
    assert_eq!(out.matches("discard_fragment();").count(), 1);
    assert_eq!(out.matches("if (!simd_all(dm_disc))").count(), 1);
    assert_eq!(out.matches("if (!dm_disc)").count(), 1);
    assert!(
        out.find("dm_disc |= (!_278);").unwrap() < out.find("if (!simd_all(dm_disc))").unwrap()
    );
    assert!(out.find("if (!simd_all(dm_disc))").unwrap() < out.find("if (_193 > 0u)").unwrap());
    assert!(out.find("spvQuadBroadcast(acc, 3u)").unwrap() < out.find("if (!dm_disc)").unwrap());
    assert!(
        out.find("dm_blend0(out, dm_blend);").unwrap() < out.find("discard_fragment();").unwrap()
    );

    // Bare void shader without trailing return
    let bare_void = concat!(
        "#include <metal_stdlib>\n#include <simd/simd.h>\n\nusing namespace metal;\n\n",
        "fragment void main0(float4 gl_FragCoord [[position]], device const uint* counts [[buffer(0)]], texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]])\n{\n",
        "    uint cnt = counts[uint(gl_FragCoord.x) & 15u];\n",
        "    bool _10 = cnt == 0u;\n",
        "    if (_10)\n    {\n        discard_fragment();\n    }\n",
        "    float acc = 0.0;\n",
        "    if (cnt > 0u)\n    {\n        uint i = 0u;\n        do\n        {\n            acc += t0.sample(s0, gl_FragCoord.xy * 0.01).x;\n            i++;\n        } while (!(i >= cnt));\n    }\n",
        "}\n",
    );
    let (out_bv, k_bv) = blend::discard_unify(bare_void);
    assert_eq!(k_bv, 1);
    assert_eq!(out_bv.matches("discard_fragment();").count(), 1);
    assert!(
        out_bv.contains("        return;\n    }\n    }\n    discard_fragment();\n    return;\n")
    );
}

#[test]
fn discard_late_defers_post_discard_outputs_and_respects_stores() {
    let leaf = concat!(
        "#include <metal_stdlib>\n#include <simd/simd.h>\n\nusing namespace metal;\n\n",
        "struct main0_out\n{\n    float4 m_75 [[color(0)]];\n    float4 m_77 [[color(1)]];\n};\n\n",
        "struct main0_in\n{\n    float4 m_62 [[user(locn0)]];\n};\n\n",
        "fragment main0_out main0(main0_in in [[stage_in]], texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]])\n{\n",
        "    main0_out out = {};\n",
        "    float4 _130 = t0.sample(s0, in.m_62.xy * 0.0625);\n",
        "    bool _154 = in.m_62.z > _130.x;\n",
        "    if (_154)\n    {\n        discard_fragment();\n    }\n",
        "    bool _212 = in.m_62.w > 0.0;\n",
        "    if (!_212)\n    {\n        float4 _224 = t0.sample(s0, in.m_62.xy);\n        bool _236 = _224.w >= 0.1;\n        if (!_236)\n        {\n            discard_fragment();\n        }\n    }\n",
        "    float4 _288 = t0.sample(s0, in.m_62.yx);\n",
        "    out.m_75.x = _288.x;\n",
        "    out.m_77 = _288;\n",
        "    return out;\n}\n",
    );
    let (out, n) = blend::discard_late(leaf);
    assert_eq!(n, 2);
    assert_eq!(out.matches("dm_late = true;").count(), 2);
    assert_eq!(out.matches("discard_fragment();").count(), 1);
    assert!(out.contains("    main0_out out = {};\n    bool dm_late = false;\n"));
    assert!(out.ends_with("    out.m_77 = _288;\n    if (dm_late)\n    {\n        discard_fragment();\n        return out;\n    }\n    return out;\n}\n"));
    // Idempotent
    assert_eq!(blend::discard_late(&out).1, 0);
    // Writable device buffer leaves it untouched
    let with_store = leaf.replace(
        "sampler s0 [[sampler(0)]])",
        "sampler s0 [[sampler(0)]], device uint* b0 [[buffer(1)]])",
    );
    assert_eq!(blend::discard_late(&with_store).1, 0);
    // const device is allowed
    let with_ro = leaf.replace(
        "sampler s0 [[sampler(0)]])",
        "sampler s0 [[sampler(0)]], const device uint* b0 [[buffer(1)]])",
    );
    assert_eq!(blend::discard_late(&with_ro).1, 2);
}
