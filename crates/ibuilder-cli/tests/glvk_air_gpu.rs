#![cfg(all(target_os = "macos", feature = "glvk", feature = "shader-host-tools"))]

use std::path::{Path, PathBuf};
use std::process::Command;

fn host_tool_path(env_key: &str, name: &str) -> Option<PathBuf> {
    if let Ok(v) = std::env::var(env_key)
        && !v.is_empty()
        && Path::new(&v).is_file()
    {
        return Some(PathBuf::from(v));
    }
    let out = Command::new("which").arg(name).output().ok()?;
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !s.is_empty() {
            return Some(PathBuf::from(s));
        }
    }
    // Common Homebrew / Xcode / repo locations
    for dir in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/bin"),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/host-work-next/engine/dm/gfx/tools/spirv_cross_bin"
        ),
    ] {
        let p = Path::new(dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn translate_air(
    job: &ibuilder_glvk::air::AirJob,
    fn_name: &str,
    platform: ibuilder_air::TargetPlatform,
) -> Result<Vec<u8>, String> {
    let (min_major, min_minor) = match platform {
        ibuilder_air::TargetPlatform::MacOS => (14, 0),
        _ => (18, 0),
    };
    let argbuf0_layout = job.argbuf0_layout.as_ref().map(|v| {
        v.iter()
            .map(|s| ibuilder_air::ArgSlot {
                name: s.name.clone(),
                arg_id: s.arg_id,
                n: s.n,
            })
            .collect()
    });
    let opts = ibuilder_air::TranslateOptions {
        platform,
        min_major,
        min_minor,
        entry_name: fn_name.into(),
        binding_mode: if job.argument_buffer {
            ibuilder_air::BindingMode::ArgumentBuffer
        } else {
            ibuilder_air::BindingMode::Direct
        },
        expected_argbuf0_slots: job.expected_argbuf0_slots,
        argbuf0_layout,
        flip_vert_y: job.flip_vert_y,
        fixup_clipspace: job.fixup_clipspace,
        use_opname_for_user_attr: job.use_opname_for_user_attr,
        ..Default::default()
    };
    ibuilder_air::translate_spirv(&job.spv, &opts)
}

/// Compiles a small Metal render probe on macOS that draws one triangle using (vs_path, vs_fn) + (fs_path, fs_fn)
/// and prints the RGBA8 pixels at top-center (2,0) and bottom-center (2,3) of a 4x4 target.
fn render_probe_bin(tmp: &Path) -> PathBuf {
    let src = tmp.join("probe.m");
    let bin = tmp.join("probe");
    let code = r#"
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) { @autoreleasepool {
    // argv: vs_metallib vs_fn fs_metallib fs_fn mode ("vk" or "gl")
    if (argc < 6) return 2;
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    NSError *e = nil;
    id<MTLLibrary> vlib = [dev newLibraryWithURL:[NSURL fileURLWithPath:@(argv[1])] error:&e];
    if (!vlib) { fprintf(stderr, "vlib: %s\n", e.localizedDescription.UTF8String); return 3; }
    id<MTLLibrary> flib = [dev newLibraryWithURL:[NSURL fileURLWithPath:@(argv[3])] error:&e];
    if (!flib) { fprintf(stderr, "flib: %s\n", e.localizedDescription.UTF8String); return 4; }
    id<MTLFunction> vf = [vlib newFunctionWithName:@(argv[2])];
    id<MTLFunction> ff = [flib newFunctionWithName:@(argv[4])];
    if (!vf || !ff) { fprintf(stderr, "missing fn %s/%s\n", argv[2], argv[4]); return 5; }

    MTLVertexDescriptor *vd = [MTLVertexDescriptor vertexDescriptor];
    vd.attributes[0].format = MTLVertexFormatFloat4;
    vd.attributes[0].offset = 0;
    vd.attributes[0].bufferIndex = 30;
    vd.layouts[30].stride = 16;

    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = vf;
    pd.fragmentFunction = ff;
    pd.vertexDescriptor = vd;
    pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    id<MTLRenderPipelineState> ps = [dev newRenderPipelineStateWithDescriptor:pd error:&e];
    if (!ps) { fprintf(stderr, "pso: %s\n", e.localizedDescription.UTF8String); return 6; }

    // Triangle covering ONLY the upper half in Vulkan NDC (y in [-1, 0]) -> after flip_vert_y, covers y in [0, 1] (top of Metal texture).
    // For GL (no flip_vert_y, fixup_clipspace z=-0.5 -> z=0.25), covers y in [0, 1] (top of Metal texture) and z=-0.5 stays unclipped!
    float verts[12] = {
        -1.0f,  0.0f, -0.5f, 1.0f,
         1.0f,  0.0f, -0.5f, 1.0f,
         0.0f, -1.0f, -0.5f, 1.0f,
    };
    if (!strcmp(argv[5], "gl")) {
        verts[1] = 0.0f; verts[5] = 0.0f; verts[9] = 1.0f;
    }
    id<MTLBuffer> vb = [dev newBufferWithBytes:verts length:sizeof(verts) options:MTLResourceStorageModeShared];

    float tint[4] = {0.25f, 0.5f, 0.75f, 1.0f};
    id<MTLBuffer> ub = [dev newBufferWithBytes:tint length:sizeof(tint) options:MTLResourceStorageModeShared];

    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:4 height:4 mipmapped:NO];
    td.usage = MTLTextureUsageRenderTarget; td.storageMode = MTLStorageModeShared;
    id<MTLTexture> tex = [dev newTextureWithDescriptor:td];

    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor new];
    rp.colorAttachments[0].texture = tex;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;

    id<MTLCommandBuffer> cb = [[dev newCommandQueue] commandBuffer];
    id<MTLRenderCommandEncoder> re = [cb renderCommandEncoderWithDescriptor:rp];
    [re setRenderPipelineState:ps];
    [re setVertexBuffer:vb offset:0 atIndex:30];
    if (!strcmp(argv[5], "vk")) {
        [re setVertexBuffer:ub offset:0 atIndex:0];
        [re setFragmentBuffer:ub offset:0 atIndex:0];
    } else {
        // GL Tier 1 argument buffer at [[buffer(0)]]
        id<MTLArgumentEncoder> ve = [vf newArgumentEncoderWithBufferIndex:0];
        if (ve) {
            id<MTLBuffer> vab = [dev newBufferWithLength:ve.encodedLength options:MTLResourceStorageModeShared];
            [ve setArgumentBuffer:vab offset:0];
            [ve setBuffer:ub offset:0 atIndex:0];
            [re useResource:ub usage:MTLResourceUsageRead stages:MTLRenderStageVertex];
            [re setVertexBuffer:vab offset:0 atIndex:0];
        }
        id<MTLArgumentEncoder> fe = [ff newArgumentEncoderWithBufferIndex:0];
        if (fe) {
            id<MTLBuffer> fab = [dev newBufferWithLength:fe.encodedLength options:MTLResourceStorageModeShared];
            [fe setArgumentBuffer:fab offset:0];
            [fe setBuffer:ub offset:0 atIndex:0];
            [re useResource:ub usage:MTLResourceUsageRead stages:MTLRenderStageFragment];
            [re setFragmentBuffer:fab offset:0 atIndex:0];
        }
    }
    [re drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [re endEncoding];
    [cb commit]; [cb waitUntilCompleted];

    uint32_t px[16] = {0};
    [tex getBytes:px bytesPerRow:16 fromRegion:MTLRegionMake2D(0, 0, 4, 4) mipmapLevel:0];
    for (int i = 0; i < 16; i++) printf("%08x%c", px[i], i == 15 ? '\n' : ' ');
    return 0;
}}
"#;
    std::fs::write(&src, code).unwrap();
    let st = Command::new("clang")
        .args([
            "-O1",
            "-fobjc-arc",
            "-framework",
            "Foundation",
            "-framework",
            "Metal",
            "-o",
        ])
        .arg(&bin)
        .arg(&src)
        .status()
        .expect("clang failed");
    assert!(st.success(), "probe.m failed to compile");
    bin
}

