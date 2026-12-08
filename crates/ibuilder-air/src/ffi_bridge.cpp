#include "airbc.h"
#include "metallib.h"

#include <cstdlib>
#include <cstring>
#include <vector>

namespace {

mtlb::Platform to_platform(uint8_t p) {
  switch (p) {
    case 1: return mtlb::Platform::IOS;
    case 2: return mtlb::Platform::IOSSimulator;
    default: return mtlb::Platform::MacOS;
  }
}

void init_module_common(airbc::Module &m, mtlb::Platform plat, mtlb::Version min_os,
                        mtlb::Target &out_target, mtlb::Version &out_air, mtlb::Version &out_lang) {
  out_target = mtlb::make_target(plat, min_os);
  out_air = mtlb::air_version(plat, out_target.os_version);
  out_lang = (out_air.major > 2 || (out_air.major == 2 && out_air.minor >= 7))
                 ? mtlb::Version{3, 2}
                 : mtlb::Version{3, 1};

  char triple_buf[96];
  mtlb::triple(plat, out_target.os_version, triple_buf, sizeof(triple_buf));
  m.triple = triple_buf;
  m.datalayout =
      "e-p:64:64:64-i1:8:8-i8:8:8-i16:16:16-i32:32:32-i64:64:64-f32:32:32-f64:64:64-"
      "v16:16:16-v24:32:32-v32:32:32-v48:64:64-v64:64:64-v96:128:128-v128:128:128-"
      "v192:256:256-v256:256:256-v512:512:512-v1024:1024:1024-n8:16:32";
  m.sourceFileName = "ibuilder_air_ref.metal";

  auto *i32 = m.intTy(32);
  auto *sdk_arr_ty = m.arrayTy(i32, 2);
  auto *sdk_arr = m.constAggregate(sdk_arr_ty, {m.constInt(i32, 18), m.constInt(i32, 0)});
  auto *f0 = m.mdNode({m.mdValue(m.constInt(i32, 2)), m.mdString("SDK Version"), m.mdValue(sdk_arr)});
  auto *f1 = m.mdNode({m.mdValue(m.constInt(i32, 1)), m.mdString("wchar_size"), m.mdValue(m.constInt(i32, 4))});
  auto *f2 = m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("frame-pointer"), m.mdValue(m.constInt(i32, 2))});
  auto *f3 = m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_device_buffers"), m.mdValue(m.constInt(i32, 31))});
  auto *f4 = m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_constant_buffers"), m.mdValue(m.constInt(i32, 31))});
  auto *f5 = m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_threadgroup_buffers"), m.mdValue(m.constInt(i32, 31))});
  auto *f6 = m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_textures"), m.mdValue(m.constInt(i32, 128))});
  auto *f7 = m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_read_write_textures"), m.mdValue(m.constInt(i32, 8))});
  auto *f8 = m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_samplers"), m.mdValue(m.constInt(i32, 16))});
  m.addNamedMD("llvm.module.flags", {f0, f1, f2, f3, f4, f5, f6, f7, f8});

  m.addNamedMD("air.compile_options", {
      m.mdNode({m.mdString("air.compile.denorms_disable")}),
      m.mdNode({m.mdString("air.compile.fast_math_enable")}),
      m.mdNode({m.mdString("air.compile.framebuffer_fetch_enable")}),
  });
  m.addNamedMD("llvm.ident", {m.mdNode({m.mdString("ibuilder-air 0.1")})});
  m.addNamedMD("air.version", {m.mdNode({
      m.mdValue(m.constInt(i32, out_air.major)),
      m.mdValue(m.constInt(i32, out_air.minor)),
      m.mdValue(m.constInt(i32, 0)),
  })});
  m.addNamedMD("air.language_version", {m.mdNode({
      m.mdString("Metal"),
      m.mdValue(m.constInt(i32, out_lang.major)),
      m.mdValue(m.constInt(i32, out_lang.minor)),
      m.mdValue(m.constInt(i32, 0)),
  })});
  m.addNamedMD("air.source_file_name", {m.mdNode({m.mdString(m.sourceFileName)})});
}

int serialize_metallib(const airbc::Module &m, const mtlb::Target &target,
                       mtlb::Function &fn_meta, uint8_t **out_buf, size_t *out_len) {
  std::vector<uint8_t> bc = airbc::writeBitcode(m);
  if (bc.empty()) return 1;
  fn_meta.bitcode = bc.data();
  fn_meta.bitcode_size = bc.size();
  size_t total = mtlb::library_size(&fn_meta, 1);
  if (total == 0) return 3;
  auto *buf = static_cast<uint8_t *>(std::malloc(total));
  if (!buf) return 2;
  mtlb::write(buf, target, &fn_meta, 1);
  *out_buf = buf;
  *out_len = total;
  return 0;
}