fn compile_msl_to_metallib(msl_path: &Path, out_path: &Path) {
    let st = Command::new("xcrun")
        .args(["-sdk", "macosx", "metal", "-o"])
        .arg(out_path)
        .arg(msl_path)
        .status()
        .expect("xcrun metal failed");
    assert!(st.success(), "xcrun metal failed on {}", msl_path.display());
}

fn run_probe(
    bin: &Path,
    vs_lib: &Path,
    vs_fn: &str,
    fs_lib: &Path,
    fs_fn: &str,
    mode: &str,
) -> String {
    let out = Command::new(bin)
        .args([
            vs_lib.to_str().unwrap(),
            vs_fn,
            fs_lib.to_str().unwrap(),
            fs_fn,
            mode,
        ])
        .output()
        .expect("probe run failed");
    assert!(
        out.status.success(),
        "probe failed ({mode}): {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn vk_vertex_and_gl_shaders_air_match_msl_pixel_for_pixel_on_gpu() {
    let Some(glslang) = host_tool_path("GLSLANG", "glslangValidator") else {
        eprintln!("skipping GPU test: glslangValidator not found");
        return;
    };
    let Some(spvc) = host_tool_path("SPIRV_CROSS", "spirv-cross") else {
        eprintln!("skipping GPU test: spirv-cross not found");
        return;
    };

    let tmp = std::env::temp_dir().join(format!("glvk-air-gpu-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let tools = ibuilder_glvk::tools::ProcessLayerTools::new(spvc, glslang.clone());
    let probe = render_probe_bin(&tmp);

    // ---- 1. Vulkan vertex (flip_vert_y + push constants + vertex attribute + varying) + fragment ----
    let vk_in = tmp.join("vk_in");
    std::fs::create_dir_all(&vk_in).unwrap();
    let vk_vs_glsl = r#"#version 450
layout(location = 0) in vec4 in_pos;
layout(location = 0) out vec4 v_col;
layout(push_constant) uniform PC { vec4 tint; } pc;
void main() {
    gl_Position = vec4(in_pos.x, in_pos.y, 0.25, 1.0);
    v_col = pc.tint;
}
"#;
    let vk_fs_glsl = r#"#version 450
layout(location = 0) in vec4 v_col;
layout(location = 0) out vec4 out_col;
layout(push_constant) uniform PC { vec4 tint; } pc;
void main() {
    out_col = v_col * 0.5 + pc.tint * 0.5;
}
"#;
    std::fs::write(vk_in.join("tri.vert"), vk_vs_glsl).unwrap();
    std::fs::write(vk_in.join("tri.frag"), vk_fs_glsl).unwrap();
    for f in ["tri.vert", "tri.frag"] {
        let st = Command::new(&glslang)
            .args(["-V", "-o"])
            .arg(vk_in.join(format!("{f}.spv")))
            .arg(vk_in.join(f))
            .status()
            .unwrap();
        assert!(st.success(), "glslang failed on {f}");
    }
    let vk_layer =
        ibuilder_glvk::vk::build(&[vk_in.clone()], &tools, &tmp.join("vk_work"), 2).unwrap();
    assert_eq!(
        vk_layer.air.len(),
        2,
        "both VK vert and frag must be AIR-eligible"
    );
    let vk_out = tmp.join("vk_out");
    vk_layer.write(&vk_out).unwrap();

    let vk_vs_job = vk_layer
        .air
        .iter()
        .find(|j| j.flip_vert_y)
        .expect("VK vert job with flip_vert_y");
    let vk_fs_job = vk_layer
        .air
        .iter()
        .find(|j| !j.flip_vert_y)
        .expect("VK frag job");
    let vk_vs_fn = format!("vk_{}", vk_vs_job.name);
    let vk_fs_fn = format!("vk_{}", vk_fs_job.name);

    // Verify iOS target translates cleanly too
    assert!(translate_air(vk_vs_job, &vk_vs_fn, ibuilder_air::TargetPlatform::IOS).is_ok());
    assert!(translate_air(vk_fs_job, &vk_fs_fn, ibuilder_air::TargetPlatform::IOS).is_ok());

    // Build macOS AIR & MSL metallibs and compare pixels
    let vk_vs_air = tmp.join("vk_vs_air.metallib");
    let vk_fs_air = tmp.join("vk_fs_air.metallib");
    std::fs::write(
        &vk_vs_air,
        translate_air(vk_vs_job, &vk_vs_fn, ibuilder_air::TargetPlatform::MacOS).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &vk_fs_air,
        translate_air(vk_fs_job, &vk_fs_fn, ibuilder_air::TargetPlatform::MacOS).unwrap(),
    )
    .unwrap();

    let vk_vs_msl = tmp.join("vk_vs_msl.metallib");
    let vk_fs_msl = tmp.join("vk_fs_msl.metallib");
    compile_msl_to_metallib(
        &vk_out
            .join("vk/msl")
            .join(format!("{}.metal", vk_vs_job.name)),
        &vk_vs_msl,
    );
    compile_msl_to_metallib(
        &vk_out
            .join("vk/msl")
            .join(format!("{}.metal", vk_fs_job.name)),
        &vk_fs_msl,
    );

    let px_vk_msl = run_probe(&probe, &vk_vs_msl, &vk_vs_fn, &vk_fs_msl, &vk_fs_fn, "vk");
    let px_vk_air = run_probe(&probe, &vk_vs_air, &vk_vs_fn, &vk_fs_air, &vk_fs_fn, "vk");
    assert_eq!(
        px_vk_air, px_vk_msl,
        "VK vertex+frag AIR must match MSL pixel-for-pixel"
    );
    assert!(
        px_vk_air.contains("ffbf8040"),
        "expected non-black triangle pixels, got: {px_vk_air}"
    );
    assert!(
        px_vk_air.contains("00000000"),
        "expected half-screen coverage (verifies flip_vert_y), got: {px_vk_air}"
    );

    // ---- 2. OpenGL vertex (fixup_clipspace + argbuf0 + renamed varying + normal varying) + fragment ----
    let gl_in = tmp.join("gl_in");
    std::fs::create_dir_all(&gl_in).unwrap();
    let gl_vs_glsl = r#"#version 310 es
layout(location = 0) in vec4 a_pos;
uniform vec4 u_tint;
out vec4 v_col;
out vec4 half_var;
void main() {
    gl_Position = a_pos;
    v_col = u_tint;
    half_var = vec4(0.0, 0.25, 0.0, 0.0);
}
"#;
    let gl_fs_glsl = r#"#version 310 es
precision highp float;
uniform vec4 u_tint;
in vec4 v_col;
in vec4 half_var;
out vec4 o_col;
void main() {
    o_col = v_col * 0.5 + u_tint * 0.5 + half_var;
}
"#;
    std::fs::write(gl_in.join("tri.vert"), gl_vs_glsl).unwrap();
    std::fs::write(gl_in.join("tri.frag"), gl_fs_glsl).unwrap();

    let gl_layer =
        ibuilder_glvk::gl::build(&[gl_in.clone()], &tools, &tmp.join("gl_work"), 2, false).unwrap();
    assert_eq!(
        gl_layer.air.len(),
        2,
        "both GL vert and frag must be AIR-eligible"
    );
    let gl_out = tmp.join("gl_out");
    gl_layer.write(&gl_out).unwrap();

    let gl_vs_job = gl_layer
        .air
        .iter()
        .find(|j| j.fixup_clipspace)
        .expect("GL vert job with fixup_clipspace");
    let gl_fs_job = gl_layer
        .air
        .iter()
        .find(|j| !j.fixup_clipspace)
        .expect("GL frag job");
    let gl_vs_fn = format!("gl_{}", gl_vs_job.name);
    let gl_fs_fn = format!("gl_{}", gl_fs_job.name);

    // Verify iOS target translates cleanly too
    assert!(translate_air(gl_vs_job, &gl_vs_fn, ibuilder_air::TargetPlatform::IOS).is_ok());
    assert!(translate_air(gl_fs_job, &gl_fs_fn, ibuilder_air::TargetPlatform::IOS).is_ok());

    let gl_vs_air = tmp.join("gl_vs_air.metallib");
    let gl_fs_air = tmp.join("gl_fs_air.metallib");
    std::fs::write(
        &gl_vs_air,
        translate_air(gl_vs_job, &gl_vs_fn, ibuilder_air::TargetPlatform::MacOS).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &gl_fs_air,
        translate_air(gl_fs_job, &gl_fs_fn, ibuilder_air::TargetPlatform::MacOS).unwrap(),
    )
    .unwrap();

    let gl_vs_msl = tmp.join("gl_vs_msl.metallib");
    let gl_fs_msl = tmp.join("gl_fs_msl.metallib");
    compile_msl_to_metallib(
        &gl_out
            .join("gl/msl")
            .join(format!("{}.metal", gl_vs_job.name)),
        &gl_vs_msl,
    );
    compile_msl_to_metallib(
        &gl_out
            .join("gl/msl")
            .join(format!("{}.metal", gl_fs_job.name)),
        &gl_fs_msl,
    );

    let px_gl_msl = run_probe(&probe, &gl_vs_msl, &gl_vs_fn, &gl_fs_msl, &gl_fs_fn, "gl");
    let px_gl_air = run_probe(&probe, &gl_vs_air, &gl_vs_fn, &gl_fs_air, &gl_fs_fn, "gl");
    assert_eq!(
        px_gl_air, px_gl_msl,
        "GL vertex+frag AIR must match MSL pixel-for-pixel"
    );
    assert!(
        px_gl_air.contains("ffbfbf40"),
        "expected unclipped (fixup_clipspace z=-0.5->0.25) triangle pixels, got: {px_gl_air}"
    );

    // ---- 3. OpenGL shader with combined sampler2D (`u_tex` + `u_texSmplr` in spvDescriptorSetBuffer0) ----
    let gl2_in = tmp.join("gl2_in");
    std::fs::create_dir_all(&gl2_in).unwrap();
    let gl2_vs = r#"#version 310 es
layout(location = 0) in vec4 a_pos;
out vec2 uv;
out vec4 v_tint;
void main() {
    gl_Position = a_pos;
    uv = vec2(0.5, 0.5);
    v_tint = vec4(0.25, 0.5, 0.75, 1.0);
}
"#;
    let gl2_fs = r#"#version 310 es
precision highp float;
uniform sampler2D u_tex;
in vec2 uv;
in vec4 v_tint;
out vec4 o_col;
void main() {
    o_col = texture(u_tex, uv) * v_tint;
}
"#;
    std::fs::write(gl2_in.join("tex.vert"), gl2_vs).unwrap();
    std::fs::write(gl2_in.join("tex.frag"), gl2_fs).unwrap();
    let gl2_layer =
        ibuilder_glvk::gl::build(&[gl2_in.clone()], &tools, &tmp.join("gl2_work"), 2, false)
            .unwrap();
    assert_eq!(
        gl2_layer.air.len(),
        2,
        "GL textured shaders must be AIR-eligible"
    );
    for job in &gl2_layer.air {
        let fn_name = format!("gl_{}", job.name);
        let mac_lib = translate_air(job, &fn_name, ibuilder_air::TargetPlatform::MacOS)
            .unwrap_or_else(|e| panic!("GL textured AIR failed for {fn_name}: {e}"));
        let ios_lib = translate_air(job, &fn_name, ibuilder_air::TargetPlatform::IOS)
            .unwrap_or_else(|e| panic!("GL textured iOS AIR failed for {fn_name}: {e}"));
        assert!(mac_lib.starts_with(b"MTLB") && ios_lib.starts_with(b"MTLB"));
        assert!(
            mac_lib.windows(12).any(|w| w == b"user(v_tint)"),
            "varying must emit user(v_tint)"
        );
        ibuilder_air::oracle_load_metallib(&mac_lib, &fn_name, false)
            .unwrap_or_else(|e| panic!("MTLDevice failed to load {fn_name}: {e}"));
    }

    let _ = std::fs::remove_dir_all(&tmp);
}