const airbc::AttrSet *make_fn_attrs(airbc::Module &m) {
  return m.attrSet({
      airbc::Attr::get("nounwind"),
      airbc::Attr::get("willreturn"),
      airbc::Attr::str("no-builtins"),
      airbc::Attr::str("unsafe-fp-math", "true"),
      airbc::Attr::str("no-infs-fp-math", "true"),
      airbc::Attr::str("no-nans-fp-math", "true"),
      airbc::Attr::str("no-signed-zeros-fp-math", "true"),
  });
}

}  // namespace

extern "C" {

namespace {
int emit_ref_vertex_impl(uint8_t platform, uint16_t min_major, uint16_t min_minor, uint8_t **out_buf, size_t *out_len) {
  if (!out_buf || !out_len) return 1;
  airbc::Module m;
  mtlb::Target target;
  mtlb::Version air_v, lang_v;
  init_module_common(m, to_platform(platform), {min_major, min_minor}, target, air_v, lang_v);

  auto *i32 = m.intTy(32);
  auto *f32 = m.floatTy();
  auto *f4 = m.vecTy(f32, 4);
  auto *f2 = m.vecTy(f32, 2);
  auto *cbuf_ptr = m.ptrTy(f4, 2);  // constant float4*
  auto *ret_ty = m.literalStructTy({f4, f2}, /*packed=*/true);

  auto *fty = m.fnTy(ret_ty, {f4, f2, cbuf_ptr});
  auto *fn = m.addFunction("main0", fty);
  fn->attrs = m.attrList(
      {airbc::Attr::get("nounwind"), airbc::Attr::get("willreturn"), airbc::Attr::str("no-builtins")},
      {},
      {{}, {}, {airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::get("align", 16), airbc::Attr::str("air-buffer-no-alias")}});

  auto *bb = m.addBlock(fn, "entry");
  airbc::Builder b(m, bb);
  auto *u_val = b.load(f4, fn->args[2], 16, "u");
  auto *pos = b.binop(airbc::BinOpc::FAdd, fn->args[0], u_val, airbc::FMF_Fast, "pos");
  auto *agg0 = b.insertValue(m.constUndef(ret_ty), pos, {0});
  auto *agg1 = b.insertValue(agg0, fn->args[1], {1});
  b.ret(agg1);

  // !air.vertex metadata matching nxnative ABI: [[position]], [[user(locn0)]], [[attribute(0)]], [[attribute(1)]], [[buffer(0)]]
  auto *out_pos = m.mdNode({m.mdString("air.position"), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"), m.mdString("gl_Position")});
  auto *out_uv = m.mdNode({m.mdString("air.vertex_output"), m.mdString("user(locn0)"), m.mdString("air.arg_type_name"), m.mdString("float2"), m.mdString("air.arg_name"), m.mdString("v_uv")});
  auto *in_pos = m.mdNode({m.mdValue(m.constInt(i32, 0)), m.mdString("air.vertex_input"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"), m.mdString("pos")});
  auto *in_uv = m.mdNode({m.mdValue(m.constInt(i32, 1)), m.mdString("air.vertex_input"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 1)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("float2"), m.mdString("air.arg_name"), m.mdString("uv")});
  auto *in_u = m.mdNode({
      m.mdValue(m.constInt(i32, 2)), m.mdString("air.buffer"),
      m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 1)),
      m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
      m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_name"), m.mdString("float4"),
      m.mdString("air.arg_name"), m.mdString("u"),
  });
  m.addNamedMD("air.vertex", {m.mdNode({m.mdValue(fn), m.mdNode({out_pos, out_uv}), m.mdNode({in_pos, in_uv, in_u})})});

  const mtlb::VertexAttribute vattrs[2] = {
      {"pos", 0, true, 6},  // MTLDataTypeFloat4 = 6
      {"uv", 1, true, 4},   // MTLDataTypeFloat2 = 4
  };
  mtlb::Function fn_meta;
  fn_meta.name = "main0";
  fn_meta.type = mtlb::FunctionType::Vertex;
  fn_meta.air = air_v;
  fn_meta.language = lang_v;
  fn_meta.attributes = vattrs;
  fn_meta.num_attributes = 2;
  return serialize_metallib(m, target, fn_meta, out_buf, out_len);
}

}  // namespace

// The emitters build modules from fixed inputs, but airbc reports a broken invariant by throwing: no exception may cross the C ABI.
int air_ffi_emit_ref_vertex(uint8_t platform, uint16_t min_major, uint16_t min_minor, uint8_t **out_buf, size_t *out_len) {
  try {
    return emit_ref_vertex_impl(platform, min_major, min_minor, out_buf, out_len);
  } catch (...) {
    return 4;
  }
}

namespace {
int emit_ref_fragment_impl(uint8_t platform, uint16_t min_major, uint16_t min_minor, uint8_t **out_buf, size_t *out_len) {
  if (!out_buf || !out_len) return 1;
  airbc::Module m;
  mtlb::Target target;
  mtlb::Version air_v, lang_v;
  init_module_common(m, to_platform(platform), {min_major, min_minor}, target, air_v, lang_v);

  auto *i8 = m.intTy(8);
  auto *i32 = m.intTy(32);
  auto *f32 = m.floatTy();
  auto *f2 = m.vecTy(f32, 2);
  auto *f4 = m.vecTy(f32, 4);
  auto *cbuf_ptr = m.ptrTy(f4, 2);
  auto *ret_ty = m.literalStructTy({f4}, /*packed=*/true);

  // [[function_constant(0)]] bool DM_YFLIP
  auto *fc_init = m.addGlobal("_Z8DM_YFLIP.MTL_FC_INIT_0_b", i8, /*addrSpace=*/2, m.constUndef(i8),
                              /*align=*/1, airbc::Link_Internal, /*unnamedAddr=*/1, /*isConstant=*/true);
  fc_init->section = "air.fc_initializer";
  fc_init->externallyInitialized = true;

  auto *fty = m.fnTy(ret_ty, {f2, cbuf_ptr});
  auto *fn = m.addFunction("main0", fty);
  fn->attrs = m.attrList(
      {airbc::Attr::get("nounwind"), airbc::Attr::get("willreturn"), airbc::Attr::str("no-builtins")},
      {},
      {{}, {airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::get("align", 16), airbc::Attr::str("air-buffer-no-alias")}});

  auto *bb = m.addBlock(fn, "entry");
  airbc::Builder b(m, bb);
  auto *fc_val = b.load(i8, fc_init, 1, "fc");
  auto *is_zero = b.icmp(/*ICMP_EQ=*/32, fc_val, m.constInt(i8, 0), "is_zero");
  auto *uv_x = b.extractElement(fn->args[0], m.constInt(i32, 0), "uvx");
  auto *uv_y = b.extractElement(fn->args[0], m.constInt(i32, 1), "uvy");
  auto *inv_y = b.binop(airbc::BinOpc::FSub, m.constFloat(1.0f), uv_y, airbc::FMF_Fast, "invy");
  auto *y = b.select(is_zero, uv_y, inv_y, "y", airbc::FMF_Fast);

  auto *base_vec = m.constAggregate(f4, {m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(1.0f)});
  auto *v0 = b.insertElement(base_vec, uv_x, m.constInt(i32, 0));
  auto *v1 = b.insertElement(v0, y, m.constInt(i32, 1));
  auto *tint = b.load(f4, fn->args[1], 16, "tint");
  auto *col = b.binop(airbc::BinOpc::FMul, v1, tint, airbc::FMF_Fast, "col");
  auto *ret = b.insertValue(m.constUndef(ret_ty), col, {0});
  b.ret(ret);

  auto *rt0 = m.mdNode({m.mdString("air.render_target"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 0)), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"), m.mdString("col")});
  auto *in_uv = m.mdNode({m.mdValue(m.constInt(i32, 0)), m.mdString("air.fragment_input"), m.mdString("user(locn0)"), m.mdString("air.center"), m.mdString("air.perspective"), m.mdString("air.arg_type_name"), m.mdString("float2"), m.mdString("air.arg_name"), m.mdString("v_uv")});
  auto *in_tint = m.mdNode({
      m.mdValue(m.constInt(i32, 1)), m.mdString("air.buffer"),
      m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 1)),
      m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
      m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_name"), m.mdString("float4"),
      m.mdString("air.arg_name"), m.mdString("tint"),
  });
  m.addNamedMD("air.fragment", {m.mdNode({m.mdValue(fn), m.mdNode({rt0}), m.mdNode({in_uv, in_tint})})});
  m.addNamedMD("air.function_constants", {m.mdNode({m.mdValue(fc_init), m.mdString("bool"), m.mdString("DM_YFLIP"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(m.intTy(1), 1))})});

  const mtlb::FunctionConstant fc_meta[1] = {
      {"DM_YFLIP", 53, 0, 1},  // MTLDataTypeBool = 53
  };
  mtlb::Function fn_meta;
  fn_meta.name = "main0";
  fn_meta.type = mtlb::FunctionType::Fragment;
  fn_meta.air = air_v;
  fn_meta.language = lang_v;
  fn_meta.constants = fc_meta;
  fn_meta.num_constants = 1;
  return serialize_metallib(m, target, fn_meta, out_buf, out_len);
}

}  // namespace

// The emitters build modules from fixed inputs, but airbc reports a broken invariant by throwing: no exception may cross the C ABI.
int air_ffi_emit_ref_fragment(uint8_t platform, uint16_t min_major, uint16_t min_minor, uint8_t **out_buf, size_t *out_len) {
  try {
    return emit_ref_fragment_impl(platform, min_major, min_minor, out_buf, out_len);
  } catch (...) {
    return 4;
  }
}

namespace {
int emit_ref_compute_impl(uint8_t platform, uint16_t min_major, uint16_t min_minor, uint8_t **out_buf, size_t *out_len) {
  if (!out_buf || !out_len) return 1;
  airbc::Module m;
  mtlb::Target target;
  mtlb::Version air_v, lang_v;
  init_module_common(m, to_platform(platform), {min_major, min_minor}, target, air_v, lang_v);

  auto *i32 = m.intTy(32);
  auto *i64 = m.intTy(64);
  auto *f32 = m.floatTy();
  auto *f4 = m.vecTy(f32, 4);
  auto *dev_ptr = m.ptrTy(f4, 1);

  auto *fty = m.fnTy(m.voidTy(), {dev_ptr, dev_ptr, i32});
  auto *fn = m.addFunction("main0", fty);
  fn->attrs = m.attrList(
      {airbc::Attr::get("nounwind"), airbc::Attr::get("willreturn"), airbc::Attr::str("no-builtins")},
      {},
      {{airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::str("air-buffer-no-alias")},
       {airbc::Attr::get("writeonly"), airbc::Attr::get("nocapture"), airbc::Attr::str("air-buffer-no-alias")},
       {}});

  auto *bb = m.addBlock(fn, "entry");
  airbc::Builder b(m, bb);
  auto *idx = b.cast(airbc::CastOpc::ZExt, fn->args[2], i64, "idx");
  auto *src_p = b.gep(f4, fn->args[0], {idx}, true, "srcp");
  auto *src_v = b.load(f4, src_p, 16, "srcv");
  auto *two = m.constAggregate(f4, {m.constFloat(2.0f), m.constFloat(2.0f), m.constFloat(2.0f), m.constFloat(2.0f)});
  auto *scaled = b.binop(airbc::BinOpc::FMul, src_v, two, airbc::FMF_Fast, "scaled");
  auto *dst_p = b.gep(f4, fn->args[1], {idx}, true, "dstp");
  b.store(scaled, dst_p, 16);
  b.retVoid();

  auto *b0 = m.mdNode({
      m.mdValue(m.constInt(i32, 0)), m.mdString("air.buffer"),
      m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 1)),
      m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 1)),
      m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_name"), m.mdString("float4"),
      m.mdString("air.arg_name"), m.mdString("src"),
  });
  auto *b1 = m.mdNode({
      m.mdValue(m.constInt(i32, 1)), m.mdString("air.buffer"),
      m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 1)), m.mdValue(m.constInt(i32, 1)),
      m.mdString("air.read_write"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 1)),
      m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)),
      m.mdString("air.arg_type_name"), m.mdString("float4"),
      m.mdString("air.arg_name"), m.mdString("dst"),
  });
  auto *gid = m.mdNode({m.mdValue(m.constInt(i32, 2)), m.mdString("air.thread_position_in_grid"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("gid")});
  m.addNamedMD("air.kernel", {m.mdNode({m.mdValue(fn), m.mdNode({}), m.mdNode({b0, b1, gid})})});

  mtlb::Function fn_meta;
  fn_meta.name = "main0";
  fn_meta.type = mtlb::FunctionType::Kernel;
  fn_meta.air = air_v;
  fn_meta.language = lang_v;
  return serialize_metallib(m, target, fn_meta, out_buf, out_len);
}

}  // namespace

// The emitters build modules from fixed inputs, but airbc reports a broken invariant by throwing: no exception may cross the C ABI.
int air_ffi_emit_ref_compute(uint8_t platform, uint16_t min_major, uint16_t min_minor, uint8_t **out_buf, size_t *out_len) {
  try {
    return emit_ref_compute_impl(platform, min_major, min_minor, out_buf, out_len);
  } catch (...) {
    return 4;
  }
}

void air_ffi_free(uint8_t *buf) {
  std::free(buf);
}

}  // extern "C"
