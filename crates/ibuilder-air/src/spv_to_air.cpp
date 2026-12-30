#include "spv_to_air.h"
#include "spirv_grammar.gen.h"

#include "airbc.h"
#include "metallib.h"
#include "spirv2air/budget.h"
#include "spirv2air/cleanup.h"
#include "spirv2air/cse.h"
#include "spirv2air/instsimplify.h"
#include "spirv2air/mem2reg.h"
#include "spirv2air/simplifycfg.h"

#include <algorithm>
#include <functional>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <deque>
#include <exception>
#include <map>
#include <set>
#include <stdexcept>
#include <optional>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace {

void set_err(char *buf, size_t cap, const std::string &msg) {
  if (!buf || cap == 0) return;
  std::snprintf(buf, cap, "%s", msg.c_str());
}

// Malformed SPIR-V found deep inside a lowering (e.g. an operand id the module never defined): thrown where returning a
// status is impractical and reported as status 3 like every other malformed-input check.
struct SpvMalformed : std::runtime_error {
  using std::runtime_error::runtime_error;
};

// Status for the exception in flight at an FFI boundary: SpvMalformed -> 3 (malformed), BudgetExceeded -> 2 (unsupported:
// the shader keeps its .metal), anything else -> 5 (internal).
int status_of_current_exception(char *err_buf, size_t err_cap) {
  try {
    throw;
  } catch (const SpvMalformed &e) {
    set_err(err_buf, err_cap, e.what());
    return 3;
  } catch (const spirv2air::BudgetExceeded &e) {
    set_err(err_buf, err_cap, e.what());
    return 2;
  } catch (const std::exception &e) {
    set_err(err_buf, err_cap, e.what());
    return 5;
  } catch (...) {
    set_err(err_buf, err_cap, "internal C++ exception");
    return 5;
  }
}

std::string decode_spv_str(const uint32_t *words, size_t count) {
  std::string s;
  for (size_t i = 0; i < count; ++i) {
    uint32_t w = words[i];
    for (int b = 0; b < 4; ++b) {
      char ch = static_cast<char>((w >> (8 * b)) & 0xff);
      if (ch == '\0') return s;
      s.push_back(ch);
    }
  }
  return s;
}

// Words occupied by the SPIR-V literal string starting at `words` (at most `count`): the word holding the NUL terminator
// ends it, and the bytes after the terminator in that word must be 0. Returns 0 when no such word exists.
size_t spv_literal_string_words(const uint32_t *words, size_t count) {
  for (size_t i = 0; i < count; ++i) {
    const uint32_t w = words[i];
    for (int b = 0; b < 4; ++b) {
      if (((w >> (8 * b)) & 0xff) == 0) {
        return (b == 3 || (w >> (8 * (b + 1))) == 0) ? i + 1 : 0;
      }
    }
  }
  return 0;
}

mtlb::Platform to_platform(uint8_t p) {
  switch (p) {
    case 1: return mtlb::Platform::IOS;
    case 2: return mtlb::Platform::IOSSimulator;
    default: return mtlb::Platform::MacOS;
  }
}

// SPIR-V constants
constexpr uint32_t kSpvMagic = 0x07230203u;
// Opcodes (SpvOp), enumerants (SC_*, Dec_*, BI_*, EM_*, EMode_*, Dim_*, Scope_*, GroupOp_*, ImgOp_*, ...),
// GLSL.std.450 instruction numbers, spv_min_word_count and glsl_std_450_name/operand_count all come from
// spirv_grammar.gen.h, which build.rs generates from the vendored Khronos grammar (crates/ibuilder-air/spirv-grammar/).
// Never write a SPIR-V number by hand here: the test `translator_spirv_numbers_come_from_the_grammar` rejects it.
using namespace spv_grammar;

struct SpvType {
  enum Kind { Void, Bool, Int, Float, Vector, Matrix, Array, Struct, Pointer, Image, Sampler, SampledImage, Function };
  Kind kind = Void;
  uint32_t width = 0;
  bool is_signed = false;
  uint32_t elem_id = 0;
  uint32_t count = 0;
  uint32_t storage_class = 0;
  uint32_t image_dim = Dim_2D; // SPIR-V Dim
  uint32_t image_depth = 0;   // 1=depth
  uint32_t image_arrayed = 0; // 1=array
  uint32_t image_ms = 0;      // 1=multisampled
  uint32_t image_sampled = 1; // 1=sampled, 2=storage
  uint32_t image_format = ImgFmt_Unknown; // SPIR-V Image Format
  bool is_buffer_block = false;
  uint32_t array_stride = 0;
  bool stride_wrapped = false;
  struct MatMemberLayout {
    bool row_major = false;
    uint32_t matrix_stride = 0;
    uint32_t major_count = 0;    // C for ColMajor, R for RowMajor
    uint32_t minor_count = 0;    // R for ColMajor, C for RowMajor
    bool stride_wrapped = false; // each major vector wrapped in { vec<minor>, [pad x i8] }
    uint32_t mat_tid = 0;
    airbc::Type *mem_mat_ty = nullptr;
    airbc::Type *major_vec_ty = nullptr;
    std::vector<bool> arr_level_wrapped; // outer-to-inner wrap flags for arrays of matrices
  };
  std::vector<uint32_t> members;
  std::vector<uint32_t> member_air_idx;
  std::unordered_map<uint32_t, MatMemberLayout> member_mat_layouts;
  airbc::Type *air_ty = nullptr;
  uint32_t depth = 0;  // nesting depth (scalars 0), bounded by kMaxTypeDepth
};

uint32_t air_natural_align(airbc::Type *ty, int depth = 0) {
  if (!ty || depth > 16) return 4;
  switch (ty->kind) {
    case airbc::Type::Int: return std::min(8u, std::max(1u, (ty->n + 7) / 8));
    case airbc::Type::Half: return 2;
    case airbc::Type::Float: return 4;
    case airbc::Type::Double: return 8;
    case airbc::Type::Pointer: return 8;
    case airbc::Type::Vector: {
      uint32_t ea = air_natural_align(ty->elem, depth + 1);
      uint32_t n = (ty->n == 3) ? 4 : ty->n;
      return std::min(16u, ea * n);
    }
    case airbc::Type::Array: return air_natural_align(ty->elem, depth + 1);
    case airbc::Type::Struct: {
      uint32_t ma = 1;
      for (auto *e : ty->elems) ma = std::max(ma, air_natural_align(e, depth + 1));
      return std::min(16u, ma);
    }
    default: return 4;
  }
}

uint32_t air_exact_size(airbc::Type *ty, int depth = 0) {
  if (!ty || depth > 32) return 4;
  switch (ty->kind) {
    case airbc::Type::Int: return std::max(1u, (ty->n + 7) / 8);
    case airbc::Type::Half: return 2;
    case airbc::Type::Float: return 4;
    case airbc::Type::Double: return 8;
    case airbc::Type::Pointer: return 8;
    case airbc::Type::Vector: {
      uint32_t es = air_exact_size(ty->elem, depth + 1);
      uint32_t n = (ty->n == 3) ? 4 : ty->n;
      return es * n;
    }
    case airbc::Type::Array: {
      uint64_t sz = static_cast<uint64_t>(air_exact_size(ty->elem, depth + 1)) * std::max(1u, ty->n);
      return static_cast<uint32_t>(std::min<uint64_t>(sz, UINT32_MAX / 2));
    }
    case airbc::Type::Struct: {
      uint64_t sum = 0;
      for (auto *e : ty->elems) sum += air_exact_size(e, depth + 1);
      return static_cast<uint32_t>(std::min<uint64_t>(sum, UINT32_MAX / 2));
    }
    default: return 4;
  }
}

bool is_valid_metal_image_type(const SpvType &t) {
  if (t.kind != SpvType::Image) return false;
  if (t.image_depth == 1 && t.image_sampled == 2) return false;
  switch (t.image_dim) {
    case Dim_1D: return t.image_depth != 1 && !t.image_ms;
    case Dim_2D: return !t.image_ms || t.image_sampled != 2;
    case Dim_3D: return t.image_depth != 1 && !t.image_arrayed && !t.image_ms;
    case Dim_Cube: return !t.image_ms;
    case Dim_Buffer: return t.image_depth != 1 && !t.image_arrayed && !t.image_ms;
    default: return false;
  }
}

std::string image_air_suffix(const SpvType &t) {
  if (t.image_dim == Dim_Buffer) return "texture_buffer_1d";
  std::string kind = (t.image_depth == 1) ? "depth_" : "texture_";
  if (t.image_dim == Dim_1D) kind += "1d";
  else if (t.image_dim == Dim_2D) kind += "2d";
  else if (t.image_dim == Dim_3D) kind += "3d";
  else if (t.image_dim == Dim_Cube) kind += "cube";
  else kind += "2d";
  if (t.image_ms) kind += "_ms";
  if (t.image_arrayed) kind += "_array";
  return kind;
}

template <typename T>
class IdTable {
 public:
  explicit IdTable(uint32_t bound = 0) { init(bound); }

  void init(uint32_t bound) {
    if (bound > 0 && bound <= (1u << 20)) {
      dense_ = true;
      vec_.assign(bound, T{});
      has_.assign(bound, 0);
      sparse_.clear();
    } else {
      dense_ = false;
      vec_.clear();
      has_.clear();
      sparse_.clear();
    }
  }

  size_t count(uint32_t id) const {
    if (dense_ && id < has_.size()) return has_[id] ? 1 : 0;
    return sparse_.count(id);
  }

  T &operator[](uint32_t id) {
    if (dense_ && id < has_.size()) {
      if (!has_[id]) {
        has_[id] = 1;
        vec_[id] = T{};
      }
      return vec_[id];
    }
    return sparse_[id];
  }

  struct Ptr {
    uint32_t first;
    T &second;
    Ptr *operator->() { return this; }
  };

  struct ConstPtr {
    uint32_t first;
    const T &second;
    ConstPtr *operator->() { return this; }
  };

  struct Iter {
    bool valid = false;
    uint32_t id = 0;
    T *val = nullptr;
    bool operator==(const Iter &o) const { return valid == o.valid && (!valid || (id == o.id && val == o.val)); }
    bool operator!=(const Iter &o) const { return !(*this == o); }
    Ptr operator*() const { return {id, *val}; }
    Ptr operator->() const { return {id, *val}; }
  };

  struct ConstIter {
    bool valid = false;
    uint32_t id = 0;
    const T *val = nullptr;
    bool operator==(const ConstIter &o) const { return valid == o.valid && (!valid || (id == o.id && val == o.val)); }
    bool operator!=(const ConstIter &o) const { return !(*this == o); }
    ConstPtr operator*() const { return {id, *val}; }
    ConstPtr operator->() const { return {id, *val}; }
  };

  Iter find(uint32_t id) {
    if (dense_ && id < has_.size()) {
      if (!has_[id]) return {};
      return {true, id, &vec_[id]};
    }
    auto it = sparse_.find(id);
    if (it == sparse_.end()) return {};
    return {true, id, &it->second};
  }

  ConstIter find(uint32_t id) const {
    if (dense_ && id < has_.size()) {
      if (!has_[id]) return {};
      return {true, id, &vec_[id]};
    }
    auto it = sparse_.find(id);
    if (it == sparse_.end()) return {};
    return {true, id, &it->second};
  }

  const T &at(uint32_t id) const {
    if (dense_ && id < has_.size()) {
      if (!has_[id]) throw std::out_of_range("IdTable::at");
      return vec_[id];
    }
    return sparse_.at(id);
  }

  T &at(uint32_t id) {
    if (dense_ && id < has_.size()) {
      if (!has_[id]) throw std::out_of_range("IdTable::at");
      return vec_[id];
    }
    return sparse_.at(id);
  }

  Iter end() { return {}; }
  ConstIter end() const { return {}; }

  void clear() {
    if (dense_) {
      std::fill(has_.begin(), has_.end(), 0);
    }
    sparse_.clear();
  }

 private:
  bool dense_ = false;
  std::vector<T> vec_;
  std::vector<uint8_t> has_;
  std::unordered_map<uint32_t, T> sparse_;
};

// The texel an image holds, from its Sampled Type: the ONE place the declaration (`image_msl_name`), the read / fetch,
// the write and the sample / gather lowerings take it from, so they cannot disagree on a texture's element type.
// A depth image is float. Metal textures hold float, half, int or uint texels; any other Sampled Type is None (refused).
enum class TexelKind { None, F32, F16, U32, S32 };

TexelKind image_texel_kind(const SpvType &t, const IdTable<SpvType> &types) {
  if (t.kind != SpvType::Image) return TexelKind::None;
  if (t.image_depth == 1) return TexelKind::F32;
  auto eit = types.find(t.elem_id);
  if (eit == types.end()) return TexelKind::None;
  const SpvType &e = eit->second;
  if (e.kind == SpvType::Float && e.width == 32) return TexelKind::F32;
  if (e.kind == SpvType::Float && e.width == 16) return TexelKind::F16;
  if (e.kind == SpvType::Int && e.width == 32) return e.is_signed ? TexelKind::S32 : TexelKind::U32;
  return TexelKind::None;
}

// The `.v4*` suffix of the air.read_* / air.write_* intrinsic for that texel (MSL texture<T>::read / write compile to these names)
const char *texel_air_suffix(TexelKind k) {
  switch (k) {
    case TexelKind::F32: return "v4f32";
    case TexelKind::F16: return "v4f16";
    case TexelKind::U32: return "u.v4i32";
    case TexelKind::S32: return "s.v4i32";
    default: return "";
  }
}

// Whether a value's scalar element (the SPIR-V type of an OpImageRead / Fetch result or of an OpImageWrite texel) is the
// image's texel. Signedness is not compared: AIR integers have none, and the intrinsic's `.u` / `.s` follows the image.
bool texel_matches_scalar(TexelKind k, const SpvType &scalar) {
  switch (k) {
    case TexelKind::F32: return scalar.kind == SpvType::Float && scalar.width == 32;
    case TexelKind::F16: return scalar.kind == SpvType::Float && scalar.width == 16;
    case TexelKind::U32:
    case TexelKind::S32: return scalar.kind == SpvType::Int && scalar.width == 32;
    default: return false;
  }
}

std::string image_msl_name(const SpvType &t, const IdTable<SpvType> &types, bool wide = false) {
  std::string acc = (t.image_sampled == 2) ? "read_write" : (t.image_ms || t.image_dim == Dim_Buffer) ? "read" : "sample";
  std::string elem = "float";
  switch (image_texel_kind(t, types)) {
    case TexelKind::F16: elem = "half"; break;
    case TexelKind::U32: elem = wide ? "ulong" : "uint"; break;
    case TexelKind::S32: elem = "int"; break;
    default: break;
  }
  if (t.image_dim == Dim_Buffer) return "texture_buffer<" + elem + ", " + acc + ">";
  std::string base = (t.image_depth == 1) ? "depth" : "texture";
  if (t.image_dim == Dim_1D) base += "1d";
  else if (t.image_dim == Dim_2D) base += "2d";
  else if (t.image_dim == Dim_3D) base += "3d";
  else if (t.image_dim == Dim_Cube) base += "cube";
  else base += "2d";
  if (t.image_ms) base += "_ms";
  if (t.image_arrayed) base += "_array";
  return base + "<" + elem + ", " + acc + ">";
}

constexpr uint32_t kPoolMin = 33;
// A buffer variable decorated DescriptorSet kAirDirectBufferSet is not a member of an argument buffer in either binding
// mode: it is a direct [[buffer(Binding)]] argument of the entry point. tess.rs gives the lowered hull and domain
// shaders the engine's buffers this way (nvn_tess.inc: hull 24-29, domain 14-15). Keep in sync with
// ibuilder_air::tess::DIRECT_SET.
constexpr int32_t kAirDirectBufferSet = 0x7d000000;

bool is_word_char(char c) {
  return (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9') || c == '_';
}

bool is_pool_fallback(const std::string &name) {
  if (name.empty()) return false;
  for (char c : name) {
    if (!is_word_char(c)) return false;
  }
  const std::string pat = "_cb0_40000000";
  size_t from = 1;
  while (from < name.size()) {
    size_t pos = name.find(pat, from);
    if (pos == std::string::npos) break;
    size_t after = pos + pat.size();
    if (after == name.size() || name[after] == '_') return true;
    from = pos + 1;
  }
  return false;
}

bool is_pool_image_name(const std::string &name) {
  size_t k = 0;
  while (k < name.size() && name[k] >= 'a' && name[k] <= 'z') ++k;
  return k > 0 && name.compare(k, 2, "_i") == 0;
}

bool decode_ubo_tex_ok(const std::string &name) {
  size_t i = 0;
  while (i < name.size() && name[i] >= 'a' && name[i] <= 'z') ++i;
  if (i == 0 || name.compare(i, 2, "_t") != 0) return false;
  size_t k = i + 2;
  while (k <= name.size()) {
    if (name.compare(k, 3, "_cb") == 0) {
      size_t d0 = k + 3, d = d0;
      while (d < name.size() && name[d] >= '0' && name[d] <= '9') ++d;
      if (d > d0 && d < name.size() && name[d] == '_') {
        size_t h0 = d + 1, h = h0;
        while (h < name.size() && ((name[h] >= '0' && name[h] <= '9') || (name[h] >= 'A' && name[h] <= 'F'))) ++h;
        if (h > h0) {
          uint64_t slots = 0, hex = 0;
          for (size_t x = d0; x < d; ++x) slots = slots * 10 + static_cast<uint64_t>(name[x] - '0');
          for (size_t x = h0; x < h; ++x) {
            uint64_t v = (name[x] >= '0' && name[x] <= '9') ? static_cast<uint64_t>(name[x] - '0')
                                                            : static_cast<uint64_t>(10 + name[x] - 'A');
            hex = (hex << 4) | v;
          }
          uint64_t tb = slots & 0xffffull;
          int64_t sb = (slots >> 16) ? static_cast<int64_t>(slots >> 16) - 1 : static_cast<int64_t>(tb);
          uint64_t ty = hex >> 28;
          return (tb >= 3 && tb <= 16) && (ty == 0 || ty == 1 || ty == 3) &&
                 (ty != 1 || sb == 2 || (sb >= 3 && sb <= 16));
        }
      }
    }
    if (k < name.size() && is_word_char(name[k])) ++k;
    else break;
  }
  return false;
}

bool is_pool_row_fetch(const std::string &name) {
  return name.size() >= 13 && name.compare(name.size() - 13, 13, "_cb0_40000001") == 0;
}

bool is_pool_candidate(const std::string &name, uint32_t count) {
  if (count < kPoolMin) return false;
  if (is_pool_fallback(name)) return true;
  std::string base = name;
  if (base.size() > 5 && base.compare(base.size() - 5, 5, "Smplr") == 0) {
    base.resize(base.size() - 5);
  }
  return decode_ubo_tex_ok(base);
}

std::string image_metal_struct_name(const SpvType &t) {
  if (t.image_dim == Dim_Buffer) return "struct.metal::texture_buffer";
  std::string base = (t.image_depth == 1) ? "struct.metal::depth" : "struct.metal::texture";
  if (t.image_dim == Dim_1D) base += "1d";
  else if (t.image_dim == Dim_2D) base += "2d";
  else if (t.image_dim == Dim_3D) base += "3d";
  else if (t.image_dim == Dim_Cube) base += "cube";
  else base += "2d";
  if (t.image_ms) base += "_ms";
  if (t.image_arrayed) base += "_array";
  return base;
}

struct SpvVar {
  uint32_t id = 0;
  uint32_t ptr_type_id = 0;
  uint32_t pointee_type_id = 0;
  uint32_t storage_class = 0;
  uint32_t init_id = 0;
  std::string name;
  int32_t location = -1;
  int32_t component = -1;
  int32_t builtin = -1;
  int32_t set = 0;
  int32_t binding = -1;
  bool flat = false;
  bool no_perspective = false;
  // `Centroid` / `Sample`: where a fragment input is interpolated (SPIRV-Cross: `centroid_` / `sample_` + perspective)
  bool centroid = false;
  bool sample = false;
  bool non_writable = false;
  // `Index` of a fragment output: 1 = the second source of dual-source blending ([[color(N), index(1)]])
  uint32_t index = 0;
};

struct SpvConst {
  uint32_t type_id = 0;
  uint64_t raw = 0;
  bool is_spec = false;
  int32_t spec_id = -1;
  bool is_null = false;
  bool is_composite = false;
  bool is_spec_composite = false;
  std::vector<uint32_t> elems;
  airbc::Constant *air_const = nullptr;
  airbc::GlobalVariable *fc_global = nullptr;
};

struct Decos {
  int32_t location = -1;
  int32_t component = -1;
  int32_t builtin = -1;
  int32_t set = 0;
  int32_t binding = -1;
  int32_t spec_id = -1;
  uint32_t array_stride = 0;
  bool block = false;
  bool buffer_block = false;
  bool flat = false;
  bool no_perspective = false;
  bool centroid = false;
  bool sample = false;
  bool non_writable = false;
  bool invariant = false;
  uint32_t index = 0;
  std::unordered_set<uint32_t> member_invariant;
  std::unordered_map<uint32_t, uint32_t> member_offsets;
  std::unordered_map<uint32_t, int32_t> member_builtins;
  std::unordered_map<uint32_t, bool> member_row_major;
  std::unordered_map<uint32_t, uint32_t> member_matrix_strides;
};

struct InsView {
  uint16_t op;
  const uint32_t *w;
  uint16_t wc;
};

// The optional Image Operands of an image instruction: the mask word at `mask_idx` and, for each set bit in increasing
// bit order, as many operand words as the grammar gives that bit (spv_image_operand_words). Every image instruction
// decodes its operands through parse_image_operands, so no handler walks the layout by hand: a bit the grammar does not
// know is unsupported (2), and operands that do not fill the instruction exactly are malformed (3).
struct ImageOperands {
  uint32_t mask = 0;
  uint16_t first[32] = {};  // word index of the first operand of each set bit
  bool has(uint32_t bit) const { return (mask & bit) != 0; }
  // Operand `k` of the single-bit operand `bit` (which must be set).
  uint32_t id(const InsView &iv, uint32_t bit, unsigned k = 0) const {
    return iv.w[first[__builtin_ctz(bit)] + k];
  }
};

int parse_image_operands(const InsView &iv, uint32_t mask_idx, const char *what, ImageOperands &out, char *err_buf,
                         size_t err_cap) {
  out = ImageOperands{};
  if (iv.wc <= mask_idx) return 0;  // no Image Operands
  out.mask = iv.w[mask_idx];
  if (out.mask & ~kSpvImageOperandsKnownMask) {
    set_err(err_buf, err_cap, std::string(what) + " unknown image operand bits 0x" +
                                  [&] { char hex[16]; std::snprintf(hex, sizeof hex, "%x", out.mask & ~kSpvImageOperandsKnownMask); return std::string(hex); }());
    return 2;
  }
  uint32_t cur = mask_idx + 1;
  for (uint32_t bitn = 0; bitn < 32; ++bitn) {
    const uint32_t bit = 1u << bitn;
    if (!(out.mask & bit)) continue;
    out.first[bitn] = static_cast<uint16_t>(cur);
    cur += spv_image_operand_words(bit);
  }
  if (cur != iv.wc) {
    set_err(err_buf, err_cap, std::string(what) + " image operands need " + std::to_string(cur - mask_idx - 1) +
                                  " word(s) after the mask, the instruction has " + std::to_string(iv.wc - mask_idx - 1) +
                                  " (malformed SPIR-V)");
    return 3;
  }
  return 0;
}

// Words of zeroes after the module's last instruction: an operand read past an instruction's end (an optional operand
// a handler reads without checking the count) stays inside the buffer.
constexpr size_t kSpvTailPad = 64;

// Deepest type nesting accepted (struct in array in struct ...): the IR writer and the translator's own walks recurse
// through types, and real shaders nest a handful of levels.
constexpr uint32_t kMaxTypeDepth = 48;

uint32_t type_byte_size(const IdTable<SpvType> &types, uint32_t tid, int depth = 0) {
  if (depth > 32) return 16;
  auto it = types.find(tid);
  if (it == types.end()) return 16;
  const auto &t = it->second;
  auto sat_u32 = [](uint64_t v) -> uint32_t {
    return v > UINT32_MAX ? UINT32_MAX : static_cast<uint32_t>(v);
  };
  switch (t.kind) {
    case SpvType::Bool: return 1;
    case SpvType::Int:
    case SpvType::Float: return std::max(1u, t.width / 8);
    case SpvType::Vector: {
      uint64_t es = type_byte_size(types, t.elem_id, depth + 1);
      uint64_t n = (t.count == 3) ? 4 : t.count;
      return sat_u32(es * n);
    }
    case SpvType::Matrix:
    case SpvType::Array: {
      uint64_t es = t.array_stride > 0 ? t.array_stride : type_byte_size(types, t.elem_id, depth + 1);
      return sat_u32(es * std::max(1u, t.count));
    }
    case SpvType::Struct: {
      if (t.air_ty && t.air_ty->kind == airbc::Type::Struct && !t.member_air_idx.empty()) {
        uint64_t exact = air_exact_size(t.air_ty);
        uint64_t aligned = ((exact + 15) / 16) * 16;
        return sat_u32(std::max<uint64_t>(16, aligned));
      }
      uint64_t sum = 0;
      for (uint32_t m : t.members) sum += type_byte_size(types, m, depth + 1);
      uint64_t aligned = ((sum + 15) / 16) * 16;
      return sat_u32(std::max<uint64_t>(16, aligned));
    }
    default: return 8;
  }
}

std::string msl_type_name(const IdTable<SpvType> &types, uint32_t tid, int depth = 0) {
  if (depth > 32) return "uint";
  auto it = types.find(tid);
  if (it == types.end()) return "float4";
  const auto &t = it->second;
  switch (t.kind) {
    case SpvType::Bool: return "bool";
    case SpvType::Int:
      if (t.width == 64) return t.is_signed ? "long" : "ulong";
      if (t.width == 16) return t.is_signed ? "short" : "ushort";
      if (t.width == 8) return t.is_signed ? "char" : "uchar";
      return t.is_signed ? "int" : "uint";
    case SpvType::Float: return t.width == 16 ? "half" : "float";
    case SpvType::Vector: {
      std::string base = msl_type_name(types, t.elem_id, depth + 1);
      return base + std::to_string(t.count);
    }
    default: return "float4";
  }
}

static uint8_t int_mtl_base(uint32_t width, bool is_signed) {
  switch (width) {
    case 8: return is_signed ? 45 : 49;   // Char / UChar
    case 16: return is_signed ? 37 : 41;  // Short / UShort
    case 64: return is_signed ? 81 : 85;  // Long / ULong
    default: return is_signed ? 29 : 33;  // Int / UInt
  }
}

uint8_t mtl_data_type(const IdTable<SpvType> &types, uint32_t tid) {
  auto it = types.find(tid);
  if (it == types.end()) return 6;  // Float4
  const auto &t = it->second;
  if (t.kind == SpvType::Bool) return 53;
  if (t.kind == SpvType::Float) return t.width == 16 ? 16 : 3;
  if (t.kind == SpvType::Int) return int_mtl_base(t.width, t.is_signed);
  if (t.kind == SpvType::Vector && t.count >= 2 && t.count <= 4) {
    auto eit = types.find(t.elem_id);
    if (eit != types.end()) {
      if (eit->second.kind == SpvType::Bool) {
        return static_cast<uint8_t>(52 + t.count);  // Bool2..Bool4 (54..56)
      }
      if (eit->second.kind == SpvType::Float) {
        if (eit->second.width == 32) return static_cast<uint8_t>(2 + t.count);
        if (eit->second.width == 16) return static_cast<uint8_t>(15 + t.count);
      }
      if (eit->second.kind == SpvType::Int) {
        return static_cast<uint8_t>(int_mtl_base(eit->second.width, eit->second.is_signed) - 1 + t.count);
      }
    }
  }
  return 6;
}

uint32_t llvm_icmp_pred(uint16_t spv_op) {
  switch (spv_op) {
    case OpIEqual:
    case OpLogicalEqual: return 32;
    case OpINotEqual:
    case OpLogicalNotEqual: return 33;
    case OpUGreaterThan: return 34;
    case OpUGreaterThanEqual: return 35;
    case OpULessThan: return 36;
    case OpULessThanEqual: return 37;
    case OpSGreaterThan: return 38;
    case OpSGreaterThanEqual: return 39;
    case OpSLessThan: return 40;
    case OpSLessThanEqual: return 41;
    default: return 32;
  }
}

uint32_t llvm_fcmp_pred(uint16_t spv_op) {
  switch (spv_op) {
    case OpFOrdEqual: return 1;
    case OpFOrdGreaterThan: return 2;
    case OpFOrdGreaterThanEqual: return 3;
    case OpFOrdLessThan: return 4;
    case OpFOrdLessThanEqual: return 5;
    case OpFOrdNotEqual:
    case OpLessOrGreater: return 6;
    case OpOrdered: return 7;
    case OpUnordered: return 8;
    case OpFUnordEqual: return 9;
    case OpFUnordGreaterThan: return 10;
    case OpFUnordGreaterThanEqual: return 11;
    case OpFUnordLessThan: return 12;
    case OpFUnordLessThanEqual: return 13;
    case OpFUnordNotEqual: return 14;
    default: return 1;
  }
}

std::string air_type_suffix(airbc::Type *ty) {
  if (!ty) return "f32";
  if (ty->kind == airbc::Type::Float) return "f32";
  if (ty->kind == airbc::Type::Half) return "f16";
  if (ty->kind == airbc::Type::Int) return "i" + std::to_string(ty->n);
  if (ty->kind == airbc::Type::Vector && ty->elem) return "v" + std::to_string(ty->n) + air_type_suffix(ty->elem);
  return "f32";
}

inline std::string air_math_intrinsic_name(const char *base, airbc::Type *st) {
  std::string_view sv(base);
  if (st->kind == airbc::Type::Half && sv.rfind("air.fast_", 0) == 0) {
    return std::string("air.") + std::string(sv.substr(9)) + "." + air_type_suffix(st);
  }
  return std::string(sv) + "." + air_type_suffix(st);
}

airbc::Function *get_or_declare_intrinsic(airbc::Module &m, const std::string &name,
                                          airbc::Type *ret, std::vector<airbc::Type *> params,
                                          bool is_noreturn = false,
                                          bool is_sample = false,
                                          bool is_side_effect_willreturn = false,
                                          std::unordered_map<std::string, airbc::Function *> *cache = nullptr) {
  if (cache) {
    auto it = cache->find(name);
    if (it != cache->end()) return it->second;
  } else {
    for (auto *f : m.functions) {
      if (f->name == name) return f;
    }
  }
  std::vector<std::vector<airbc::Attr>> pattrs;
  if (is_sample) {
    for (size_t i = 0; i < 2 && i < params.size(); ++i) {
      if (params[i] && params[i]->kind == airbc::Type::Pointer) {
        pattrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture")});
      } else {
        break;
      }
    }
  }
  auto *fn = m.addFunction(name, m.fnTy(ret, std::move(params)));
  if (is_noreturn) {
    fn->attrs = m.attrList({airbc::Attr::get("nounwind"), airbc::Attr::get("noreturn")});
  } else if (is_sample) {
    fn->attrs = m.attrList(
        {airbc::Attr::get("convergent"), airbc::Attr::get("nounwind"), airbc::Attr::get("readonly"), airbc::Attr::get("willreturn")},
        {},
        std::move(pattrs));
  } else if (is_side_effect_willreturn) {
    fn->attrs = m.attrList({airbc::Attr::get("convergent"), airbc::Attr::get("nounwind"), airbc::Attr::get("willreturn")});
  } else {
    fn->attrs = m.attrList({airbc::Attr::get("nounwind"), airbc::Attr::get("readnone")});
  }
  if (cache) (*cache)[name] = fn;
  return fn;
}

struct VariantMetaOut {
  mtlb::FunctionType ftype = mtlb::FunctionType::Vertex;
  mtlb::Version air_v{2, 6};
  mtlb::Version lang_v{3, 1};
  std::vector<mtlb::VertexAttribute> vattrs;
  std::deque<std::string> vattr_names;
  std::vector<mtlb::FunctionConstant> fc_tags;
  std::deque<std::string> fc_names;
};

enum class SideMode { None, Alpha, Logic, Typed, Fetch };

struct SideConfig {
  SideMode mode = SideMode::None;
  bool u_alpha = false;
  bool u_logic = false;
  bool u_dual = false;
  bool u_depth = false;
  const AirFetchCallC *fetch_calls = nullptr;
  size_t fetch_call_count = 0;
  const uint32_t *fo_colors = nullptr;
  size_t fo_count = 0;
  bool emit_geometry_capture = false;
  const AirVsShadowRuleC *vs_shadows = nullptr;
  size_t vs_shadow_count = 0;
  bool rewrite_vp_base_instance = false;
  bool early_fragment_tests = false;
  bool honor_spv_early_fragment_tests = true;
  bool enable_metalwa = false;
  int32_t layer_from_loc = -1;
  uint32_t layer_from_comp = 0;
  bool emit_vs_discard = false;
  bool enable_loop_guard = false;
  bool enable_zsnap = false;
  bool enable_atomic_fadd = false;
  bool discard_late = false;
  bool flip_vert_y = false;
  bool use_opname_for_user_attr = false;
  bool per_vertex = false;  // a pixel shader's `dm_pv<L>_<v>` inputs are Metal 4's vertex_value<float4> (the MSL's per_vertex): AIR 2.8, iOS / macOS 26
  uint32_t tg_spill = 0;  // the reflection's tg_spill: the bytes of shared memory a workgroup takes in dm_tg (0: threadgroup memory)
};

inline bool spv_op_has_result(uint16_t op) {
  switch (op) {
    case OpNop:
    case OpLine:
    case OpNoLine:
    case OpModuleProcessed:
    case OpStore:
    case OpImageWrite:
    case OpAtomicStore:
    case OpControlBarrier:
    case OpMemoryBarrier:
    case OpLoopMerge:
    case OpSelectionMerge:
    case OpLabel:
    case OpBranch:
    case OpBranchConditional:
    case OpSwitch:
    case OpKill:
    case OpReturn:
    case OpReturnValue:
    case OpUnreachable:
    case OpFunctionEnd:
      return false;
    default:
      return true;
  }
}

inline SideConfig make_base_side_config(uint32_t flags) {
  SideConfig cfg;
  cfg.rewrite_vp_base_instance = (flags & 0x10u) != 0;
  cfg.enable_metalwa = (flags & 0x80u) != 0;
  cfg.enable_loop_guard = (flags & 0x200u) != 0;
  cfg.enable_zsnap = (flags & 0x400u) != 0;
  cfg.enable_atomic_fadd = (flags & 0x800u) != 0;
  cfg.flip_vert_y = (flags & 0x1000u) != 0;
  cfg.use_opname_for_user_attr = (flags & 0x4000u) != 0;
  cfg.discard_late = (flags & 0x8000u) != 0;
  cfg.per_vertex = (flags & 0x20000u) != 0;
  return cfg;
}

// main0_u, the typed outputs (bits 3 to 6 of air_ffi_translate_ps_bx's bx_mask)
inline SideConfig typed_side_config(uint32_t flags, uint8_t mask) {
  SideConfig cfg = make_base_side_config(flags);
  cfg.mode = SideMode::Typed;
  cfg.u_alpha = (mask & 0x08u) != 0;
  cfg.u_logic = (mask & 0x10u) != 0;
  cfg.u_dual = (mask & 0x20u) != 0;
  cfg.u_depth = (mask & 0x40u) != 0;
  cfg.early_fragment_tests = (flags & 0x10000u) != 0;
  cfg.honor_spv_early_fragment_tests = (mask & 0x08u) == 0;
  return cfg;
}

struct EarlyOut {
  std::string name;
  std::vector<uint8_t> bc;
  VariantMetaOut meta;
  bool emitted = false;
};

struct FcPredMgr {
  airbc::Module &m;
  std::vector<mtlb::FunctionConstant> &fc_tags;
  std::deque<std::string> &fc_names;
  std::vector<airbc::Metadata *> &fc_md_nodes;
  std::vector<airbc::GlobalVariable *> preds;
  std::vector<airbc::GlobalVariable *> fc_globals;
  std::vector<std::string> pred_names;

  airbc::GlobalVariable *add_fc(const std::string &name, uint32_t idx, bool is_bool) {
    auto *i32 = m.intTy(32);
    auto *gty = is_bool ? m.intTy(8) : i32;
    uint32_t align = is_bool ? 1 : 4;
    uint8_t mdt = is_bool ? 53 /*MTLDataTypeBool*/ : 29 /*MTLDataTypeInt*/;
    const char *tname = is_bool ? "bool" : "int";
    const char *sfx = is_bool ? "_b" : "_i";
    std::string sym = "_Z" + std::to_string(name.size()) + name + ".MTL_FC_INIT_" + std::to_string(idx) + sfx;
    auto *gv = m.addGlobal(sym, gty, 2, m.constUndef(gty), align, airbc::Link_Internal, 1, true);
    gv->section = "air.fc_initializer";
    gv->externallyInitialized = true;
    fc_names.push_back(name);
    fc_tags.push_back({fc_names.back(), mdt, static_cast<uint16_t>(idx), 1});
    fc_md_nodes.push_back(m.mdNode({
        m.mdValue(gv),
        m.mdString(tname),
        m.mdString(fc_names.back()),
        m.mdValue(m.constInt(i32, idx)),
    }));
    fc_globals.push_back(gv);
    return gv;
  }

  std::pair<airbc::GlobalVariable *, std::string> add_pred(const std::string &name) {
    size_t k = preds.size();
    auto *gv = m.addGlobal("__metal_implicit_fc_pred_" + std::to_string(k), m.intTy(8), 2, m.constInt(m.intTy(8), 0), 1, airbc::Link_Internal, 0, false);
    preds.push_back(gv);
    pred_names.push_back(name);
    return {gv, name};
  }

  template <class EmitFn>
  void emit_static_init(EmitFn &&emit_body, std::unordered_map<std::string, airbc::Function *> *icache) {
    if (preds.empty()) return;
    auto *fn_ty = m.fnTy(m.voidTy(), {});
    auto *init_fn = m.addFunction("_GLOBAL__sub_I__", fn_ty);
    init_fn->linkage = airbc::Link_Internal;
    init_fn->section = "air.static_init";
    init_fn->attrs = m.attrList({airbc::Attr::get("nounwind"), airbc::Attr::get("willreturn"), airbc::Attr::str("no-builtins")});
    auto *bb = m.addBlock(init_fn, "entry");
    airbc::Builder b(m, bb);
    auto *i8 = m.intTy(8);
    auto *fn_norm = get_or_declare_intrinsic(m, "air.normalize_function_constant_predicate.i8", i8, {i8}, false, false, false, icache);
    std::vector<airbc::Value *> pvals = emit_body(b);
    for (size_t i = 0; i < preds.size(); ++i) {
      auto *norm = b.call(fn_norm, {pvals[i]});
      b.store(norm, preds[i], 1);
    }
    b.retVoid();

    // @llvm.global_ctors
    auto *i32 = m.intTy(32);
    auto *i8p = m.ptrTy(i8, 0);
    auto *fn_ptr_ty = m.ptrTy(fn_ty, 0);
    auto *ctor_elem_ty = m.literalStructTy({i32, fn_ptr_ty, i8p});
    auto *ctor_arr_ty = m.arrayTy(ctor_elem_ty, 1);
    auto *ctor_elem = m.constAggregate(ctor_elem_ty, {m.constInt(i32, 65535), init_fn, m.constNull(i8p)});
    m.addGlobal("llvm.global_ctors", ctor_arr_ty, 0, m.constAggregate(ctor_arr_ty, {ctor_elem}), 8, airbc::Link_Appending, 0, false);

    // @llvm.compiler.used
    std::vector<airbc::Constant *> used_elems;
    used_elems.reserve(preds.size());
    for (auto *p : preds) {
      used_elems.push_back(m.constCast(airbc::AddrSpaceCast, p, i8p));
    }
    auto *used_arr_ty = m.arrayTy(i8p, static_cast<unsigned>(used_elems.size()));
    auto *used_gv = m.addGlobal("llvm.compiler.used", used_arr_ty, 0, m.constAggregate(used_arr_ty, std::move(used_elems)), 8, airbc::Link_Appending, 0, false);
    used_gv->section = "llvm.metadata";
  }
};

// What the reflection (the MSL path's spvDescriptorSetBuffer0, which nvn_mtl.m binds by) says set 0 must look like.
struct Argbuf0Expect {
  int32_t slots = -1;       // max_aid + 1 (nvn_mtl.m's encodedLength check), -1: not checked
  bool has_layout = false;  // when true, every set-0 slot is placed at the id `by_name` gives it, or translation fails
  struct Slot {
    int32_t arg_id = 0;
    int32_t n = 0;
  };
  std::unordered_map<std::string, Slot> by_name;
};

// Builds the expectation from the FFI arguments; false (with err_buf set) on a malformed layout.
bool make_argbuf0_expect(int32_t slots, const AirArgSlotC *layout, int32_t count, Argbuf0Expect &out,
                         char *err_buf, size_t err_cap) {
  out = Argbuf0Expect{};
  out.slots = slots;
  if (count < 0) return true;
  if (count > 0 && !layout) {
    set_err(err_buf, err_cap, "argbuf0 layout missing");
    return false;
  }
  out.has_layout = true;
  for (int32_t i = 0; i < count; ++i) {
    const AirArgSlotC &e = layout[i];
    if (!e.name || !*e.name || e.arg_id < 0 || e.n < 0) {
      set_err(err_buf, err_cap, "argbuf0 layout entry " + std::to_string(i) + " is malformed");
      return false;
    }
    if (!out.by_name.emplace(e.name, Argbuf0Expect::Slot{e.arg_id, e.n}).second) {
      set_err(err_buf, err_cap, std::string("argbuf0 layout names ") + e.name + " twice");
      return false;
    }
  }
  return true;
}

struct SpvFuncSpan {
  uint32_t ret_type_id = 0;
  size_t start = 0;
  size_t end = 0;
};

struct ParsedSpv {
  ParsedSpv() = default;
  ParsedSpv(const ParsedSpv &) = delete;
  ParsedSpv &operator=(const ParsedSpv &) = delete;

  uint32_t spv_id_bound = 0;
  std::vector<uint32_t> padded_words;
  std::vector<InsView> insns;
  uint32_t exec_model = UINT32_MAX;
  uint32_t entry_fn_id = 0;
  uint32_t glsl_ext_id = 0;
  std::unordered_set<uint32_t> non_semantic_ext_ids;
  bool spv_early_fragment_tests = false;
  bool spv_xfb = false;
  uint32_t spv_local_size[3] = {0, 0, 0};
  IdTable<std::string> names;
  IdTable<Decos> decos;
  std::vector<size_t> decl_insns;
  std::unordered_map<uint32_t, SpvFuncSpan> fn_spans;
  std::unordered_map<uint32_t, uint32_t> uword_local_store_count;
  bool need_ballot_kk3 = false;
  bool need_lane_arg = false;
  bool has_subgroup_ops = false;
  std::unordered_set<uint32_t> subgroup_fns;
  std::unordered_set<uint32_t> sb_length_tests;  // find_storage_length_tests
  bool calls_sparse_storage = false;             // a `dmsh_sparse_storage_*` helper is there (is_sparse_storage_helper)
  bool kill_lowered = false;                    // lower_kill_to_helper rewrote an OpKill
  bool kill_ends = false;                       // unify_discards: main's OpKill is `discard_fragment(); return;`, with nothing of the outputs' code
  std::deque<std::vector<uint32_t>> own_words;  // the instructions it wrote (stable addresses, padded as padded_words)
};

static const Decos kEmptyDecos;
inline const Decos &get_decos(const IdTable<Decos> &decos, uint32_t id) {
  auto it = decos.find(id);
  return it != decos.end() ? it->second : kEmptyDecos;
}
inline std::string find_name_or(const IdTable<std::string> &names, uint32_t id, std::string fallback) {
  auto it = names.find(id);
  return it != names.end() ? it->second : std::move(fallback);
}
inline bool has_name_eq(const IdTable<std::string> &names, uint32_t id, const char *s) {
  auto it = names.find(id);
  return it != names.end() && it->second == s;
}

// The engine's bit0_mask: the 0 / -1 mask of a tested bit 0, `(x & 1) != 0 ? -1 : 0`, is written from the bit, `0 - (x & 1)`, so that the compare keeps one user,
// its branch. With a sign extension and a branch on it, Apple's GPU compiler for the M3 and the A17 Pro on can pick a bit-test jump it has no encoding for and dies
// while the pipeline is built (`LLVM ERROR: Failed to encode.`). Run after mem2reg and the folds, where the shape the compiler would see is the one looked at.
inline void write_bit0_masks(airbc::Module &m, airbc::Function *f) {
  auto int_const = [](const airbc::Value *v, uint32_t want) -> bool {
    if (v->vk != airbc::Value::Const || v->type->kind != airbc::Type::Int) return false;
    const auto *c = static_cast<const airbc::Constant *>(v);
    if (c->ck != airbc::Constant::Int && c->ck != airbc::Constant::Null) return false;
    return static_cast<uint32_t>(c->ck == airbc::Constant::Int ? c->bits : 0) == want;
  };
  auto inst = [](airbc::Value *v, airbc::Op op) -> airbc::Instruction * {
    if (v->vk != airbc::Value::Inst) return nullptr;
    auto *i = static_cast<airbc::Instruction *>(v);
    return i->op == op ? i : nullptr;
  };
  for (auto *bb : f->blocks) {
    for (auto *i : bb->insts) {
      if (i->op != airbc::Op::Select || i->type->kind != airbc::Type::Int || i->type->n != 32 || !int_const(i->ops[1], 0xFFFFFFFFu) || !int_const(i->ops[2], 0)) continue;
      auto *test = inst(i->ops[0], airbc::Op::Cmp);
      if (!test || test->sub != 33 /*ICMP_NE*/ || !int_const(test->ops[1], 0)) continue;
      auto *bit = inst(test->ops[0], airbc::Op::BinOp);
      if (!bit || bit->sub != airbc::And || bit->type != i->type || !(int_const(bit->ops[0], 1) || int_const(bit->ops[1], 1))) continue;
      // the select itself becomes the subtraction, so its users need no rewrite
      i->op = airbc::Op::BinOp;
      i->sub = airbc::Sub;
      i->flags = 0;
      i->ops = {m.constNull(i->type), bit};
    }
  }
}

// Matches `dmsh_shared_store8_<digits>` (returns 8) or `dmsh_shared_store16_<digits>` (returns 16), else 0.
inline int match_dmsh_shared_store_bits(const IdTable<std::string> &names, uint32_t id) {
  auto it = names.find(id);
  if (it == names.end()) return 0;
  const std::string &s = it->second;
  const std::string pfx = "dmsh_shared_store";
  if (s.compare(0, pfx.size(), pfx) != 0) return 0;
  size_t pos = pfx.size();
  int bits = 0;
  if (s.compare(pos, 2, "8_") == 0) { bits = 8; pos += 2; }
  else if (s.compare(pos, 3, "16_") == 0) { bits = 16; pos += 3; }
  else return 0;
  if (pos >= s.size()) return 0;
  for (size_t i = pos; i < s.size(); ++i) {
    if (s[i] < '0' || s[i] > '9') return 0;
  }
  return bits;
}

// The translator's sized sparse storage helpers, `dmsh_sparse_storage_load` / `_store` / `_address`: what an access past
// the memory the host bound reads or writes in a sparse pool's page table. The host turns them off (dm_sparse_off) when
// every buffer fits.
inline bool is_sparse_storage_helper(const IdTable<std::string> &names, uint32_t id) {
  auto it = names.find(id);
  return it != names.end() && it->second.compare(0, 20, "dmsh_sparse_storage_") == 0;
}

// The tests `index + before < total` of an access against the host's table of storage lengths (uniform bank 27, two words
// a buffer: `X_s<N>`'s are 2N and 2N + 1), which the host turns off (dm_sb_fits) when it bound every buffer whole. It
// keeps count of that for a shader whose bounded buffers all come from NVN's own slots (nvn_refl.m sblen_fits), and turns
// them off in every shader that declares the constant: guards::sb_fits (ibuilder-shader) declares it for such a shader
// alone, by the translator's answer. The module says the same: for a buffer of an NVN slot, and no other, each access
// also reads its row 16 + N of the table (its page table: Ryujinx SparseStorageBuffers). Anything else, an unknown shape
// or a buffer without a test, gives no test: the shader keeps them all, as without the constant.
void find_storage_length_tests(ParsedSpv &out) {
  uint32_t table = 0;
  std::unordered_map<uint32_t, uint32_t> buffers;  // variable -> N
  for (const auto &iv : out.insns) {
    if (iv.op == OpFunction) break;
    if (iv.op != OpVariable || iv.wc < 4) continue;
    auto it = out.names.find(iv.w[2]);
    if (it == out.names.end()) continue;
    const std::string &s = it->second;
    size_t digits = s.size();
    while (digits > 0 && s[digits - 1] >= '0' && s[digits - 1] <= '9') --digits;
    if (digits < 2 || s[digits - 2] != '_' || s.size() - digits > 2 || digits == s.size()) continue;
    const uint32_t n = static_cast<uint32_t>(std::stoul(s.substr(digits)));
    if (s[digits - 1] == 'c' && n == 27) table = iv.w[2];
    if (s[digits - 1] == 's') buffers[iv.w[2]] = n;
  }
  if (!table || buffers.empty()) return;
  std::unordered_map<uint32_t, uint32_t> consts, word_ptrs, words;  // id -> value / word of the table
  std::unordered_map<uint32_t, std::pair<uint32_t, uint32_t>> sums;
  std::unordered_set<uint32_t> accessed, paged, tested, untested_totals, tests;
  for (const auto &iv : out.insns) {
    if (iv.op == OpConstant && iv.wc == 4) {
      consts[iv.w[2]] = iv.w[3];
    } else if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc >= 5) {
      if (auto b = buffers.find(iv.w[3]); b != buffers.end()) accessed.insert(b->second);
      if (iv.w[3] != table) continue;
      auto row = iv.wc >= 6 ? consts.find(iv.w[5]) : consts.end();
      if (row == consts.end()) return;
      if (iv.wc == 6) {
        if (row->second < 16) return;
        paged.insert(row->second - 16);
      } else {
        auto lane = consts.find(iv.w[6]);
        if (lane == consts.end() || row->second >= 16) return;
        word_ptrs[iv.w[2]] = row->second * 4 + lane->second;
      }
    } else if (iv.op == OpLoad && iv.wc >= 4) {
      if (iv.w[3] == table) return;
      if (auto w = word_ptrs.find(iv.w[3]); w != word_ptrs.end()) {
        words[iv.w[2]] = w->second;
        if (w->second & 1) untested_totals.insert(iv.w[2]);
      }
    } else if (iv.op == OpFunctionCall || iv.op == OpCopyObject || iv.op == OpSelect || iv.op == OpPhi || iv.op == OpArrayLength) {
      // a buffer that goes elsewhere than into an access chain
      for (uint32_t i = 3; i < iv.wc; ++i)
        if (iv.w[i] == table || buffers.count(iv.w[i])) return;
    } else if (iv.op == OpIAdd && iv.wc >= 5) {
      sums[iv.w[2]] = {iv.w[3], iv.w[4]};
    } else if (iv.op == OpULessThan && iv.wc >= 5) {
      auto total = words.find(iv.w[4]);
      auto sum = sums.find(iv.w[3]);
      if (total == words.end() || !(total->second & 1) || sum == sums.end()) continue;
      auto before = [&](uint32_t id) {
        auto w = words.find(id);
        return w != words.end() && w->second == total->second - 1;
      };
      if (before(sum->second.first) == before(sum->second.second)) continue;
      tests.insert(iv.w[2]);
      tested.insert(total->second / 2);
      untested_totals.erase(iv.w[4]);
    }
  }
  if (!untested_totals.empty()) return;
  for (uint32_t n : accessed)
    if (!tested.count(n) || !paged.count(n)) return;
  for (uint32_t n : tested)
    if (!paged.count(n)) return;
  out.sb_length_tests = std::move(tests);
}

// A discarded pixel goes on as a helper. On Maxwell a KIL stops the pixel's writes, not its work: the other pixels of its
// 2x2 quad take their mip levels and derivatives from it in the samples that follow. SPIRV-Cross writes OpKill as
// `discard_fragment();` with the rest of the shader after it, which is the same; the translator's own OpKill ends the
// invocation, and Metal then gave its neighbours undefined derivatives (a wrong mip along every alpha-tested edge).
// So each OpKill becomes OpDemoteToHelperInvocation and a branch to the merge block of the innermost `if` or `switch`
// around it, where the text of the MSL goes on; outside of any, a return. A merge block that ends in OpUnreachable (no arm
// goes on) stands for the one of the construct around: `if (a) { if (b) discard; else discard; } out = texture();`. A phi
// of the merge block takes undef for the new edge (id 0: no value), as the MSL's variable is not written there. An OpKill
// that comes to a loop's body that way has no such block: 2, the shader keeps its .metal.
int lower_kill_to_helper(ParsedSpv &out, char *err_buf, size_t err_cap) {
  bool any = false;
  for (const auto &iv : out.insns) any |= iv.op == OpKill;
  if (!any) return 0;

  struct Construct {
    uint32_t merge = 0;
    bool loop = false;
    size_t parent = 0;  // the construct its header is in
  };
  struct Block {
    size_t start = 0, end = 0;  // [label, terminator]
    size_t merge_insn = SIZE_MAX;
  };
  auto is_i64 = [&](uint32_t id) {
    uint32_t ty = 0;
    for (const auto &iv : out.insns)
      if (spv_has_result_type(iv.op) && iv.wc >= 3 && iv.w[2] == id) ty = iv.w[1];
    for (const auto &iv : out.insns)
      if (iv.op == OpTypeInt && iv.w[1] == ty) return iv.w[2] == 64;
    return false;
  };
  auto own = [&](std::vector<uint32_t> w) -> InsView {
    const uint16_t wc = static_cast<uint16_t>(w.size());
    const uint16_t op = static_cast<uint16_t>(w[0]);
    w[0] = (uint32_t(wc) << 16) | op;
    w.resize(w.size() + kSpvTailPad, 0);
    out.own_words.push_back(std::move(w));
    return {op, out.own_words.back().data(), wc};
  };

  std::vector<InsView> done;
  done.reserve(out.insns.size() + 16);
  for (size_t at = 0; at < out.insns.size();) {
    if (out.insns[at].op != OpFunction) {
      done.push_back(out.insns[at++]);
      continue;
    }
    size_t fn_end = at;
    bool kills = false;
    while (fn_end < out.insns.size() && out.insns[fn_end].op != OpFunctionEnd) kills |= out.insns[fn_end++].op == OpKill;
    if (!kills) {
      done.insert(done.end(), out.insns.begin() + at, out.insns.begin() + fn_end);
      at = fn_end;
      continue;
    }
    const uint32_t ret_ty = out.insns[at].w[1];
    std::unordered_map<uint32_t, Block> blocks;
    std::unordered_set<uint32_t> joins;  // merge blocks and continue targets: entered in their header's own construct
    uint32_t cur = 0, first = 0;
    for (size_t k = at; k < fn_end; ++k) {
      const auto &iv = out.insns[k];
      if (iv.op == OpLabel) {
        cur = iv.w[1];
        if (!first) first = cur;
        blocks[cur] = {k, k, SIZE_MAX};
      } else if (cur) {
        blocks[cur].end = k;
        if (iv.op == OpSelectionMerge || iv.op == OpLoopMerge) {
          blocks[cur].merge_insn = k;
          joins.insert(iv.w[1]);
          if (iv.op == OpLoopMerge) joins.insert(iv.w[2]);
        }
      }
    }
    // The innermost construct of every block, from the entry block on (0: none).
    std::vector<Construct> constructs(1);
    std::unordered_map<uint32_t, size_t> inside;
    std::vector<std::pair<uint32_t, size_t>> todo{{first, 0}};
    while (!todo.empty()) {
      auto [bid, c] = todo.back();
      todo.pop_back();
      auto bit = blocks.find(bid);
      if (bit == blocks.end() || !inside.emplace(bid, c).second) continue;
      if (bit->second.merge_insn != SIZE_MAX) {
        const auto &mi = out.insns[bit->second.merge_insn];
        todo.push_back({mi.w[1], c});
        constructs.push_back({mi.w[1], mi.op == OpLoopMerge, c});
        c = constructs.size() - 1;
        if (mi.op == OpLoopMerge) todo.push_back({mi.w[2], c});
      }
      const auto &t = out.insns[bit->second.end];
      auto next = [&](uint32_t s) {
        if (!joins.count(s)) todo.push_back({s, c});
      };
      if (t.op == OpBranch) {
        next(t.w[1]);
      } else if (t.op == OpBranchConditional) {
        next(t.w[2]);
        next(t.w[3]);
      } else if (t.op == OpSwitch) {
        next(t.w[2]);
        const uint16_t step = is_i64(t.w[1]) ? 3 : 2;  // a case: its literal, one word or two, then its label
        for (uint16_t j = 3; j + step - 1 < t.wc; j += step) next(t.w[j + step - 1]);
      }
    }

    std::unordered_map<uint32_t, std::vector<uint32_t>> new_preds;  // merge block -> the blocks that now reach it
    std::unordered_map<size_t, uint32_t> target;                    // OpKill -> merge block (0: return)
    for (const auto &[bid, blk] : blocks) {
      if (out.insns[blk.end].op != OpKill) continue;
      auto cit = inside.find(bid);
      if (cit == inside.end()) continue;  // no path reaches it
      uint32_t to = 0;
      for (size_t c = cit->second; c != 0 && !to; c = constructs[c].parent) {
        if (constructs[c].loop) {
          set_err(err_buf, err_cap, "OpKill in a loop body, with no merge block of a selection to go on at");
          return 2;
        }
        auto mit = blocks.find(constructs[c].merge);
        if (mit == blocks.end() || mit->second.start == mit->second.end) {
          set_err(err_buf, err_cap, "malformed SPIR-V: a merge block is missing or has no terminator");
          return 1;
        }
        if (out.insns[mit->second.end].op != OpUnreachable) to = constructs[c].merge;
      }
      target[blk.end] = to;
      if (to) new_preds[to].push_back(bid);
    }
    for (auto &[to, preds] : new_preds) std::sort(preds.begin(), preds.end());  // the map's order is not the module's

    const std::vector<uint32_t> *phi_preds = nullptr;
    for (size_t k = at; k < fn_end; ++k) {
      const auto &iv = out.insns[k];
      if (iv.op == OpLabel) {
        auto pit = new_preds.find(iv.w[1]);
        phi_preds = pit == new_preds.end() ? nullptr : &pit->second;
      }
      if (iv.op == OpPhi && phi_preds) {
        std::vector<uint32_t> w(iv.w, iv.w + iv.wc);
        for (uint32_t p : *phi_preds) w.insert(w.end(), {0u, p});
        done.push_back(own(std::move(w)));
        continue;
      }
      auto tit = iv.op == OpKill ? target.find(k) : target.end();
      if (tit == target.end()) {
        done.push_back(iv);
        continue;
      }
      done.push_back(own({OpDemoteToHelperInvocation}));
      if (tit->second) {
        done.push_back(own({OpBranch, tit->second}));
      } else {
        bool is_void = false;
        for (size_t d = 0; d < at && !is_void; ++d) is_void = out.insns[d].op == OpTypeVoid && out.insns[d].w[1] == ret_ty;
        if (!is_void) {
          set_err(err_buf, err_cap, "OpKill at the end of a function that returns a value");
          return 2;
        }
        done.push_back(own({OpReturn}));
      }
      out.kill_lowered = true;
    }
    at = fn_end;
  }
  out.insns = std::move(done);
  return 0;
}

// discard_unify (dmsh_rewrite.py, blend.rs), on the module: what Apple's GPU compiler does wrong with a pixel shader that discards, then samples or loops, is avoided by
// the same change of its flow as in the MSL. The discards of main's own level only raise a flag, in place of their branch; the returns of pixels already discarded go; one
// exit on the flag comes after the last operation that needs the whole quad: a neighbour's derivatives (nxnative #4115), several `discard; return` in a row (#1723). A
// loop between a discard and such an operation runs unless every lane is discarded, and one discard ends the shader (#4513: a discarded lane went round for ever).
//
// `shape` is what the MSL pass made of this shader, in the order of its text: D a discard that raises the flag, K one left as it is, E the exit `if (dm_disc) { discard;
// return; }`, X the one that goes on, W `if (!simd_all(dm_disc))`, L `if (!dm_disc)`, T the last discard. The plan is made here from the module, by the same rules, and has
// to give the same letters: a shader the two read differently keeps its .metal.
int unify_discards(ParsedSpv &out, const char *shape, char *err_buf, size_t err_cap) {
  auto refuse = [&](const std::string &why) {
    set_err(err_buf, err_cap, "discard_unify: " + why);
    return 2;
  };
  const std::string want = shape;
  uint32_t entry = 0;
  for (const auto &iv : out.insns)
    if (iv.op == OpEntryPoint && iv.wc >= 4) entry = iv.w[2];

  // ---- the module: types, variables, and what each function does
  std::unordered_map<uint32_t, uint32_t> pointee;                     // pointer type -> storage class
  std::unordered_map<uint32_t, uint32_t> var_class;                   // variable, or a pointer made from it -> storage class
  std::unordered_set<uint32_t> helper_vars, sinks;
  std::unordered_map<uint32_t, std::pair<bool, bool>> fn_does;        // function -> (side effect, quad operation), its callees' included
  uint32_t bool_ty = 0, uint_ty = 0, void_ty = 0, max_id = 0;
  size_t first_fn = SIZE_MAX, begin = SIZE_MAX, end = SIZE_MAX;
  auto quad_op = [](uint16_t op) {
    switch (op) {
      case OpImageSampleImplicitLod: case OpImageSampleDrefImplicitLod: case OpImageSampleProjImplicitLod: case OpImageSampleProjDrefImplicitLod:
      case OpImageSparseSampleImplicitLod: case OpImageSparseSampleDrefImplicitLod: case OpImageQueryLod:
      case OpDPdx: case OpDPdy: case OpFwidth: case OpDPdxFine: case OpDPdyFine: case OpFwidthFine: case OpDPdxCoarse: case OpDPdyCoarse: case OpFwidthCoarse:
      case OpGroupNonUniformQuadBroadcast: case OpGroupNonUniformQuadSwap:
        return true;
      default:
        return false;
    }
  };
  auto effect = [&](const InsView &iv) {
    switch (iv.op) {
      case OpImageWrite: case OpControlBarrier: case OpMemoryBarrier: case OpAtomicFAddEXT: case OpIsHelperInvocationEXT: case OpCopyMemory:
        return true;
      case OpLoad:
        return helper_vars.count(iv.w[3]) > 0;
      case OpStore: {
        auto it = var_class.find(iv.w[1]);  // a pointer that is not followed to a variable of the shader's own is memory
        return it == var_class.end() || (it->second != SC_Function && it->second != SC_Private && it->second != SC_Output);
      }
      default:
        return iv.op >= OpAtomicLoad && iv.op <= OpAtomicXor;
    }
  };
  std::unordered_map<uint32_t, std::vector<uint32_t>> callees;
  uint32_t fn = 0;
  for (size_t k = 0; k < out.insns.size(); ++k) {
    const auto &iv = out.insns[k];
    if (spv_has_result_type(iv.op) && iv.wc >= 3) max_id = std::max(max_id, iv.w[2]);
    else if (iv.op == OpLabel || (iv.op >= OpTypeVoid && iv.op <= OpTypeFunction)) max_id = std::max(max_id, iv.w[1]);
    switch (iv.op) {
      case OpTypeBool: bool_ty = iv.w[1]; break;
      case OpTypeInt:
        if (iv.w[2] == 32 && iv.w[3] == 0) uint_ty = iv.w[1];
        break;
      case OpTypeVoid: void_ty = iv.w[1]; break;
      case OpTypePointer: pointee[iv.w[1]] = iv.w[2]; break;
      case OpDecorate: if (iv.w[2] == Dec_BuiltIn && iv.wc >= 4 && iv.w[3] == BI_HelperInvocation) helper_vars.insert(iv.w[1]); break;
      case OpName: {
        const std::string n = decode_spv_str(iv.w + 2, iv.wc - 2);
        for (const char *p : {"dmsh_raw_", "dmsh_sparse_", "dm_atomic_", "dmsh_tg_fence"})
          if (n.compare(0, std::strlen(p), p) == 0) sinks.insert(iv.w[1]);
        break;
      }
      case OpVariable: var_class[iv.w[2]] = iv.w[3]; break;
      case OpAccessChain: case OpInBoundsAccessChain:
        if (auto it = var_class.find(iv.w[3]); it != var_class.end()) var_class[iv.w[2]] = it->second;
        break;
      case OpFunctionParameter:  // a pointer given to a helper: of the class its type says
        if (auto it = pointee.find(iv.w[1]); it != pointee.end()) var_class[iv.w[2]] = it->second;
        break;
      case OpFunction:
        if (first_fn == SIZE_MAX) first_fn = k;
        fn = iv.w[2];
        if (fn == entry) {
          begin = k;
          if (iv.w[1] != void_ty) return refuse("an entry point that returns a value");
        }
        break;
      case OpFunctionEnd: if (fn == entry) end = k; fn = 0; break;
      case OpFunctionCall: callees[fn].push_back(iv.w[3]); break;
      default: break;
    }
    if (fn) {
      fn_does[fn].first |= effect(iv) || iv.op == OpDemoteToHelperInvocation || iv.op == OpKill;
      fn_does[fn].second |= quad_op(iv.op);
    }
  }
  if (begin == SIZE_MAX || end == SIZE_MAX || !bool_ty) return refuse("no entry point, or no condition");
  for (uint32_t s : sinks) fn_does[s].first = true;
  for (bool more = true; more;) {
    more = false;
    for (const auto &[f, cs] : callees)
      for (uint32_t c : cs) {
        const auto of = fn_does[c];
        auto &me = fn_does[f];
        if ((of.first && !me.first) || (of.second && !me.second)) me = {me.first || of.first, me.second || of.second}, more = true;
      }
  }

  // ---- the blocks of main
  struct Block { size_t start = 0, end = 0, merge = SIZE_MAX, first = 0; };  // [label, terminator], the merge instruction, the first instruction after the phis
  std::unordered_map<uint32_t, Block> blocks;
  std::vector<uint32_t> order;
  for (size_t k = begin; k < end; ++k) {
    const auto &iv = out.insns[k];
    if (iv.op == OpLabel) {
      order.push_back(iv.w[1]);
      blocks[iv.w[1]].start = k;
      blocks[iv.w[1]].first = k + 1;
    } else if (!order.empty()) {
      auto &b = blocks[order.back()];
      b.end = k;
      if (iv.op == OpPhi) b.first = k + 1;
      if (iv.op == OpSelectionMerge || iv.op == OpLoopMerge) b.merge = k;
      if (iv.op == OpDemoteToHelperInvocation && order.size() == 1) return refuse("a discard that is not under a condition");
    }
  }
  if (order.empty()) return refuse("main has no block");
  auto succs = [&](uint32_t id) {
    const auto &t = out.insns[blocks[id].end];
    std::vector<uint32_t> v;
    if (t.op == OpBranch) v = {t.w[1]};
    else if (t.op == OpBranchConditional) v = {t.w[2], t.w[3]};
    else if (t.op == OpSwitch) {
      v = {t.w[2]};
      // a 64-bit selector's literals take two words: every word that names a block is taken, one too many only makes the region larger
      for (uint16_t j = 3; j < t.wc; ++j) if (blocks.count(t.w[j])) v.push_back(t.w[j]);
    }
    return v;
  };

  // ---- equal values: a number for each result of main, the same for the same pure operation on the same values
  std::unordered_map<uint32_t, uint32_t> number;
  std::map<std::vector<uint32_t>, uint32_t> known;
  std::unordered_map<uint32_t, uint32_t> stores;   // Function variable -> how many stores (an access chain or a call that takes it: many)
  std::unordered_map<uint32_t, uint32_t> stored;   // ... stored once so far, at main's own level -> the value
  std::unordered_set<uint32_t> written;            // ... stored so far
  std::unordered_map<uint32_t, const InsView *> logic;
  for (size_t k = begin; k < end; ++k) {
    const auto &iv = out.insns[k];
    if (iv.op == OpStore) stores[iv.w[1]]++;
    if (iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain || iv.op == OpCopyObject) stores[iv.w[3]] += 2;
    if (iv.op == OpFunctionCall) for (uint16_t j = 4; j < iv.wc; ++j) stores[iv.w[j]] += 2;
  }
  auto num = [&](uint32_t id) { auto it = number.find(id); return it == number.end() ? id : it->second; };
  auto see = [&](const InsView &iv, bool own_level) {
    if (iv.op == OpStore) {
      auto vc = var_class.find(iv.w[1]);
      if (vc != var_class.end() && vc->second == SC_Function && stores[iv.w[1]] == 1) {
        written.insert(iv.w[1]);
        if (own_level) stored[iv.w[1]] = num(iv.w[2]);
      }
      return;
    }
    if (!spv_has_result_type(iv.op) || iv.wc < 3) return;
    const uint32_t id = iv.w[2];
    if (iv.op == OpLogicalNot || iv.op == OpLogicalAnd) logic[id] = &iv;
    std::vector<uint32_t> key{iv.op, iv.w[1]};
    switch (iv.op) {
      case OpLoad: {
        const uint32_t p = iv.w[3];
        auto vc = var_class.find(p);
        if (vc == var_class.end()) return;
        if (vc->second == SC_Function) {
          // written once, before: the value stored, or (under a condition) the one the variable keeps from then on
          if (!written.count(p)) return;
          if (auto st = stored.find(p); st != stored.end()) { number[id] = st->second; if (auto l = logic.find(st->second); l != logic.end()) logic[id] = l->second; return; }
          key.push_back(p);
          break;
        }
        // an input or a uniform does not change while the shader runs
        if ((vc->second != SC_Input && vc->second != SC_Uniform && vc->second != SC_UniformConstant) || helper_vars.count(p)) return;
        key.push_back(num(p));
        break;
      }
      case OpAccessChain: case OpInBoundsAccessChain:
      case OpBitcast: case OpFNegate: case OpSNegate: case OpNot: case OpLogicalNot: case OpFAdd: case OpFSub: case OpFMul: case OpFDiv: case OpIAdd: case OpISub: case OpIMul:
      case OpBitwiseAnd: case OpBitwiseOr: case OpBitwiseXor: case OpShiftLeftLogical: case OpShiftRightLogical: case OpShiftRightArithmetic:
      case OpConvertFToU: case OpConvertFToS: case OpConvertSToF: case OpConvertUToF: case OpUConvert: case OpSConvert: case OpFConvert:
      case OpLogicalAnd: case OpLogicalOr: case OpLogicalEqual: case OpLogicalNotEqual: case OpSelect: case OpIsNan: case OpIsInf:
      case OpIEqual: case OpINotEqual: case OpUGreaterThan: case OpSGreaterThan: case OpUGreaterThanEqual: case OpSGreaterThanEqual:
      case OpULessThan: case OpSLessThan: case OpULessThanEqual: case OpSLessThanEqual:
      case OpFOrdEqual: case OpFUnordEqual: case OpFOrdNotEqual: case OpFUnordNotEqual: case OpFOrdLessThan: case OpFUnordLessThan: case OpFOrdGreaterThan:
      case OpFUnordGreaterThan: case OpFOrdLessThanEqual: case OpFUnordLessThanEqual: case OpFOrdGreaterThanEqual: case OpFUnordGreaterThanEqual:
      case OpVectorTimesScalar: case OpDot: case OpCompositeConstruct:
        for (uint16_t j = 3; j < iv.wc; ++j) key.push_back(num(iv.w[j]));
        break;
      case OpCompositeExtract:
        key.push_back(num(iv.w[3]));
        for (uint16_t j = 4; j < iv.wc; ++j) key.push_back(iv.w[j]);
        break;
      case OpExtInst:  // GLSL.std.450 has no operation with an effect but the ones that write through a pointer
        if (iv.w[4] == GLSLstd450Modf || iv.w[4] == GLSLstd450Frexp) return;
        key.push_back(iv.w[3]);
        key.push_back(iv.w[4]);
        for (uint16_t j = 5; j < iv.wc; ++j) key.push_back(num(iv.w[j]));
        break;
      default:
        return;  // a sample, a phi, a call...: equal to itself only
    }
    auto [it, fresh] = known.emplace(std::move(key), id);
    if (!fresh) {
      number[id] = it->second;
      if (auto l = logic.find(it->second); l != logic.end()) logic[id] = l->second;
    }
  };
  using Lits = std::set<std::pair<uint32_t, bool>>;  // what a condition implies, each a value and whether it is negated
  std::function<void(uint32_t, bool, Lits &, int)> implies = [&](uint32_t id, bool neg, Lits &to, int depth) {
    auto it = logic.find(id);
    if (it != logic.end() && depth < 32) {
      const auto &iv = *it->second;
      if (iv.op == OpLogicalNot) return implies(iv.w[3], !neg, to, depth + 1);
      if (!neg) {
        implies(iv.w[3], false, to, depth + 1);
        implies(iv.w[4], false, to, depth + 1);
        return;
      }
    }
    to.insert({num(id), neg});
  };

  // ---- main's own level, one step after another: an instruction, a selection, a loop
  struct Step {
    size_t at = 0;             // the instruction, a selection's merge instruction, a loop header's label
    uint32_t block = 0, merge = 0;
    bool construct = false, loop_header = false, barrier = false, loop = false, quad = false, writes_out = false;
    std::vector<uint32_t> region;  // a construct's own blocks
    bool discard = false, negated = false, killed = false;
    uint32_t cond = 0;
    Lits lits;
    std::string left;          // K for each discard inside that stays
  };
  std::vector<Step> steps;
  std::string sites;  // the text's D and K, in order
  for (char c : want) if (c == 'D' || c == 'K') sites += c;
  size_t site = 0;
  bool returns = false;
  auto look = [&](Step &s, size_t k) {
    const auto &iv = out.insns[k];
    s.barrier |= effect(iv);
    s.quad |= quad_op(iv.op);
    if (iv.op == OpFunctionCall) s.barrier |= fn_does[iv.w[3]].first, s.quad |= fn_does[iv.w[3]].second;
    if (iv.op == OpStore) if (auto it = var_class.find(iv.w[1]); it != var_class.end()) s.writes_out |= it->second == SC_Output;
  };
  // whether the phis of `merge` take one value from `from` and from `keep`: the edge can go without a change
  auto same_phis = [&](uint32_t merge, uint32_t keep, uint32_t from) {
    for (size_t k = blocks[merge].start + 1; out.insns[k].op == OpPhi; ++k) {
      const auto &iv = out.insns[k];
      uint32_t a = 0, b = 0;
      for (uint16_t j = 3; j + 1 < iv.wc; j += 2) {
        if (iv.w[j + 1] == keep) a = iv.w[j];
        if (iv.w[j + 1] == from) b = iv.w[j];
      }
      if (b != 0 && a != b) return false;
    }
    return true;
  };
  std::unordered_set<uint32_t> seen;
  for (uint32_t cur = order[0]; cur != 0;) {
    if (!blocks.count(cur) || !seen.insert(cur).second) return refuse("main's flow is not a line of constructs");
    const Block &b = blocks[cur];
    if (out.insns[b.end].op == OpLoopMerge || b.end == b.start) return refuse("a block without an end");
    const bool loop = b.merge != SIZE_MAX && out.insns[b.merge].op == OpLoopMerge;
    if (!loop) {
      const size_t stop = b.merge != SIZE_MAX ? b.merge : b.end;
      for (size_t k = b.first; k < stop; ++k) {
        see(out.insns[k], true);
        Step s;
        s.at = k;
        s.block = cur;
        look(s, k);
        if (out.insns[k].op == OpDemoteToHelperInvocation) s.barrier = true, s.left = "K", ++site;
        steps.push_back(std::move(s));
      }
      if (b.merge == SIZE_MAX) {
        const auto &t = out.insns[b.end];
        Step s;
        s.at = b.end;
        s.block = cur;
        if (t.op == OpBranch) {
          steps.push_back(std::move(s));
          cur = t.w[1];
          continue;
        }
        if (t.op != OpReturn && t.op != OpUnreachable) return refuse("a branch without a construct");
        returns = t.op == OpReturn;
        steps.push_back(std::move(s));
        break;
      }
    }
    Step s;
    s.construct = true;
    s.loop_header = s.loop = loop;
    s.at = loop ? b.start : b.merge;
    s.block = cur;
    s.merge = out.insns[b.merge].w[1];
    // the construct's blocks, in the order of the module
    std::unordered_set<uint32_t> in;
    std::vector<uint32_t> todo = loop ? std::vector<uint32_t>{cur} : succs(cur);
    while (!todo.empty()) {
      const uint32_t x = todo.back();
      todo.pop_back();
      if (x == s.merge || (!loop && x == cur) || !blocks.count(x) || !in.insert(x).second) continue;
      for (uint32_t y : succs(x)) todo.push_back(y);
    }
    for (uint32_t x : order) if (in.count(x)) s.region.push_back(x);
    const auto &t = out.insns[b.end];
    const size_t first_site = site;
    size_t kills = 0;
    bool leaves = false;
    for (uint32_t x : s.region)
      for (size_t k = blocks[x].start; k <= blocks[x].end; ++k) {
        const auto &iv = out.insns[k];
        look(s, k);
        kills += iv.op == OpDemoteToHelperInvocation;
        leaves |= iv.op == OpReturn || iv.op == OpKill;
        s.loop |= iv.op == OpLoopMerge;
      }
    site += kills;
    const bool one_arm = !loop && t.op == OpBranchConditional && (t.w[2] == s.merge) != (t.w[3] == s.merge);
    if (one_arm) {
      s.negated = t.w[2] == s.merge;
      s.cond = t.w[1];
      implies(s.cond, s.negated, s.lits, 0);
    }
    if (one_arm && s.region.size() == 1 && kills == 1 && first_site < sites.size() && sites[first_site] == 'D') {
      // if (c) { discard; }
      const Block &d = blocks[s.region[0]];
      s.discard = d.end == d.start + 2 && out.insns[d.start + 1].op == OpDemoteToHelperInvocation && out.insns[d.end].op == OpBranch && same_phis(s.merge, cur, s.region[0]);
    } else if (one_arm && kills == 0 && leaves && !s.barrier && !s.quad && !s.loop) {
      // if (c) { [if (d) {] outputs; return; [}] }: gone with the pixels of an earlier discard when what it implies holds that one's condition
      uint32_t x = s.negated ? t.w[3] : t.w[2], outer = s.merge;
      size_t walked = 0;
      bool ok = true;
      while (ok) {
        const Block &r = blocks[x];
        ++walked;
        for (size_t k = r.first; k < r.end; ++k) {
          const auto &iv = out.insns[k];
          see(iv, false);
          ok &= iv.op != OpFunctionCall;
        }
        const auto &e = out.insns[r.end];
        if (e.op == OpReturn) break;
        ok &= e.op == OpBranchConditional && r.merge != SIZE_MAX && (e.w[2] == out.insns[r.merge].w[1]) != (e.w[3] == out.insns[r.merge].w[1]);
        if (!ok) break;
        const uint32_t m2 = out.insns[r.merge].w[1];
        const Block &j = blocks[m2];
        ++walked;
        ok &= j.end == j.start + 1 && out.insns[j.end].op == OpBranch && out.insns[j.end].w[1] == outer && same_phis(outer, cur, m2);
        implies(e.w[1], e.w[2] == m2, s.lits, 0);
        x = e.w[2] == m2 ? e.w[3] : e.w[2];
        outer = m2;
      }
      s.killed = ok && walked == s.region.size();
    }
    if (!s.discard) {
      s.left.assign(kills, 'K');
      s.barrier |= kills != 0 || leaves;
      if (s.killed) s.barrier = false;
      else for (uint32_t x : s.region) for (size_t k = blocks[x].first; k <= blocks[x].end; ++k) see(out.insns[k], false);
    }
    cur = s.merge;
    steps.push_back(std::move(s));
  }

  // ---- the plan, as blend.rs unify_body makes it from the text's statements (indices into `steps`)
  struct Seg {
    std::vector<size_t> discards, killed, outs;
    std::vector<Lits> sets;
    size_t quad_end = 0;  // after its last quad operation, 0: none
    bool to_end = false;
  };
  struct Whole : Seg {
    std::vector<size_t> loops, quads;
    std::vector<Seg> subs;
    bool open = false;
  };
  std::vector<Whole> wholes;
  Whole now;
  bool active = false;
  Seg sub;
  auto close_sub = [&](bool to_end) {
    if (!now.open) return;
    sub.to_end = to_end;
    now.subs.push_back(std::move(sub));
    sub = Seg{};
    now.open = false;
  };
  auto close = [&](bool to_end) {
    if (!active) return;
    close_sub(to_end);
    now.to_end = to_end;
    wholes.push_back(std::move(now));
    now = Whole{};
    active = false;
  };
  auto is_killed = [](const std::vector<Lits> &sets, const Lits &l) {
    return std::any_of(sets.begin(), sets.end(), [&](const Lits &s) { return std::includes(l.begin(), l.end(), s.begin(), s.end()); });
  };
  const size_t last = steps.size() - 1;  // main's return
  for (size_t i = 0; i < last; ++i) {
    const Step &s = steps[i];
    if (s.discard) {
      active = true;
      now.discards.push_back(i);
      now.sets.push_back(s.lits);
      now.open = true;
      sub.discards.push_back(i);
      sub.sets.push_back(s.lits);
      continue;
    }
    if (s.killed && active && is_killed(now.sets, s.lits)) {
      now.killed.push_back(i);
      if (now.open) {
        if (is_killed(sub.sets, s.lits)) sub.killed.push_back(i);
        else close_sub(false);
      }
      continue;
    }
    if (s.barrier || s.killed) {
      close(false);
      continue;
    }
    if (!active) continue;
    if (s.quad) now.quad_end = i + 1, now.quads.push_back(i);
    if (s.writes_out) now.outs.push_back(i);
    if (s.loop) {
      now.loops.push_back(i);
      close_sub(false);
    } else if (now.open) {
      if (s.quad) sub.quad_end = i + 1;
      if (s.writes_out) sub.outs.push_back(i);
    }
  }
  close(returns);

  std::unordered_set<size_t> raise, drop, exit_for;   // discards that raise the flag, killed returns that go, the one of them an exit takes the place of
  std::set<size_t> exit_at, wrap_at;                  // before that step
  size_t end_at = SIZE_MAX, live_at = SIZE_MAX;
  auto out_before = [](const Seg &s, size_t p) { return std::any_of(s.outs.begin(), s.outs.end(), [&](size_t o) { return o < p; }); };
  for (const Whole &w : wholes) {
    std::vector<size_t> hazards;
    for (size_t l : w.loops)
      if (w.discards.front() < l && std::any_of(w.quads.begin(), w.quads.end(), [&](size_t q) { return q >= l; })) hazards.push_back(l);
    if (!hazards.empty() && returns) {
      const size_t live = std::max(w.discards.back() + 1, w.quad_end);
      if (!out_before(w, live)) {
        std::set<size_t> starts;
        for (size_t l : hazards) {
          size_t d = 0;
          for (size_t x : w.discards) if (x < l) d = x + 1;
          if (d < live && (starts.empty() || d > *starts.rbegin())) starts.insert(d);
        }
        if (!starts.empty()) {
          raise.insert(w.discards.begin(), w.discards.end());
          drop.insert(w.killed.begin(), w.killed.end());
          wrap_at.insert(starts.begin(), starts.end());
          live_at = live;
          break;
        }
      }
    }
    for (const Seg &s : w.subs) {
      if (s.discards.empty() || s.killed.empty()) continue;
      const bool defer = s.quad_end && std::any_of(s.killed.begin(), s.killed.end(), [&](size_t r) { return r < s.quad_end; });
      if (!defer && s.discards.size() < 2) continue;
      const size_t last_discard = s.discards.back() + 1, at = std::max(last_discard, s.quad_end), last_return = s.killed.back();
      if (last_return >= at && !out_before(s, last_return)) exit_for.insert(last_return);
      else if (defer && (!returns || at < last) && !out_before(s, at)) exit_at.insert(at);
      else if (s.to_end && returns && !out_before(s, last_discard)) end_at = last;
      else continue;
      raise.insert(s.discards.begin(), s.discards.end());
      drop.insert(s.killed.begin(), s.killed.end());
    }
  }

  std::string got;
  for (size_t i = 0; i < steps.size(); ++i) {
    if (exit_at.count(i)) got += 'E';
    if (end_at == i) got += 'X';
    if (wrap_at.count(i)) got += 'W';
    if (live_at == i) got += 'L';
    if (raise.count(i)) got += 'D';
    else if (steps[i].discard) got += 'K';
    else if (exit_for.count(i)) got += 'E';
    else got += steps[i].left;
  }
  if (live_at != SIZE_MAX) got += 'T';
  if (raise.empty() || got != want) return refuse("not the shape of the text\nthe module gives " + got + ", the text has " + want);

  // ---- the new main
  auto own = [&](std::vector<uint32_t> w) -> InsView {
    const uint16_t wc = static_cast<uint16_t>(w.size());
    const uint16_t op = static_cast<uint16_t>(w[0]);
    w[0] = (uint32_t(wc) << 16) | op;
    w.resize(w.size() + kSpvTailPad, 0);
    out.own_words.push_back(std::move(w));
    return {op, out.own_words.back().data(), wc};
  };
  uint32_t next = std::max(max_id + 1, out.spv_id_bound);
  const uint32_t ptr_ty = next++, no = next++, flag = next++, tail = next++, scope = next++;
  std::unordered_map<size_t, std::vector<InsView>> before;      // instruction -> what goes ahead of it
  std::unordered_map<uint32_t, std::vector<InsView>> ends;      // block -> its new merge instruction and terminator, and a block after it
  std::unordered_map<uint32_t, uint32_t> tail_of;               // a block cut in two -> its second part, which the phis now name
  std::unordered_set<uint32_t> gone;
  auto cut = [&](size_t i, const std::function<uint32_t(std::vector<InsView> &)> &make) {
    // ahead of a loop: at the end of the block before it
    size_t p = i;
    if (steps[p].loop_header) {
      if (p == 0 || out.insns[steps[p - 1].at].op != OpBranch) return false;
      --p;
    }
    auto &v = before[steps[p].at];
    tail_of[steps[p].block] = make(v);
    return true;
  };
  auto exit_on_flag = [&](std::vector<InsView> &v) {
    const uint32_t on = next++, kill = next++, rest = next++;
    for (auto &&w : std::initializer_list<std::vector<uint32_t>>{{OpLoad, bool_ty, on, flag}, {OpSelectionMerge, rest, 0}, {OpBranchConditional, on, kill, rest},
                                                                 {OpLabel, kill}, {OpKill}, {OpLabel, rest}}) v.push_back(own(w));
    return rest;
  };
  for (size_t i = 0; i < steps.size(); ++i) {
    bool ok = true;
    if (exit_at.count(i)) ok &= cut(i, exit_on_flag);
    if (end_at == i) {
      ok &= cut(i, [&](std::vector<InsView> &v) {
        const uint32_t on = next++, disc = next++, rest = next++;
        for (auto &&w : std::initializer_list<std::vector<uint32_t>>{{OpLoad, bool_ty, on, flag}, {OpSelectionMerge, rest, 0}, {OpBranchConditional, on, disc, rest},
                                                                     {OpLabel, disc}, {OpDemoteToHelperInvocation}, {OpBranch, rest}, {OpLabel, rest}}) v.push_back(own(w));
        return rest;
      });
    }
    if (wrap_at.count(i)) {
      ok &= cut(i, [&](std::vector<InsView> &v) {
        const uint32_t on = next++, all = next++, rest = next++;
        for (auto &&w : std::initializer_list<std::vector<uint32_t>>{{OpLoad, bool_ty, on, flag}, {OpGroupNonUniformAll, bool_ty, all, scope, on},
                                                                     {OpBranchConditional, all, tail, rest}, {OpLabel, rest}}) v.push_back(own(w));
        return rest;
      });
    }
    if (live_at == i) {
      ok &= cut(i, [&](std::vector<InsView> &v) {
        const uint32_t on = next++, rest = next++;
        for (auto &&w : std::initializer_list<std::vector<uint32_t>>{{OpLoad, bool_ty, on, flag}, {OpBranchConditional, on, tail, rest}, {OpLabel, rest}}) v.push_back(own(w));
        return rest;
      });
    }
    if (!ok) return refuse("no block to put an exit in");
    const Step &s = steps[i];
    if (raise.count(i)) {
      auto &v = ends[s.block];
      uint32_t c = s.cond;
      if (s.negated) v.push_back(own({OpLogicalNot, bool_ty, next, c})), c = next++;
      const uint32_t was = next++, is = next++;
      for (auto &&w : std::initializer_list<std::vector<uint32_t>>{{OpLoad, bool_ty, was, flag}, {OpLogicalOr, bool_ty, is, was, c}, {OpStore, flag, is}, {OpBranch, s.merge}})
        v.push_back(own(w));
      gone.insert(s.region.begin(), s.region.end());
    } else if (exit_for.count(i)) {
      auto &v = ends[s.block];
      const uint32_t on = next++, kill = next++;
      for (auto &&w : std::initializer_list<std::vector<uint32_t>>{{OpLoad, bool_ty, on, flag}, {OpSelectionMerge, s.merge, 0}, {OpBranchConditional, on, kill, s.merge},
                                                                   {OpLabel, kill}, {OpKill}}) v.push_back(own(w));
      gone.insert(s.region.begin(), s.region.end());
    } else if (drop.count(i)) {
      ends[s.block].push_back(own({OpBranch, s.merge}));
      gone.insert(s.region.begin(), s.region.end());
    }
  }
  std::vector<InsView> done;
  done.reserve(out.insns.size() + 64);
  done.insert(done.end(), out.insns.begin(), out.insns.begin() + first_fn);
  done.push_back(own({OpTypePointer, ptr_ty, SC_Function, bool_ty}));
  done.push_back(own({OpConstantFalse, bool_ty, no}));
  if (!uint_ty) done.push_back(own({OpTypeInt, uint_ty = next++, 32, 0}));
  done.push_back(own({OpConstant, uint_ty, scope, 3 /* Subgroup */}));
  done.insert(done.end(), out.insns.begin() + first_fn, out.insns.begin() + begin);
  for (size_t k = begin; k < blocks[order[0]].start; ++k) done.push_back(out.insns[k]);
  for (uint32_t id : order) {
    if (gone.count(id)) continue;
    const Block &b = blocks[id];
    auto eit = ends.find(id);
    bool flag_made = id != order[0];
    for (size_t k = b.start; k <= b.end; ++k) {
      const auto &iv = out.insns[k];
      if (!flag_made && iv.op != OpLabel && iv.op != OpVariable) {
        done.push_back(own({OpVariable, ptr_ty, flag, SC_Function}));
        done.push_back(own({OpStore, flag, no}));
        flag_made = true;
      }
      if (auto bit = before.find(k); bit != before.end()) done.insert(done.end(), bit->second.begin(), bit->second.end());
      if (eit != ends.end() && k == b.merge) {
        done.insert(done.end(), eit->second.begin(), eit->second.end());
        break;
      }
      if (iv.op != OpPhi) {
        done.push_back(iv);
        continue;
      }
      std::vector<uint32_t> w(iv.w, iv.w + 3);
      for (uint16_t j = 3; j + 1 < iv.wc; j += 2) {
        if (gone.count(iv.w[j + 1])) continue;
        auto ti = tail_of.find(iv.w[j + 1]);
        w.insert(w.end(), {iv.w[j], ti == tail_of.end() ? iv.w[j + 1] : ti->second});
      }
      done.push_back(own(std::move(w)));
    }
  }
  if (live_at != SIZE_MAX) done.push_back(own({OpLabel, tail})), done.push_back(own({OpKill}));
  done.insert(done.end(), out.insns.begin() + end, out.insns.end());
  out.insns = std::move(done);
  out.spv_id_bound = next;
  out.kill_lowered = out.kill_ends = true;
  return 0;
}

// The 64-bit max / min of a texel (SURED.U64: a visibility buffer's depth over its id) as the shader translator writes it: two 32-bit atomics in a row on an rg32ui
// image, the low word first, their results unused. Metal has the one operation, on a texture<ulong> of the same RG32Uint texture; atomic.rs (wide_atomics) writes it in
// the MSL. Here each low atomic is matched to its high one, and anything else done with such an image refuses the shader: run as two they would compare each word alone.
struct WideImageAtomics {
  std::unordered_set<uint32_t> images;          // the variables, to be declared texture<ulong>
  std::unordered_map<size_t, size_t> low_of;    // instruction index of a high atomic -> its low one
  std::unordered_set<size_t> lows;
};
int pair_wide_image_atomics(const std::vector<InsView> &insns, const std::function<bool(uint32_t)> &is_rg32ui, WideImageAtomics &out, char *err_buf, size_t err_cap) {
  struct Texel { uint32_t image, coord; };
  std::unordered_map<uint32_t, Texel> texels;
  for (const auto &iv : insns) {
    if (iv.op != OpImageTexelPointer || !is_rg32ui(iv.w[3])) continue;
    texels[iv.w[2]] = {iv.w[3], iv.w[4]};
    out.images.insert(iv.w[3]);
  }
  if (out.images.empty()) return 0;
  auto refuse = [&](const char *why) {
    set_err(err_buf, err_cap, std::string("64-bit image atomic: ") + why);
    return 2;
  };
  std::unordered_map<uint32_t, size_t> def;
  std::unordered_set<uint32_t> values, results;  // the images loaded, the atomics' results
  for (size_t k = 0; k < insns.size(); ++k) {
    const auto &iv = insns[k];
    if (spv_has_result_type(iv.op) && iv.wc >= 3) def[iv.w[2]] = k;
    if (iv.op == OpLoad && out.images.count(iv.w[3])) values.insert(iv.w[2]);
  }
  auto is_atomic = [](uint16_t op) { return (op >= OpAtomicLoad && op <= OpAtomicXor) || op == OpAtomicFAddEXT; };
  // A pointer into a variable no atomic writes to
  auto read_only = [&](uint32_t ptr) {
    for (int depth = 0; depth < 8; ++depth) {
      auto d = def.find(ptr);
      if (d == def.end()) return false;
      const auto &p = insns[d->second];
      if (p.op == OpVariable) return p.w[3] == SC_Function || p.w[3] == SC_Input || p.w[3] == SC_Uniform || p.w[3] == SC_UniformConstant;
      if (p.op != OpAccessChain && p.op != OpInBoundsAccessChain) return false;
      ptr = p.w[3];
    }
    return false;
  };
  // Two coordinates that are one: the same id, or the same pure expression of the same values. A variable read twice counts when nothing is stored in between.
  std::function<bool(uint32_t, uint32_t, int)> same = [&](uint32_t a, uint32_t b, int depth) -> bool {
    if (a == b) return true;
    auto ia = def.find(a), ib = def.find(b);
    if (depth > 8 || ia == def.end() || ib == def.end()) return false;
    const auto &x = insns[ia->second], &y = insns[ib->second];
    if (x.op != y.op || x.wc != y.wc || x.w[1] != y.w[1]) return false;
    switch (x.op) {
      case OpLoad:
        if (x.w[3] != y.w[3]) return false;
        for (size_t k = std::min(ia->second, ib->second) + 1; k < std::max(ia->second, ib->second); ++k) {
          const uint16_t op = insns[k].op;
          if (op == OpStore || op == OpFunctionCall || op == OpLabel || op == OpCopyMemory) return false;
          // an atomic on anything but a texel writes to memory the variable may be in
          if (is_atomic(op) && !texels.count(insns[k].w[op == OpAtomicStore ? 1 : 3]) && !read_only(x.w[3])) return false;
        }
        return true;
      case OpCompositeConstruct:
      case OpBitcast:
      case OpCopyObject:
      case OpIAdd:
      case OpISub:
      case OpIMul:
      case OpShiftLeftLogical:
      case OpShiftRightLogical:
      case OpBitwiseAnd:
        for (uint16_t j = 3; j < x.wc; ++j)
          if (!same(x.w[j], y.w[j], depth + 1)) return false;
        return true;
      case OpCompositeExtract:
        for (uint16_t j = 4; j < x.wc; ++j)
          if (x.w[j] != y.w[j]) return false;
        return same(x.w[3], y.w[3], depth + 1);
      default:
        return false;
    }
  };
  size_t low = SIZE_MAX;
  for (size_t k = 0; k < insns.size(); ++k) {
    const auto &iv = insns[k];
    const bool atomic = is_atomic(iv.op);
    auto tex = atomic ? texels.find(iv.op == OpAtomicStore ? iv.w[1] : iv.w[3]) : texels.end();
    if (tex != texels.end()) {
      if ((iv.op != OpAtomicUMax && iv.op != OpAtomicUMin) || iv.wc < 7) return refuse("an atomic that is not a max or a min");
      if (results.count(iv.w[4]) || results.count(iv.w[5]) || results.count(iv.w[6])) return refuse("its result is used");
      results.insert(iv.w[2]);
      if (low == SIZE_MAX) {
        low = k;
        continue;
      }
      const auto &lo = insns[low];
      const Texel &a = texels[lo.w[3]], &b = tex->second;
      if (lo.op != iv.op || a.image != b.image || !same(a.coord, b.coord, 0)) return refuse("two halves of different texels");
      out.low_of[k] = low;
      out.lows.insert(low);
      low = SIZE_MAX;
      continue;
    }
    if (low != SIZE_MAX) {
      // between the halves only what makes the high word: nothing that writes, waits, reads the image or ends the block
      const bool ends = iv.op == OpLabel || iv.op == OpFunctionEnd || iv.op == OpReturn || iv.op == OpReturnValue || iv.op == OpBranch ||
                        iv.op == OpBranchConditional || iv.op == OpSwitch || iv.op == OpKill || iv.op == OpUnreachable || iv.op == OpSelectionMerge || iv.op == OpLoopMerge;
      if (ends || atomic || iv.op == OpStore || iv.op == OpCopyMemory || iv.op == OpImageWrite || iv.op == OpImageRead || iv.op == OpFunctionCall ||
          iv.op == OpControlBarrier || iv.op == OpMemoryBarrier || iv.op == OpDemoteToHelperInvocation)
        return refuse("a low half without its high one");
    }
    // every other use of the image: its size
    auto names = [&](uint16_t from, const std::unordered_set<uint32_t> &ids) {
      for (uint16_t j = from; j < iv.wc; ++j)
        if (ids.count(iv.w[j])) return true;
      return false;
    };
    switch (iv.op) {
      case OpImageWrite:
        if (names(1, values)) return refuse("the image is also written");
        break;
      case OpImageRead:
      case OpImageFetch:
      case OpImageSparseRead:
      case OpCopyObject:
      case OpFunctionCall:
      case OpAccessChain:
      case OpInBoundsAccessChain:
      case OpSelect:
      case OpPhi:
        if (names(3, values) || names(3, out.images)) return refuse("the image is also read, or passed on");
        break;
      default:
        break;
    }
    // the 64-bit atomic gives no result: nothing may use the halves'. The word the ids begin at, in what can take one
    uint16_t from = 0;
    if (iv.op == OpStore || iv.op == OpReturnValue || iv.op == OpImageWrite || iv.op == OpAtomicStore) from = 1;
    else if ((iv.op >= OpConvertFToU && iv.op <= OpFwidthCoarse) || atomic || iv.op == OpPhi || iv.op == OpFunctionCall || iv.op == OpCopyObject || iv.op == OpCompositeConstruct ||
             iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) from = 3;
    if ((from && names(from, results)) || (iv.op == OpSwitch && results.count(iv.w[1]))) return refuse("its result is used");
  }
  return low == SIZE_MAX ? 0 : refuse("a low half without its high one");
}

// Whether every value is still defined on every path to its uses. The branch lower_kill_to_helper adds gives a merge
// block one more way in, and a value the module could use there, because only the other arm of the `if` reached it, no
// longer reaches it from everywhere. The translator keeps what crosses blocks in variables, so this is another
// compiler's module, and its shader keeps the .metal.
bool values_reach_their_uses(const airbc::Function *f) {
  const size_t n = f->blocks.size();
  std::unordered_map<const airbc::BasicBlock *, uint32_t> num;  // reverse postorder
  std::vector<const airbc::BasicBlock *> order;
  {
    std::unordered_map<const airbc::BasicBlock *, size_t> next;
    std::vector<const airbc::BasicBlock *> stack{f->blocks[0]};
    next.reserve(n);
    next[f->blocks[0]] = 0;
    while (!stack.empty()) {
      const auto *b = stack.back();
      const auto *t = b->insts.back();
      const bool branches = t->op == airbc::Op::Br || t->op == airbc::Op::Switch;
      size_t &k = next[b];
      if (branches && k < t->bbs.size()) {
        const auto *s = t->bbs[k++];
        if (next.emplace(s, 0).second) stack.push_back(s);
      } else {
        order.push_back(b);
        stack.pop_back();
      }
    }
    std::reverse(order.begin(), order.end());
    for (uint32_t i = 0; i < order.size(); ++i) num[order[i]] = i;
  }
  std::vector<std::vector<uint32_t>> preds(order.size());
  std::unordered_map<const airbc::Value *, uint32_t> home;
  for (uint32_t i = 0; i < order.size(); ++i) {
    const auto *t = order[i]->insts.back();
    if (t->op == airbc::Op::Br || t->op == airbc::Op::Switch)
      for (const auto *s : t->bbs) preds[num[s]].push_back(i);
    for (const auto *in : order[i]->insts) home[in] = i;
  }
  std::vector<uint32_t> idom(order.size(), UINT32_MAX);
  idom[0] = 0;
  auto meet = [&](uint32_t a, uint32_t b) {
    while (a != b) {
      while (a > b) a = idom[a];
      while (b > a) b = idom[b];
    }
    return a;
  };
  for (bool changed = true; changed;) {
    changed = false;
    for (uint32_t i = 1; i < order.size(); ++i) {
      uint32_t d = UINT32_MAX;
      for (uint32_t p : preds[i])
        if (idom[p] != UINT32_MAX) d = d == UINT32_MAX ? p : meet(d, p);
      if (d != idom[i]) idom[i] = d, changed = true;
    }
  }
  // dominator tree numbered in and out, so that each question is one comparison
  std::vector<uint32_t> in(order.size(), 0), size(order.size(), 1);
  for (uint32_t i = static_cast<uint32_t>(order.size()); --i > 0;) size[idom[i]] += size[i];
  std::vector<uint32_t> used(order.size(), 1);
  for (uint32_t i = 1; i < order.size(); ++i) in[i] = in[idom[i]] + used[idom[i]], used[idom[i]] += size[i];
  auto dominates = [&](uint32_t a, uint32_t b) { return in[a] <= in[b] && in[b] < in[a] + size[a]; };
  for (uint32_t i = 0; i < order.size(); ++i) {
    for (const auto *u : order[i]->insts) {
      for (size_t k = 0; k < u->ops.size(); ++k) {
        if (u->ops[k]->vk != airbc::Value::Inst) continue;
        auto def = home.find(u->ops[k]);
        uint32_t at = i;
        if (u->op == airbc::Op::Phi) {
          auto from = num.find(u->bbs[k]);
          if (from == num.end()) continue;  // an edge no path takes
          at = from->second;
        }
        if (def == home.end() || !dominates(def->second, at)) return false;
      }
    }
  }
  return true;
}

int parse_spirv_module(
    const uint32_t *words, size_t word_count,
    ParsedSpv &out, char *err_buf, size_t err_cap, const char *discard_shape = nullptr) {
  if (!words || word_count < 5) {
    set_err(err_buf, err_cap, "invalid arguments to translate_spirv");
    return 1;
  }
  if (words[0] != kSpvMagic) {
    set_err(err_buf, err_cap, "invalid SPIR-V magic");
    return 1;
  }
  if (word_count > (size_t(1) << 26)) {
    set_err(err_buf, err_cap, "SPIR-V module too large");
    return 1;
  }
  out.spv_id_bound = words[3];
  out.names.init(out.spv_id_bound);
  out.decos.init(out.spv_id_bound);
  out.padded_words.assign(words, words + word_count);
  out.padded_words.resize(word_count + kSpvTailPad, 0);
  const uint32_t *pw = out.padded_words.data();

  out.insns.reserve(word_count / 3);
  for (size_t i = 5; i < word_count;) {
    uint16_t wc = static_cast<uint16_t>(pw[i] >> 16);
    uint16_t op = static_cast<uint16_t>(pw[i] & 0xffff);
    if (wc == 0 || i + wc > word_count) {
      set_err(err_buf, err_cap, "truncated SPIR-V instruction");
      return 1;
    }
    if (wc < spv_min_word_count(op)) {
      set_err(err_buf, err_cap, "SPIR-V instruction opcode " + std::to_string(op) + " has " + std::to_string(wc) +
                                    " words, fewer than its operands need");
      return 1;
    }
    out.insns.push_back({op, &pw[i], wc});
    i += wc;
  }
  if (int rc = lower_kill_to_helper(out, err_buf, err_cap); rc != 0) return rc;
  if (discard_shape && *discard_shape) {
    if (int rc = unify_discards(out, discard_shape, err_buf, err_cap); rc != 0) return rc;
  }

  bool in_function = false;
  uint32_t cur_fn_id = 0;
  uint32_t cur_fn_rtid = 0;
  size_t cur_fn_start = 0;
  std::vector<uint32_t> entry_interface;
  std::unordered_map<uint32_t, std::vector<uint32_t>> fn_callees;
  for (size_t idx = 0; idx < out.insns.size(); ++idx) {
    const auto &iv = out.insns[idx];
    if (iv.op == OpStore && iv.wc >= 3) {
      out.uword_local_store_count[iv.w[1]]++;
    }
    if (iv.op == OpFunction) {
      in_function = true;
      if (iv.wc >= 5) {
        cur_fn_rtid = iv.w[1];
        cur_fn_id = iv.w[2];
        cur_fn_start = idx + 1;
      } else {
        cur_fn_rtid = 0;
        cur_fn_id = 0;
      }
      continue;
    }
    if (iv.op == OpFunctionEnd) {
      if (in_function && cur_fn_id != 0) {
        out.fn_spans[cur_fn_id] = {cur_fn_rtid, cur_fn_start, idx};
      }
      in_function = false;
      cur_fn_rtid = 0;
      cur_fn_id = 0;
      continue;
    }
    if (in_function) {
      if (cur_fn_id != 0) {
        if (iv.op == OpGroupNonUniformBallot) out.need_ballot_kk3 = true;
        if (iv.op == OpGroupNonUniformBallotBitCount && iv.wc >= 6 && (iv.w[4] == GroupOp_InclusiveScan || iv.w[4] == GroupOp_ExclusiveScan)) {
          out.need_lane_arg = true;
        }
        if (iv.op >= OpGroupNonUniformElect && iv.op <= OpGroupNonUniformQuadSwap) {
          out.has_subgroup_ops = true;
          out.subgroup_fns.insert(cur_fn_id);
        } else if (iv.op == OpFunctionCall && iv.wc >= 4) {
          fn_callees[cur_fn_id].push_back(iv.w[3]);
        }
      }
      continue;
    }

    switch (iv.op) {
      case OpExtInstImport:
        if (iv.wc >= 3) {
          std::string ext = decode_spv_str(iv.w + 2, iv.wc - 2);
          if (ext == "GLSL.std.450") {
            out.glsl_ext_id = iv.w[1];
          } else if (ext.compare(0, 12, "NonSemantic.") == 0) {
            out.non_semantic_ext_ids.insert(iv.w[1]);
          }
        }
        break;
      case OpEntryPoint: {
        // OpEntryPoint <model> <fn id> <Name> <interface id>*: the name literal starts right after the function id and
        // the interface ids follow it. An operand list in another order (e.g. an id ahead of the name) decodes as a
        // short name followed by string words posing as ids, which fails the checks below.
        if (iv.w[2] == 0 || iv.w[2] >= out.spv_id_bound) {
          set_err(err_buf, err_cap, "OpEntryPoint function id out of range (malformed SPIR-V)");
          return 3;
        }
        const size_t name_words = spv_literal_string_words(iv.w + 3, iv.wc - 3u);
        if (name_words == 0) {
          set_err(err_buf, err_cap, "OpEntryPoint name is not a NUL-terminated, zero-padded literal (malformed SPIR-V)");
          return 3;
        }
        for (size_t k = 3 + name_words; k < iv.wc; ++k) {
          if (iv.w[k] == 0 || iv.w[k] >= out.spv_id_bound) {
            set_err(err_buf, err_cap, "OpEntryPoint interface id " + std::to_string(iv.w[k]) +
                                          " out of range (malformed SPIR-V)");
            return 3;
          }
          entry_interface.push_back(iv.w[k]);
        }
        if (out.exec_model != UINT32_MAX) {
          set_err(err_buf, err_cap, "multiple OpEntryPoint not yet supported in Phase 2");
          return 2;
        }
        out.exec_model = iv.w[1];
        out.entry_fn_id = iv.w[2];
        break;
      }
      case OpName:
        if (iv.wc >= 3) out.names[iv.w[1]] = decode_spv_str(iv.w + 2, iv.wc - 2);
        break;
      case OpExecutionMode:
        if (iv.wc >= 3 && iv.w[1] == out.entry_fn_id) {
          if (iv.w[2] == EMode_EarlyFragmentTests) {
            out.spv_early_fragment_tests = true;
          } else if (iv.w[2] == EMode_Xfb) {
            out.spv_xfb = true;
          } else if (iv.w[2] == EMode_LocalSize && iv.wc >= 6) {
            out.spv_local_size[0] = iv.w[3];
            out.spv_local_size[1] = iv.w[4];
            out.spv_local_size[2] = iv.w[5];
          }
        }
        break;
      case OpDecorate:
        if (iv.wc >= 3) {
          auto &d = out.decos[iv.w[1]];
          switch (iv.w[2]) {
            case Dec_Location: if (iv.wc >= 4) d.location = static_cast<int32_t>(iv.w[3]); break;
            case Dec_Component: if (iv.wc >= 4) d.component = static_cast<int32_t>(iv.w[3]); break;
            case Dec_BuiltIn: if (iv.wc >= 4) d.builtin = static_cast<int32_t>(iv.w[3]); break;
            case Dec_DescriptorSet: if (iv.wc >= 4) d.set = static_cast<int32_t>(iv.w[3]); break;
            case Dec_Binding: if (iv.wc >= 4) d.binding = static_cast<int32_t>(iv.w[3]); break;
            case Dec_SpecId: if (iv.wc >= 4) d.spec_id = static_cast<int32_t>(iv.w[3]); break;
            case Dec_ArrayStride: if (iv.wc >= 4) d.array_stride = iv.w[3]; break;
            case Dec_Block: d.block = true; break;
            case Dec_BufferBlock: d.buffer_block = true; break;
            case Dec_Flat: d.flat = true; break;
            case Dec_NoPerspective: d.no_perspective = true; break;
            case Dec_Centroid: d.centroid = true; break;
            case Dec_Index: if (iv.wc >= 4) d.index = iv.w[3]; break;
            case Dec_Sample: d.sample = true; break;
            case Dec_NonWritable: d.non_writable = true; break;
            case Dec_Invariant: d.invariant = true; break;
            default: break;
          }
        }
        break;
      case OpMemberDecorate:
        if (iv.wc >= 5 && iv.w[3] == Dec_Offset) {
          out.decos[iv.w[1]].member_offsets[iv.w[2]] = iv.w[4];
        } else if (iv.wc >= 5 && iv.w[3] == Dec_BuiltIn) {
          out.decos[iv.w[1]].member_builtins[iv.w[2]] = static_cast<int32_t>(iv.w[4]);
        } else if (iv.wc >= 4 && iv.w[3] == Dec_Invariant) {
          out.decos[iv.w[1]].member_invariant.insert(iv.w[2]);
        } else if (iv.wc >= 4 && iv.w[3] == Dec_RowMajor) {
          out.decos[iv.w[1]].member_row_major[iv.w[2]] = true;
        } else if (iv.wc >= 5 && iv.w[3] == Dec_MatrixStride) {
          out.decos[iv.w[1]].member_matrix_strides[iv.w[2]] = iv.w[4];
        }
        break;
      case OpTypeVoid:
      case OpTypeBool:
      case OpTypeInt:
      case OpTypeFloat:
      case OpTypeVector:
      case OpTypeMatrix:
      case OpTypeArray:
      case OpTypeRuntimeArray:
      case OpTypeStruct:
      case OpTypeImage:
      case OpTypeSampler:
      case OpTypeSampledImage:
      case OpTypePointer:
      case OpTypeFunction:
      case OpConstantTrue:
      case OpConstantFalse:
      case OpConstant:
      case OpConstantComposite:
      case OpConstantNull:
      case OpUndef:
      case OpSpecConstantTrue:
      case OpSpecConstantFalse:
      case OpSpecConstant:
      case OpSpecConstantComposite:
      case OpSpecConstantOp:
      case OpVariable:
        out.decl_insns.push_back(idx);
        break;
      default:
        break;
    }
  }
  if (out.exec_model != EM_Vertex && out.exec_model != EM_Fragment && out.exec_model != EM_GLCompute) {
    set_err(err_buf, err_cap, "unsupported SPIR-V execution model (only Vertex/Fragment/GLCompute supported in Phase 2)");
    return 2;
  }
  if (!entry_interface.empty()) {
    // Interface ids must name module-scope OpVariables (the spec's rule; declared after OpEntryPoint, so checked here).
    std::unordered_set<uint32_t> global_var_ids;
    for (size_t di : out.decl_insns) {
      if (out.insns[di].op == OpVariable) global_var_ids.insert(out.insns[di].w[2]);
    }
    for (uint32_t id : entry_interface) {
      if (!global_var_ids.count(id)) {
        set_err(err_buf, err_cap, "OpEntryPoint interface id " + std::to_string(id) +
                                      " is not a module-scope OpVariable (malformed SPIR-V)");
        return 3;
      }
    }
  }
  find_storage_length_tests(out);
  for (const auto &iv : out.insns)
    out.calls_sparse_storage |= iv.op == OpFunctionCall && iv.wc >= 4 && is_sparse_storage_helper(out.names, iv.w[3]);
  if (!out.subgroup_fns.empty()) {
    bool changed = true;
    while (changed) {
      changed = false;
      for (const auto &[fid, callees] : fn_callees) {
        if (out.subgroup_fns.count(fid)) continue;
        for (uint32_t cid : callees) {
          if (out.subgroup_fns.count(cid)) {
            out.subgroup_fns.insert(fid);
            changed = true;
            break;
          }
        }
      }
    }
  }
  return 0;
}

int translate_single_module(
    const ParsedSpv &parsed,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    const std::string &fn_name, uint8_t binding_mode,
    bool gl_depth_rewrite,
    bool enable_border_emu,
    bool enable_blend_zero,
    const Argbuf0Expect &argbuf0,
    const uint32_t *vs_pad_locs, size_t vs_pad_count,
    std::vector<uint8_t> &out_bc, VariantMetaOut &meta_out,
    char *err_buf, size_t err_cap,
    const SideConfig &side = SideConfig{},
    EarlyOut *early_out = nullptr,
    EarlyOut *z_out = nullptr) {
  const int32_t expected_argbuf0_slots = argbuf0.slots;
  const uint32_t spv_id_bound = parsed.spv_id_bound;
  const std::vector<InsView> &insns = parsed.insns;
  const uint32_t exec_model = parsed.exec_model;
  const uint32_t entry_fn_id = parsed.entry_fn_id;
  const uint32_t glsl_ext_id = parsed.glsl_ext_id;
  const auto &non_semantic_ext_ids = parsed.non_semantic_ext_ids;
  const bool spv_early_fragment_tests = parsed.spv_early_fragment_tests;
  if (parsed.spv_xfb) {
    set_err(err_buf, err_cap, "OpExecutionMode Xfb (TransformFeedback) not supported");
    return 2;
  }
  const uint32_t *spv_local_size = parsed.spv_local_size;
  const auto &names = parsed.names;
  const auto &decos = parsed.decos;
  // The SPIR-V Result Type <id> of value `id` (0 if none), for the few rules that depend on the operand's declared
  // signedness, which AIR types do not carry. Built on first use from the grammar's Result Type layout.
  std::unordered_map<uint32_t, uint32_t> result_type_ids;
  bool result_type_ids_built = false;
  auto result_type_of = [&](uint32_t id) -> uint32_t {
    if (!result_type_ids_built) {
      result_type_ids_built = true;
      for (const auto &ins : insns) {
        if (spv_has_result_type(ins.op) && ins.wc >= 3) result_type_ids.emplace(ins.w[2], ins.w[1]);
      }
    }
    auto it = result_type_ids.find(id);
    return it == result_type_ids.end() ? 0u : it->second;
  };

  // tg_spill (cs.rs, dmsh_rewrite.py): a workgroup's shared memory past Metal's 32 KiB lives in the host's dm_tg [[buffer(30)]], a slice for each workgroup
  const bool tg_spilled = exec_model == EM_GLCompute && side.tg_spill != 0;

  // Pass 1: instantiate AIR types/consts/global_vars for this module from parsed decl_insns
  IdTable<SpvType> types(spv_id_bound);
  IdTable<SpvConst> consts(spv_id_bound);
  std::vector<uint32_t> const_order;
  IdTable<SpvVar> global_vars(spv_id_bound);
  std::vector<uint32_t> global_var_order;
  std::unordered_map<const airbc::Type *, uint32_t> air_ty_to_spv_id;

  airbc::Module m;
  std::unordered_map<std::string, airbc::Function *> intrinsic_cache;
  // A composite constant's constituents (SPIR-V order) laid out as its AIR type: a struct with explicit offsets has padding
  // fields between members (member_air_idx says where each member went), a stride-wrapped array wraps each element with its
  // tail padding. Null when the count does not match the type.
  auto layout_const_aggregate = [&](uint32_t spv_ty, std::vector<airbc::Constant *> ops) -> airbc::Constant * {
    const SpvType &t = types[spv_ty];
    airbc::Type *aty = t.air_ty;
    if (!aty) return nullptr;
    if (aty->kind == airbc::Type::Struct && !t.member_air_idx.empty()) {
      if (ops.size() != t.member_air_idx.size()) return nullptr;
      std::vector<airbc::Constant *> full(aty->elems.size(), nullptr);
      for (size_t k = 0; k < ops.size(); ++k) full[t.member_air_idx[k]] = ops[k];
      for (size_t k = 0; k < full.size(); ++k)
        if (!full[k]) full[k] = m.constNull(aty->elems[k]);
      return m.constAggregate(aty, std::move(full));
    }
    if (aty->kind == airbc::Type::Array && t.stride_wrapped && aty->elem && aty->elem->kind == airbc::Type::Struct &&
        aty->elem->elems.size() == 2) {
      airbc::Type *wrap = aty->elem;
      for (auto &o : ops) o = m.constAggregate(wrap, {o, m.constNull(wrap->elems[1])});
    }
    if (aty->kind != airbc::Type::Struct && aty->kind != airbc::Type::Array && aty->kind != airbc::Type::Vector) return nullptr;
    if (ops.size() != (aty->kind == airbc::Type::Struct ? aty->elems.size() : size_t(aty->n))) return nullptr;
    for (size_t k = 0; k < ops.size(); ++k)
      if (ops[k]->type != (aty->kind == airbc::Type::Struct ? aty->elems[k] : aty->elem)) return nullptr;
    return m.constAggregate(aty, std::move(ops));
  };
  auto need_wc = [&](const InsView &iv, uint16_t min_wc) -> bool {
    if (iv.wc < min_wc) {
      set_err(err_buf, err_cap, "truncated SPIR-V instruction opcode " + std::to_string(iv.op));
      return false;
    }
    return true;
  };
  mtlb::Platform plat = to_platform(platform);
  mtlb::Target target = mtlb::make_target(plat, {min_major, min_minor});
  mtlb::Version air_v = mtlb::air_version(plat, target.os_version);
  mtlb::Version lang_v = (air_v.major > 2 || (air_v.major == 2 && air_v.minor >= 7))
                             ? mtlb::Version{3, 2}
                             : mtlb::Version{3, 1};
  if (side.per_vertex) {
    if (exec_model != EM_Fragment || air_v.major != 2 || air_v.minor < 8) {
      set_err(err_buf, err_cap, "vertex_value is a pixel shader's, from iOS 26 and macOS 26 on");
      return 2;
    }
    lang_v = {4, 0};
  }
  char triple_buf[96];
  mtlb::triple(plat, target.os_version, triple_buf, sizeof(triple_buf));
  m.triple = triple_buf;
  m.datalayout =
      "e-p:64:64:64-i1:8:8-i8:8:8-i16:16:16-i32:32:32-i64:64:64-f32:32:32-f64:64:64-"
      "v16:16:16-v24:32:32-v32:32:32-v48:64:64-v64:64:64-v96:128:128-v128:128:128-"
      "v192:256:256-v256:256:256-v512:512:512-v1024:1024:1024-n8:16:32";
  m.sourceFileName = "ibuilder_air_spv.metal";

  auto *tex2d_opaque_ty = m.structTy("struct._texture_2d_t");
  auto *tex2d_ptr_ty = m.ptrTy(tex2d_opaque_ty, 1);
  auto *samp_opaque_ty = m.structTy("struct._sampler_t");
  auto *samp_ptr_ty = m.ptrTy(samp_opaque_ty, 2);
  auto *tex2d_elem_ty = m.structTy("struct.metal::texture2d");
  m.setBody(tex2d_elem_ty, {tex2d_ptr_ty});
  auto *samp_elem_ty = m.structTy("struct.metal::sampler");
  m.setBody(samp_elem_ty, {samp_ptr_ty});
  std::unordered_map<std::string, airbc::Type *> tex_ptr_cache;
  std::unordered_map<std::string, airbc::Type *> tex_elem_cache;
  tex_ptr_cache["texture_2d"] = tex2d_ptr_ty;
  tex_elem_cache["texture_2d"] = tex2d_elem_ty;
  auto get_tex_ptr_ty = [&](const SpvType &t) -> airbc::Type * {
    std::string sfx = image_air_suffix(t);
    auto it = tex_ptr_cache.find(sfx);
    if (it != tex_ptr_cache.end()) return it->second;
    auto *op_ty = m.structTy("struct._" + sfx + "_t");
    auto *pty = m.ptrTy(op_ty, 1);
    tex_ptr_cache[sfx] = pty;
    return pty;
  };
  auto get_tex_elem_ty = [&](const SpvType &t) -> airbc::Type * {
    std::string sfx = image_air_suffix(t);
    auto it = tex_elem_cache.find(sfx);
    if (it != tex_elem_cache.end()) return it->second;
    auto *pty = get_tex_ptr_ty(t);
    auto *ety = m.structTy(image_metal_struct_name(t) + "." + sfx);
    m.setBody(ety, {pty});
    tex_elem_cache[sfx] = ety;
    return ety;
  };

  for (size_t decl_idx : parsed.decl_insns) {
    const auto &iv = insns[decl_idx];

    switch (iv.op) {
      case OpTypeVoid: {
        if (!need_wc(iv, 2)) return 1;
        SpvType t; t.kind = SpvType::Void; t.air_ty = m.voidTy();
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeBool: {
        if (!need_wc(iv, 2)) return 1;
        SpvType t; t.kind = SpvType::Bool; t.air_ty = m.intTy(1);
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeInt: {
        if (!need_wc(iv, 4)) return 1;
        uint32_t w = iv.w[2];
        if (w != 8 && w != 16 && w != 32 && w != 64) {
          set_err(err_buf, err_cap, "unsupported int width " + std::to_string(w));
          return 2;
        }
        SpvType t; t.kind = SpvType::Int; t.width = w; t.is_signed = iv.w[3] != 0;
        t.air_ty = m.intTy(t.width);
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeFloat: {
        if (!need_wc(iv, 3)) return 1;
        if (iv.w[2] != 16 && iv.w[2] != 32) {
          set_err(err_buf, err_cap, "unsupported float width " + std::to_string(iv.w[2]));
          return 2;
        }
        SpvType t; t.kind = SpvType::Float; t.width = iv.w[2];
        t.air_ty = (t.width == 16) ? m.halfTy() : m.floatTy();
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeVector: {
        if (!need_wc(iv, 4)) return 1;
        if (iv.w[3] < 2 || iv.w[3] > 4) {
          set_err(err_buf, err_cap, "unsupported vector count " + std::to_string(iv.w[3]));
          return 2;
        }
        auto eit = types.find(iv.w[2]);
        if (eit == types.end() || !eit->second.air_ty) {
          set_err(err_buf, err_cap, "OpTypeVector missing elem type");
          return 2;
        }
        if (eit->second.kind != SpvType::Int && eit->second.kind != SpvType::Float && eit->second.kind != SpvType::Bool) {
          set_err(err_buf, err_cap, "OpTypeVector of a non-scalar type");
          return 2;
        }
        SpvType t; t.kind = SpvType::Vector; t.elem_id = iv.w[2]; t.count = iv.w[3];
        t.depth = 1;
        t.air_ty = m.vecTy(eit->second.air_ty, t.count);
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeMatrix: {
        if (!need_wc(iv, 4)) return 1;
        auto eit = types.find(iv.w[2]);
        if (eit == types.end() || !eit->second.air_ty) {
          set_err(err_buf, err_cap, "OpTypeMatrix missing col type");
          return 2;
        }
        // Shader matrices have 2 to 4 vector columns; the lowering unrolls per column
        if (eit->second.kind != SpvType::Vector || iv.w[3] < 2 || iv.w[3] > 4) {
          set_err(err_buf, err_cap, "unsupported OpTypeMatrix (" + std::to_string(iv.w[3]) + " columns)");
          return 2;
        }
        SpvType t; t.kind = SpvType::Matrix; t.elem_id = iv.w[2]; t.count = iv.w[3];
        t.depth = eit->second.depth + 1;
        t.air_ty = m.arrayTy(eit->second.air_ty, t.count);
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeArray: {
        if (!need_wc(iv, 4)) return 1;
        SpvType t; t.kind = SpvType::Array; t.elem_id = iv.w[2];
        // The type would hold the default length while the shader reads the constant the host may specialize: it keeps its .metal
        if (consts.count(iv.w[3]) && consts[iv.w[3]].is_spec) {
          set_err(err_buf, err_cap, "array sized by a spec constant not supported");
          return 2;
        }
        uint64_t raw_len = consts.count(iv.w[3]) ? consts[iv.w[3]].raw : 1;
        if (raw_len > (1u << 24)) {
          set_err(err_buf, err_cap, "OpTypeArray count too large");
          return 2;
        }
        uint32_t len = static_cast<uint32_t>(raw_len);
        t.count = len;
        auto eit = types.find(t.elem_id);
        if (eit == types.end() || !eit->second.air_ty) {
          set_err(err_buf, err_cap, "OpTypeArray missing elem type");
          return 2;
        }
        t.depth = eit->second.depth + 1;
        if (t.depth > kMaxTypeDepth) { set_err(err_buf, err_cap, "SPIR-V types nested too deeply"); return 2; }
        airbc::Type *ety = eit->second.air_ty;
        uint32_t stride = get_decos(decos, iv.w[1]).array_stride;
        uint32_t nat_sz = air_exact_size(ety);
        if (stride > 0 && nat_sz > 0 && stride != nat_sz) {
          if (stride < nat_sz) {
            set_err(err_buf, err_cap, "OpTypeArray stride smaller than element size");
            return 2;
          }
          auto *wrap = m.structTy("struct.spv_stride_" + std::to_string(iv.w[1]));
          m.setBody(wrap, {ety, m.arrayTy(m.intTy(8), stride - nat_sz)}, /*packed=*/true);
          t.array_stride = stride;
          t.stride_wrapped = true;
          t.air_ty = m.arrayTy(wrap, len);
        } else {
          t.array_stride = stride;
          t.air_ty = m.arrayTy(ety, len);
        }
        types[iv.w[1]] = t;
        if (t.stride_wrapped) air_ty_to_spv_id[t.air_ty] = iv.w[1];
        break;
      }
      case OpTypeRuntimeArray: {
        SpvType t; t.kind = SpvType::Array; t.elem_id = iv.w[2]; t.count = 0;
        auto rit = types.find(t.elem_id);
        auto *ety = rit != types.end() ? rit->second.air_ty : nullptr;
        if (!ety) { set_err(err_buf, err_cap, "OpTypeRuntimeArray missing elem type"); return 2; }
        t.depth = rit->second.depth + 1;
        if (t.depth > kMaxTypeDepth) { set_err(err_buf, err_cap, "SPIR-V types nested too deeply"); return 2; }
        uint32_t stride = get_decos(decos, iv.w[1]).array_stride;
        uint32_t nat_sz = air_exact_size(ety);
        if (stride > 0 && nat_sz > 0 && stride != nat_sz) {
          if (stride < nat_sz) {
            set_err(err_buf, err_cap, "OpTypeRuntimeArray stride smaller than element size");
            return 2;
          }
          auto *wrap = m.structTy("struct.spv_stride_" + std::to_string(iv.w[1]));
          m.setBody(wrap, {ety, m.arrayTy(m.intTy(8), stride - nat_sz)}, /*packed=*/true);
          t.array_stride = stride;
          t.stride_wrapped = true;
          t.air_ty = m.arrayTy(wrap, 0);
        } else {
          t.array_stride = stride;
          t.air_ty = m.arrayTy(ety, 0);
        }
        types[iv.w[1]] = t;
        if (t.stride_wrapped) air_ty_to_spv_id[t.air_ty] = iv.w[1];
        break;
      }
      case OpTypeStruct: {
        if (!need_wc(iv, 2)) return 1;
        SpvType t; t.kind = SpvType::Struct;
        t.is_buffer_block = get_decos(decos, iv.w[1]).buffer_block;
        std::vector<airbc::Type *> mems;
        std::unordered_map<uint32_t, airbc::Type *> custom_member_tys;
        const auto dit = decos.find(iv.w[1]);
        if (dit != decos.end() && (!dit->second.member_row_major.empty() || !dit->second.member_matrix_strides.empty())) {
          for (uint16_t k = 2; k < iv.wc; ++k) {
            uint32_t mi = static_cast<uint32_t>(k - 2);
            bool is_rm = dit->second.member_row_major.count(mi) > 0;
            auto ms_it = dit->second.member_matrix_strides.find(mi);
            if (!is_rm && ms_it == dit->second.member_matrix_strides.end()) continue;
            struct ArrLvl { uint32_t count; uint32_t stride; };
            std::vector<ArrLvl> arr_chain;
            uint32_t mtid = iv.w[k];
            auto mit = types.find(mtid);
            while (mit != types.end() && mit->second.kind == SpvType::Array) {
              arr_chain.push_back({mit->second.count, mit->second.array_stride});
              mtid = mit->second.elem_id;
              mit = types.find(mtid);
            }
            if (mit == types.end() || mit->second.kind != SpvType::Matrix) {
              set_err(err_buf, err_cap, "MatrixStride on non-matrix member not supported");
              return 2;
            }
            auto col_it = types.find(mit->second.elem_id);
            if (col_it == types.end() || col_it->second.kind != SpvType::Vector || !col_it->second.air_ty) {
              set_err(err_buf, err_cap, "invalid matrix column type");
              return 2;
            }
            auto sc_it = types.find(col_it->second.elem_id);
            if (sc_it == types.end() || !sc_it->second.air_ty) {
              set_err(err_buf, err_cap, "invalid matrix scalar type");
              return 2;
            }
            uint32_t ncols = mit->second.count;
            uint32_t nrows = col_it->second.count;
            uint32_t major_n = is_rm ? nrows : ncols;
            uint32_t minor_n = is_rm ? ncols : nrows;
            airbc::Type *major_vec_ty = m.vecTy(sc_it->second.air_ty, minor_n);
            uint32_t nat_stride = air_exact_size(major_vec_ty);
            uint32_t mstride = (ms_it != dit->second.member_matrix_strides.end()) ? ms_it->second : nat_stride;
            if (nat_stride == 0 || mstride < nat_stride) {
              set_err(err_buf, err_cap, "non-natural MatrixStride not supported");
              return 2;
            }
            if (!is_rm && mstride == nat_stride) continue;
            SpvType::MatMemberLayout ml;
            ml.row_major = is_rm;
            ml.matrix_stride = mstride;
            ml.major_count = major_n;
            ml.minor_count = minor_n;
            ml.mat_tid = mtid;
            ml.major_vec_ty = major_vec_ty;
            if (mstride > nat_stride) {
              auto *wrap = m.structTy("struct.spv_mstride_" + std::to_string(iv.w[1]) + "_" + std::to_string(mi));
              m.setBody(wrap, {major_vec_ty, m.arrayTy(m.intTy(8), mstride - nat_stride)}, /*packed=*/true);
              ml.mem_mat_ty = m.arrayTy(wrap, major_n);
              ml.stride_wrapped = true;
            } else {
              ml.mem_mat_ty = m.arrayTy(major_vec_ty, major_n);
              ml.stride_wrapped = false;
            }
            airbc::Type *cur_ty = ml.mem_mat_ty;
            ml.arr_level_wrapped.assign(arr_chain.size(), false);
            for (size_t ai = arr_chain.size(); ai-- > 0;) {
              uint32_t esz = air_exact_size(cur_ty);
              uint32_t astride = arr_chain[ai].stride;
              if (astride > 0 && astride < esz) {
                set_err(err_buf, err_cap, "matrix array stride smaller than matrix size");
                return 2;
              }
              if (astride > esz) {
                auto *awrap = m.structTy("struct.spv_mastride_" + std::to_string(iv.w[1]) + "_" + std::to_string(mi) + "_" + std::to_string(ai));
                m.setBody(awrap, {cur_ty, m.arrayTy(m.intTy(8), astride - esz)}, /*packed=*/true);
                cur_ty = m.arrayTy(awrap, arr_chain[ai].count);
                ml.arr_level_wrapped[ai] = true;
              } else {
                cur_ty = m.arrayTy(cur_ty, arr_chain[ai].count);
              }
            }
            custom_member_tys[mi] = cur_ty;
            t.member_mat_layouts[mi] = std::move(ml);
          }
        }
        bool has_offsets = (dit != decos.end() && !dit->second.member_offsets.empty());
        bool use_packed = false;
        if (has_offsets) {
          uint64_t cur_off = 0;
          bool layout_ok = true;
          for (uint16_t k = 2; k < iv.wc; ++k) {
            uint32_t mi = static_cast<uint32_t>(k - 2);
            t.members.push_back(iv.w[k]);
            auto mit = types.find(iv.w[k]);
            auto *mty = custom_member_tys.count(mi) ? custom_member_tys[mi]
                                                    : (mit != types.end() ? mit->second.air_ty : nullptr);
            if (!mty) { set_err(err_buf, err_cap, "OpTypeStruct missing member type"); return 2; }
            t.depth = std::max(t.depth, mit->second.depth + 1);
            auto oit = dit->second.member_offsets.find(mi);
            if (oit != dit->second.member_offsets.end()) {
              uint64_t target_off = oit->second;
              if (target_off < cur_off) { layout_ok = false; break; }
              if (target_off > cur_off) {
                uint64_t pad = target_off - cur_off;
                if (pad > UINT32_MAX) { layout_ok = false; break; }
                mems.push_back(m.arrayTy(m.intTy(8), static_cast<uint32_t>(pad)));
                cur_off = target_off;
              }
            }
            uint64_t msz = air_exact_size(mty);
            if (cur_off + msz > UINT32_MAX) { layout_ok = false; break; }
            t.member_air_idx.push_back(static_cast<uint32_t>(mems.size()));
            mems.push_back(mty);
            cur_off += msz;
          }
          if (!layout_ok) {
            set_err(err_buf, err_cap, "overlapping struct member offset");
            return 2;
          }
          use_packed = true;
        } else {
          for (uint16_t k = 2; k < iv.wc; ++k) {
            uint32_t mi = static_cast<uint32_t>(k - 2);
            t.members.push_back(iv.w[k]);
            auto mit = types.find(iv.w[k]);
            auto *mty = custom_member_tys.count(mi) ? custom_member_tys[mi]
                                                    : (mit != types.end() ? mit->second.air_ty : nullptr);
            if (!mty) { set_err(err_buf, err_cap, "OpTypeStruct missing member type"); return 2; }
            t.depth = std::max(t.depth, mit->second.depth + 1);
            mems.push_back(mty);
          }
        }
        if (t.depth > kMaxTypeDepth) { set_err(err_buf, err_cap, "SPIR-V types nested too deeply"); return 2; }
        std::string sname = names.count(iv.w[1]) ? ("struct." + names.at(iv.w[1])) : ("struct.spv_" + std::to_string(iv.w[1]));
        t.air_ty = m.structTy(sname);
        m.setBody(t.air_ty, mems, use_packed);
        types[iv.w[1]] = t;
        if (!t.member_air_idx.empty()) air_ty_to_spv_id[t.air_ty] = iv.w[1];
        break;
      }
      case OpTypeImage: {
        if (!need_wc(iv, 9)) return 1;
        SpvType t; t.kind = SpvType::Image;
        t.elem_id = iv.w[2];
        t.image_dim = iv.w[3];
        t.image_depth = iv.w[4];
        t.image_arrayed = iv.w[5];
        t.image_ms = iv.w[6];
        t.image_sampled = iv.w[7];
        t.image_format = iv.w[8];
        t.air_ty = get_tex_ptr_ty(t);
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeSampler: {
        if (!need_wc(iv, 2)) return 1;
        SpvType t; t.kind = SpvType::Sampler;
        t.air_ty = samp_ptr_ty;
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeSampledImage: {
        if (!need_wc(iv, 3)) return 1;
        SpvType t; t.kind = SpvType::SampledImage; t.elem_id = iv.w[2];
        auto *img_pty = types.count(t.elem_id) && types[t.elem_id].air_ty ? types[t.elem_id].air_ty : tex2d_ptr_ty;
        t.air_ty = m.literalStructTy({img_pty, samp_ptr_ty});
        types[iv.w[1]] = t;
        break;
      }
      case OpTypePointer: {
        if (!need_wc(iv, 4)) return 1;
        SpvType t; t.kind = SpvType::Pointer; t.storage_class = iv.w[2]; t.elem_id = iv.w[3];
        auto eit = types.find(t.elem_id);
        if (eit == types.end() || !eit->second.air_ty) {
          set_err(err_buf, err_cap, "OpTypePointer missing pointee type");
          return 2;
        }
        t.depth = eit->second.depth + 1;
        if (t.depth > kMaxTypeDepth) { set_err(err_buf, err_cap, "SPIR-V types nested too deeply"); return 2; }
        bool is_bb = eit->second.is_buffer_block;
        unsigned as = (t.storage_class == SC_StorageBuffer ||
                       t.storage_class == SC_PhysicalStorageBuffer ||
                       (t.storage_class == SC_Uniform && is_bb)) ? 1 :
                      (t.storage_class == SC_Uniform || t.storage_class == SC_PushConstant) ? 2 :
                      (t.storage_class == SC_Workgroup) ? (tg_spilled ? 1 : 3) : 0;
        t.air_ty = m.ptrTy(eit->second.air_ty, as);
        types[iv.w[1]] = t;
        break;
      }
      case OpTypeFunction: {
        if (!need_wc(iv, 3)) return 1;
        SpvType t; t.kind = SpvType::Function;
        types[iv.w[1]] = t;
        break;
      }
      case OpConstantTrue: {
        if (!need_wc(iv, 3)) return 1;
        SpvConst c; c.type_id = iv.w[1]; c.raw = 1;
        auto tit = types.find(c.type_id);
        if (tit == types.end() || !tit->second.air_ty) { set_err(err_buf, err_cap, "OpConstantTrue missing type"); return 2; }
        c.air_const = m.constInt(tit->second.air_ty, 1);
        consts[iv.w[2]] = c;
        const_order.push_back(iv.w[2]);
        break;
      }
      case OpConstantFalse: {
        if (!need_wc(iv, 3)) return 1;
        SpvConst c; c.type_id = iv.w[1]; c.raw = 0;
        auto tit = types.find(c.type_id);
        if (tit == types.end() || !tit->second.air_ty) { set_err(err_buf, err_cap, "OpConstantFalse missing type"); return 2; }
        c.air_const = m.constInt(tit->second.air_ty, 0);
        consts[iv.w[2]] = c;
        const_order.push_back(iv.w[2]);
        break;
      }
      case OpConstant: {
        if (!need_wc(iv, 4)) return 1;
        SpvConst c; c.type_id = iv.w[1];
        uint64_t val = iv.w[3];
        if (iv.wc >= 5) val |= (static_cast<uint64_t>(iv.w[4]) << 32);
        c.raw = val;
        auto tit = types.find(c.type_id);
        if (tit == types.end() || !tit->second.air_ty) { set_err(err_buf, err_cap, "OpConstant missing type"); return 2; }
        const auto &ty = tit->second;
        if (ty.kind == SpvType::Float) {
          c.air_const = m.constFPBits(ty.air_ty, (ty.width == 16) ? (val & 0xffffu) : val);
        } else {
          c.air_const = m.constInt(ty.air_ty, static_cast<int64_t>(val));
        }
        consts[iv.w[2]] = c;
        const_order.push_back(iv.w[2]);
        break;
      }
      case OpConstantComposite: {
        if (!need_wc(iv, 3)) return 1;
        SpvConst c; c.type_id = iv.w[1]; c.is_composite = true;
        auto tit = types.find(c.type_id);
        if (tit == types.end() || !tit->second.air_ty) { set_err(err_buf, err_cap, "OpConstantComposite missing type"); return 2; }
        std::vector<airbc::Constant *> ops;
        for (uint16_t k = 3; k < iv.wc; ++k) {
          c.elems.push_back(iv.w[k]);
          auto cit = consts.find(iv.w[k]);
          if (cit == consts.end() || !cit->second.air_const) { set_err(err_buf, err_cap, "OpConstantComposite missing element"); return 2; }
          ops.push_back(cit->second.air_const);
        }
        c.air_const = layout_const_aggregate(c.type_id, std::move(ops));
        if (!c.air_const) { set_err(err_buf, err_cap, "OpConstantComposite does not match its type"); return 3; }
        consts[iv.w[2]] = c;
        const_order.push_back(iv.w[2]);
        break;
      }
      case OpConstantNull:
      case OpUndef: {
        if (!need_wc(iv, 3)) return 1;
        SpvConst c; c.type_id = iv.w[1]; c.is_null = (iv.op == OpConstantNull);
        auto tit = types.find(c.type_id);
        if (tit == types.end() || !tit->second.air_ty || tit->second.kind == SpvType::Void ||
            tit->second.kind == SpvType::Pointer || tit->second.kind == SpvType::Image ||
            tit->second.kind == SpvType::Sampler || tit->second.kind == SpvType::SampledImage ||
            tit->second.kind == SpvType::Function) {
          set_err(err_buf, err_cap, "OpConstantNull/Undef missing or unsupported type");
          return 2;
        }
        c.air_const = (iv.op == OpUndef) ? m.constUndef(tit->second.air_ty)
                                         : m.constNull(tit->second.air_ty);
        consts[iv.w[2]] = c;
        const_order.push_back(iv.w[2]);
        break;
      }
      case OpSpecConstantTrue:
      case OpSpecConstantFalse:
      case OpSpecConstant: {
        if (!need_wc(iv, iv.op == OpSpecConstant ? 4 : 3)) return 1;
        SpvConst c; c.type_id = iv.w[1]; c.is_spec = true;
        c.spec_id = get_decos(decos, iv.w[2]).spec_id >= 0 ? get_decos(decos, iv.w[2]).spec_id : 0;
        if (iv.op == OpSpecConstantTrue) c.raw = 1;
        else if (iv.op == OpSpecConstant) {
          c.raw = iv.w[3];
          if (iv.wc >= 5) c.raw |= (static_cast<uint64_t>(iv.w[4]) << 32);
        }
        consts[iv.w[2]] = c;
        const_order.push_back(iv.w[2]);
        break;
      }
      case OpSpecConstantComposite: {
        if (!need_wc(iv, 3)) return 1;
        SpvConst c; c.type_id = iv.w[1]; c.is_composite = true;
        auto tit = types.find(c.type_id);
        if (tit == types.end() || !tit->second.air_ty) {
          set_err(err_buf, err_cap, "OpSpecConstantComposite missing type");
          return 2;
        }
        bool has_spec_elem = false;
        std::vector<airbc::Constant *> ops;
        for (uint16_t k = 3; k < iv.wc; ++k) {
          c.elems.push_back(iv.w[k]);
          auto eit = consts.find(iv.w[k]);
          if (eit == consts.end()) {
            set_err(err_buf, err_cap, "OpSpecConstantComposite missing constant element");
            return 2;
          }
          if (eit->second.is_spec || eit->second.is_spec_composite) {
            has_spec_elem = true;
          } else if (eit->second.air_const) {
            ops.push_back(eit->second.air_const);
          } else {
            set_err(err_buf, err_cap, "OpSpecConstantComposite missing constant element");
            return 2;
          }
        }
        if (has_spec_elem) {
          c.is_spec_composite = true;
        } else {
          c.air_const = layout_const_aggregate(c.type_id, std::move(ops));
          if (!c.air_const) { set_err(err_buf, err_cap, "OpSpecConstantComposite does not match its type"); return 3; }
        }
        consts[iv.w[2]] = c;
        const_order.push_back(iv.w[2]);
        break;
      }
      case OpSpecConstantOp: {
        set_err(err_buf, err_cap, "OpSpecConstantOp not supported");
        return 2;
      }
      case OpVariable: {
        if (!need_wc(iv, 4)) return 1;
        SpvVar v;
        v.ptr_type_id = iv.w[1];
        v.id = iv.w[2];
        v.storage_class = iv.w[3];
        if (iv.wc >= 5) v.init_id = iv.w[4];
        v.pointee_type_id = types[v.ptr_type_id].elem_id;
        v.name = find_name_or(names, v.id, "v" + std::to_string(v.id));
        const auto &d = get_decos(decos, v.id);
        v.location = d.location;
        v.component = d.component;
        v.builtin = d.builtin;
        v.set = d.set;
        v.binding = d.binding;
        v.flat = d.flat;
        v.no_perspective = d.no_perspective;
        v.centroid = d.centroid;
        v.sample = d.sample;
        v.non_writable = d.non_writable;
        v.index = d.index;
        global_vars[v.id] = v;
        global_var_order.push_back(v.id);
        break;
      }
      default:
        break;
    }
  }

  auto is_subgroup_mask_bi = [](int32_t bi) {
    return bi >= static_cast<int32_t>(BI_SubgroupEqMask) && bi <= static_cast<int32_t>(BI_SubgroupLtMask);
  };

  // Resolves the unique Workgroup or StorageBuffer global targeted by a 2-argument
  // `dmsh_shared_store8/16_<N>(off, val)` helper (Ryujinx HelperFunctionManager.GenerateSharedStore;
  // SPIRV-Cross adds the 3rd memory parameter only when emitting MSL). Fail-closed: returns 0 if
  // the helper body is missing, does not take 2 parameters, calls another function, references any
  // non-shared global or more than one global, or targets an unexpected element layout.
  auto resolve_dmsh_shared_store_global = [&](uint32_t callee_id) -> uint32_t {
    auto fit = parsed.fn_spans.find(callee_id);
    if (fit == parsed.fn_spans.end()) return 0;
    uint32_t param_count = 0;
    uint32_t target_vid = 0;
    auto check_ptr_id = [&](uint32_t pid) -> bool {
      auto git = global_vars.find(pid);
      if (git == global_vars.end()) return true;
      const auto &gv = git->second;
      if (gv.storage_class != SC_Workgroup && gv.storage_class != SC_StorageBuffer) return false;
      auto pt_it = types.find(gv.pointee_type_id);
      if (pt_it == types.end()) return false;
      auto is_i32_array = [&](uint32_t tid) -> bool {
        auto it = types.find(tid);
        if (it == types.end() || it->second.kind != SpvType::Array) return false;
        auto eit = types.find(it->second.elem_id);
        return eit != types.end() && eit->second.kind == SpvType::Int && eit->second.width == 32;
      };
      bool layout_ok = is_i32_array(gv.pointee_type_id);
      if (!layout_ok && gv.storage_class == SC_StorageBuffer && pt_it->second.kind == SpvType::Struct &&
          !pt_it->second.members.empty() && is_i32_array(pt_it->second.members[0])) {
        auto dit = decos.find(gv.pointee_type_id);
        int32_t off0 = 0;
        if (dit != decos.end()) {
          auto oit = dit->second.member_offsets.find(0);
          if (oit != dit->second.member_offsets.end()) off0 = oit->second;
        }
        layout_ok = (off0 == 0);
      }
      if (!layout_ok) return false;
      if (target_vid == 0) target_vid = pid;
      else if (target_vid != pid) return false;
      return true;
    };
    for (size_t k = fit->second.start; k < fit->second.end; ++k) {
      const auto &hiv = insns[k];
      if (hiv.op == OpFunctionParameter) {
        ++param_count;
      } else if (hiv.op == OpFunctionCall) {
        return 0;
      } else if ((hiv.op == OpAccessChain || hiv.op == OpInBoundsAccessChain ||
                  hiv.op == OpLoad || hiv.op == OpCopyObject || hiv.op == OpBitcast) && hiv.wc >= 4) {
        if (!check_ptr_id(hiv.w[3])) return 0;
      } else if ((hiv.op == OpStore || hiv.op == OpAtomicStore) && hiv.wc >= 2) {
        if (!check_ptr_id(hiv.w[1])) return 0;
      } else if ((hiv.op == OpAtomicLoad || hiv.op == OpAtomicFAddEXT ||
                  (hiv.op >= OpAtomicExchange && hiv.op <= OpAtomicXor)) && hiv.wc >= 4) {
        if (!check_ptr_id(hiv.w[3])) return 0;
      }
    }
    if (param_count != 2) return 0;
    return target_vid;
  };

  // Collect live global resources, gl_PerVertex accessed builtins, border_emu float-sample samplers, volatile dm_uword UBO loads, and fragment side-effects
  std::unordered_set<uint32_t> live_vars;
  std::unordered_set<int32_t> pv_accessed_builtins;
  std::unordered_set<uint32_t> border_used_smp_vars;
  std::unordered_set<uint32_t> volatile_ubo_loads;
  bool has_own_side_effects = false;
  {
    auto is_uword_ubo_name = [](const std::string &nm) -> bool {
      size_t pos = nm.find("_c");
      if (pos == std::string::npos || pos == 0 || pos + 2 >= nm.size()) return false;
      for (size_t i = 0; i < pos; ++i) {
        if (nm[i] < 'a' || nm[i] > 'z') return false;
      }
      int slot = 0;
      for (size_t i = pos + 2; i < nm.size(); ++i) {
        if (nm[i] < '0' || nm[i] > '9') return false;
        if (slot > 100) return false;
        slot = slot * 10 + (nm[i] - '0');
      }
      return slot >= 3 && slot <= 99;
    };
    const auto &fn_spans = parsed.fn_spans;
    // Map SSA IDs -> loaded scalar texture/sampler/sampled_image var ID for border_emu detection
    std::unordered_map<uint32_t, uint32_t> id_to_tex_var;
    std::unordered_map<uint32_t, uint32_t> id_to_smp_var;
    std::unordered_map<uint32_t, std::string> uword_ptr_key;
    std::unordered_map<uint32_t, std::string> uword_val_to_key;
    std::unordered_map<uint32_t, uint32_t> uword_val_load_id;
    std::unordered_map<std::string, std::vector<uint32_t>> uword_key_loads;
    std::unordered_map<std::string, uint32_t> uword_cmp_counts;
    const auto &uword_local_store_count = parsed.uword_local_store_count;
    std::unordered_map<uint32_t, std::string> local_uword_key;
    std::unordered_set<uint32_t> visited_fns;
    std::vector<uint32_t> stack = {entry_fn_id};
    while (!stack.empty()) {
      uint32_t fid = stack.back();
      stack.pop_back();
      if (!visited_fns.insert(fid).second) continue;
      auto fit = fn_spans.find(fid);
      if (fit == fn_spans.end()) continue;
      for (size_t k = fit->second.start; k < fit->second.end; ++k) {
        const auto &iv = insns[k];
        if (iv.op == OpKill || iv.op == OpDemoteToHelperInvocation || iv.op == OpImageWrite) {
          has_own_side_effects = true;
        } else if (iv.op == OpAtomicStore || iv.op == OpAtomicFAddEXT || (iv.op >= OpAtomicExchange && iv.op <= OpAtomicXor)) {
          has_own_side_effects = true;
        }
        if (iv.op == OpFunctionCall && iv.wc >= 4) {
          int ss_bits = match_dmsh_shared_store_bits(names, iv.w[3]);
          if (ss_bits == 0) {
            stack.push_back(iv.w[3]);
          } else if (iv.wc == 6) {
            if (uint32_t gvid = resolve_dmsh_shared_store_global(iv.w[3])) {
              live_vars.insert(gvid);
              if (global_vars[gvid].storage_class == SC_StorageBuffer) {
                has_own_side_effects = true;
              }
            }
          }
          for (uint16_t j = 4; j < iv.wc; ++j) {
            if (global_vars.count(iv.w[j])) live_vars.insert(iv.w[j]);
          }
        } else if (iv.op == OpLoad && iv.wc >= 4) {
          uint32_t res_id = iv.w[2], ptr_id = iv.w[3];
          if (uword_ptr_key.count(ptr_id)) {
            const auto &key = uword_ptr_key[ptr_id];
            uword_val_to_key[res_id] = key;
            uword_val_load_id[res_id] = res_id;
            uword_key_loads[key].push_back(res_id);
          } else if (local_uword_key.count(ptr_id)) {
            uword_val_to_key[res_id] = local_uword_key[ptr_id];
          }
          if (global_vars.count(ptr_id)) {
            live_vars.insert(ptr_id);
            const auto &gv = global_vars[ptr_id];
            if (gv.storage_class == SC_UniformConstant && gv.set == 0) {
              const auto &pt = types[gv.pointee_type_id];
              if (pt.kind == SpvType::Image) id_to_tex_var[res_id] = ptr_id;
              else if (pt.kind == SpvType::Sampler) id_to_smp_var[res_id] = ptr_id;
              else if (pt.kind == SpvType::SampledImage) {
                id_to_tex_var[res_id] = ptr_id;
                id_to_smp_var[res_id] = ptr_id;
              }
            }
          }
        } else if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc >= 4) {
          uint32_t res_id = iv.w[2], base_id = iv.w[3];
          std::string base_key;
          bool have_uword_base = false;
          if (uword_ptr_key.count(base_id)) {
            base_key = uword_ptr_key[base_id];
            have_uword_base = true;
          } else if (global_vars.count(base_id)) {
            const auto &gv = global_vars[base_id];
            if (gv.storage_class == SC_Uniform && is_uword_ubo_name(gv.name)) {
              base_key = std::to_string(base_id);
              have_uword_base = true;
            }
          }
          if (have_uword_base) {
            bool all_const_idx = true;
            for (uint16_t j = 4; j < iv.wc; ++j) {
              auto cit = consts.find(iv.w[j]);
              if (cit == consts.end() || cit->second.is_spec) {
                all_const_idx = false;
                break;
              }
              base_key += ":" + std::to_string(static_cast<uint32_t>(cit->second.raw));
            }
            if (all_const_idx) uword_ptr_key[res_id] = std::move(base_key);
          }
          if (global_vars.count(base_id)) {
            live_vars.insert(base_id);
            const auto &gv = global_vars[base_id];
            if (gv.storage_class == SC_Output && iv.wc >= 5) {
              auto dit = decos.find(gv.pointee_type_id);
              if (dit != decos.end() && !dit->second.member_builtins.empty() && consts.count(iv.w[4])) {
                uint32_t mi = static_cast<uint32_t>(consts[iv.w[4]].raw);
                auto mbit = dit->second.member_builtins.find(mi);
                if (mbit != dit->second.member_builtins.end()) pv_accessed_builtins.insert(mbit->second);
              }
            }
          }
        } else if ((iv.op == OpCopyObject || iv.op == OpBitcast) && iv.wc >= 4) {
          if (iv.op == OpCopyObject && global_vars.count(iv.w[3])) live_vars.insert(iv.w[3]);
          if (iv.op == OpCopyObject && id_to_tex_var.count(iv.w[3])) id_to_tex_var[iv.w[2]] = id_to_tex_var[iv.w[3]];
          if (iv.op == OpCopyObject && id_to_smp_var.count(iv.w[3])) id_to_smp_var[iv.w[2]] = id_to_smp_var[iv.w[3]];
          if (uword_val_to_key.count(iv.w[3])) uword_val_to_key[iv.w[2]] = uword_val_to_key[iv.w[3]];
          if (uword_val_load_id.count(iv.w[3])) uword_val_load_id[iv.w[2]] = uword_val_load_id[iv.w[3]];
        } else if (iv.op == OpCompositeExtract && iv.wc >= 5) {
          if (uword_val_to_key.count(iv.w[3])) {
            std::string ek = uword_val_to_key[iv.w[3]];
            for (uint16_t j = 4; j < iv.wc; ++j) ek += ":" + std::to_string(iv.w[j]);
            uword_val_to_key[iv.w[2]] = ek;
            if (uword_val_load_id.count(iv.w[3])) {
              uint32_t lid = uword_val_load_id[iv.w[3]];
              uword_val_load_id[iv.w[2]] = lid;
              uword_key_loads[ek].push_back(lid);
            }
          }
        } else if ((iv.op == OpIEqual || iv.op == OpINotEqual) && iv.wc >= 5) {
          uint32_t a_id = iv.w[3], b_id = iv.w[4];
          auto is_plain_int_const = [&](uint32_t id) {
            auto cit = consts.find(id);
            return cit != consts.end() && !cit->second.is_spec;
          };
          if (uword_val_to_key.count(a_id) && is_plain_int_const(b_id)) {
            uword_cmp_counts[uword_val_to_key[a_id]]++;
          } else if (uword_val_to_key.count(b_id) && is_plain_int_const(a_id)) {
            uword_cmp_counts[uword_val_to_key[b_id]]++;
          }
        } else if (iv.op == OpSampledImage && iv.wc >= 5) {
          if (id_to_tex_var.count(iv.w[3])) id_to_tex_var[iv.w[2]] = id_to_tex_var[iv.w[3]];
          if (id_to_smp_var.count(iv.w[4])) id_to_smp_var[iv.w[2]] = id_to_smp_var[iv.w[4]];
        } else if ((iv.op == OpImageSampleImplicitLod || iv.op == OpImageSampleExplicitLod ||
                    iv.op == OpImageSampleProjImplicitLod || iv.op == OpImageSampleProjExplicitLod) && iv.wc >= 5) {
          // Matches border.rs: only non-Dref .sample(spvDescriptorSet0.<smp>, ...) on scalar float non-depth textures
          uint32_t si_id = iv.w[3];
          if (id_to_tex_var.count(si_id) && id_to_smp_var.count(si_id)) {
            const auto &tv = global_vars[id_to_tex_var[si_id]];
            const auto &tpt = types[tv.pointee_type_id];
            const SpvType *img_t = (tpt.kind == SpvType::SampledImage && types.count(tpt.elem_id))
                                       ? &types[tpt.elem_id]
                                       : (tpt.kind == SpvType::Image ? &tpt : nullptr);
            if (img_t && img_t->image_dim != Dim_Buffer && !img_t->image_ms && types.count(img_t->elem_id) &&
                types[img_t->elem_id].kind == SpvType::Float && types[img_t->elem_id].width == 32) {
              border_used_smp_vars.insert(id_to_smp_var[si_id]);
            }
          }
        } else if (iv.op == OpStore && iv.wc >= 3) {
          if (global_vars.count(iv.w[1])) live_vars.insert(iv.w[1]);
          auto sc_it = uword_local_store_count.find(iv.w[1]);
          if (sc_it != uword_local_store_count.end() && sc_it->second == 1 && uword_val_to_key.count(iv.w[2])) {
            local_uword_key[iv.w[1]] = uword_val_to_key[iv.w[2]];
          }
        } else if (iv.op == OpAtomicStore && iv.wc >= 5) {
          if (global_vars.count(iv.w[1])) live_vars.insert(iv.w[1]);
        } else if ((iv.op >= OpAtomicLoad && iv.op <= OpAtomicXor || iv.op == OpAtomicFAddEXT || iv.op == OpImageTexelPointer) && iv.wc >= 4) {
          if (global_vars.count(iv.w[3])) live_vars.insert(iv.w[3]);
        }
      }
    }
    for (const auto &[key, cnt] : uword_cmp_counts) {
      if (cnt > 1) {
        auto kit = uword_key_loads.find(key);
        if (kit != uword_key_loads.end()) {
          for (uint32_t lid : kit->second) volatile_ubo_loads.insert(lid);
        }
      }
    }
  }

  // Classify global variables
  std::vector<SpvVar *> inputs, subgroup_mask_inputs, helper_invoc_inputs, outputs, resources, push_constants;
  // gl_SamplePosition: no Metal input of its own; it is get_sample_position(sample_id), as `xcrun metal` lowers it (the fragment
  // takes the SampleId input's argument, or a sample_id argument of its own when the shader has none)
  std::vector<SpvVar *> sample_pos_inputs;
  for (uint32_t vid : global_var_order) {
    auto &v = global_vars[vid];
    if (v.storage_class == SC_Input) {
      if (is_subgroup_mask_bi(v.builtin)) subgroup_mask_inputs.push_back(&v);
      else if (v.builtin == BI_HelperInvocation) helper_invoc_inputs.push_back(&v);
      else if (v.builtin == BI_SamplePosition && exec_model == EM_Fragment) sample_pos_inputs.push_back(&v);
      else inputs.push_back(&v);
    }
    else if (v.storage_class == SC_Output) outputs.push_back(&v);
    else if (v.storage_class == SC_PushConstant) push_constants.push_back(&v);
    else if (v.storage_class == SC_Uniform || v.storage_class == SC_StorageBuffer || v.storage_class == SC_UniformConstant) {
      if (live_vars.count(v.id)) resources.push_back(&v);
    }
  }
  // Direct [[buffer(Binding)]] arguments (kAirDirectBufferSet): out of the argument buffers, each its own entry argument
  std::vector<SpvVar *> direct_bufs;
  {
    std::set<int32_t> direct_locs;
    for (auto it = resources.begin(); it != resources.end();) {
      SpvVar *rv = *it;
      if (rv->set != kAirDirectBufferSet) { ++it; continue; }
      const bool is_buf = (rv->storage_class == SC_StorageBuffer || rv->storage_class == SC_Uniform) &&
                          types.count(rv->pointee_type_id) && types[rv->pointee_type_id].kind == SpvType::Struct;
      if (!is_buf || rv->binding < 0 || rv->binding > 30 || !direct_locs.insert(rv->binding).second) {
        set_err(err_buf, err_cap, "direct buffer " + rv->name + ": not one struct buffer at a free [[buffer(0..30)]]");
        return 2;
      }
      direct_bufs.push_back(rv);
      it = resources.erase(it);
    }
  }

  WideImageAtomics wide_atomics;
  if (int rc = pair_wide_image_atomics(insns, [&](uint32_t id) {
        auto git = global_vars.find(id);
        auto tit = git == global_vars.end() ? types.end() : types.find(git->second.pointee_type_id);
        return tit != types.end() && tit->second.kind == SpvType::Image && tit->second.image_format == ImgFmt_Rg32ui;
      }, wide_atomics, err_buf, err_cap)) {
    return rc;
  }

  auto res_as = [&](const SpvVar *rv) -> unsigned {
    if (rv->storage_class == SC_StorageBuffer) return 1;
    if (rv->storage_class == SC_Uniform) {
      const auto &raw_pt = types[rv->pointee_type_id];
      const auto &pt = (raw_pt.kind == SpvType::Array && types.count(raw_pt.elem_id)) ? types[raw_pt.elem_id] : raw_pt;
      return pt.is_buffer_block ? 1 : 2;
    }
    return 2;
  };

  auto sort_io = [](SpvVar *a, SpvVar *b) {
    if (a->builtin != b->builtin) return a->builtin < b->builtin;
    return a->location < b->location;
  };
  std::sort(inputs.begin(), inputs.end(), sort_io);
  std::sort(outputs.begin(), outputs.end(), sort_io);

  // A user stage input / output that is a struct (a GLSL interface block `in VertexOut { vec4 a; vec4 b; }`, or an array
  // of them) would have to be flattened into one Metal argument per member and location; it was passed whole under one
  // float4 `user(locnN)` and crashed MTLCompilerService (SPIRV-Cross's in_block / io-block tests). gl_PerVertex (a struct
  // of BuiltIn members) is flattened above and is not affected. The Switch shaders' varyings are vec4s by location; such
  // a shader keeps its .metal.
  if (exec_model == EM_Vertex || exec_model == EM_Fragment) {
    auto is_user_block = [&](const SpvVar *v) -> bool {
      if (v->builtin >= 0 || !types.count(v->pointee_type_id)) return false;
      uint32_t tid = v->pointee_type_id;
      for (int guard = 0; guard < 8 && types.count(tid) && types[tid].kind == SpvType::Array; ++guard) tid = types[tid].elem_id;
      if (!types.count(tid) || types[tid].kind != SpvType::Struct) return false;
      auto dit = decos.find(tid);
      return dit == decos.end() || dit->second.member_builtins.empty();
    };
    for (auto *v : inputs) {
      if (is_user_block(v)) { set_err(err_buf, err_cap, "struct-typed stage input block not supported"); return 2; }
      if (v->builtin < 0 && types.count(v->pointee_type_id)) {
        const auto &pt = types[v->pointee_type_id];
        if (pt.kind == SpvType::Matrix) {
          set_err(err_buf, err_cap, "matrix-typed stage input not supported");
          return 2;
        }
        if (pt.kind == SpvType::Array) {
          set_err(err_buf, err_cap, "array-typed stage input not supported");
          return 2;
        }
      }
    }
    for (auto *v : outputs) {
      if (is_user_block(v)) { set_err(err_buf, err_cap, "struct-typed stage output block not supported"); return 2; }
    }
    // Two stage I/O variables sharing one Location (via Component packing) cannot be bound to distinct Metal
    // attribute(n) / user(locnN) / color(n) slots without packing them into one vector; duplicate inputs crash
    // MTLCompilerService and duplicate outputs collide. Distinct Index values (dual-source blending) stay distinct.
    std::unordered_set<int32_t> seen_in_locs;
    for (auto *v : inputs) {
      if (v->builtin >= 0 || v->location < 0) continue;
      if (!seen_in_locs.insert(v->location).second) {
        set_err(err_buf, err_cap, "duplicate stage input location (Component packing not supported)");
        return 2;
      }
    }
    std::set<std::pair<int32_t, int32_t>> seen_out_locs;
    for (auto *v : outputs) {
      if (v->builtin >= 0 || v->location < 0) continue;
      int32_t eff_idx = static_cast<int32_t>(v->index);
      if (!seen_out_locs.emplace(v->location, eff_idx).second) {
        set_err(err_buf, err_cap, "duplicate stage output location (Component packing not supported)");
        return 2;
      }
    }
  }

  // per_vertex (pervertex.rs): the translator's flat inputs dm_pv<L>_<v>, at location 64 + 3 L + v, are vertex v's value of attribute L: one vertex_value<float4> argument
  // for each L, read at the vertex. Checked as the MSL rewrite does
  struct PerVertexInput { SpvVar *var; uint32_t loc, vertex; };
  std::vector<PerVertexInput> per_vertex_inputs;
  if (side.per_vertex) {
    std::vector<SpvVar *> rest;
    std::set<uint32_t> attrs;
    for (auto *v : inputs) {
      unsigned loc = 0, vertex = 0;
      int used = 0;
      if (v->builtin >= 0 || v->name.compare(0, 5, "dm_pv") != 0) {
        rest.push_back(v);
        continue;
      }
      const auto &pt = types[v->pointee_type_id];
      if (std::sscanf(v->name.c_str(), "dm_pv%u_%u%n", &loc, &vertex, &used) != 2 || used != static_cast<int>(v->name.size()) || loc > 31 || vertex > 2 ||
          v->location != static_cast<int32_t>(64 + 3 * loc + vertex) || pt.air_ty != m.vecTy(m.floatTy(), 4)) {
        set_err(err_buf, err_cap, "per-vertex input " + v->name + " at location " + std::to_string(v->location));
        return 2;
      }
      per_vertex_inputs.push_back({v, loc, vertex});
      attrs.insert(loc);
    }
    if (per_vertex_inputs.empty()) {
      set_err(err_buf, err_cap, "vertex_value asked for, and the shader has no per-vertex input");
      return 2;
    }
    for (auto *v : rest) {
      if (v->builtin < 0 && v->location >= 0 && attrs.count(static_cast<uint32_t>(v->location))) {
        set_err(err_buf, err_cap, "an attribute read both per vertex and interpolated");
        return 2;
      }
    }
    inputs = std::move(rest);
  }

  // Spec constants -> air.fc_initializer globals + CNST metadata
  std::vector<mtlb::FunctionConstant> fc_tags;
  std::deque<std::string> fc_names;
  std::vector<airbc::Metadata *> fc_md_nodes;
  std::vector<uint32_t> spec_cids;
  for (uint32_t cid : const_order) {
    const auto &c = consts[cid];
    if (c.is_spec) spec_cids.push_back(cid);
  }
  std::sort(spec_cids.begin(), spec_cids.end(), [&](uint32_t a, uint32_t b) {
    if (consts[a].spec_id != consts[b].spec_id) return consts[a].spec_id < consts[b].spec_id;
    return a < b;
  });
  // A Metal function constant has one type per index: two spec constants with one SpecId and different types (legal
  // SPIR-V, each read at its own type) cannot both be one, and the library they made was refused by Metal at pipeline
  // creation ("constant fc0 is of type UInt but value found has type Bool"). Such a shader keeps its .metal.
  {
    std::unordered_map<uint32_t, uint8_t> type_of_spec_id;
    for (uint32_t cid : spec_cids) {
      const auto &c = consts[cid];
      uint8_t mdt = mtl_data_type(types, c.type_id);
      auto [it, inserted] = type_of_spec_id.emplace(c.spec_id, mdt);
      if (!inserted && it->second != mdt) {
        set_err(err_buf, err_cap, "spec constants share SpecId " + std::to_string(c.spec_id) + " with different types");
        return 2;
      }
    }
  }
  for (uint32_t cid : spec_cids) {
    auto &c = consts[cid];
    std::string cname = find_name_or(names, cid, "fc" + std::to_string(c.spec_id));
    bool is_bool = types[c.type_id].kind == SpvType::Bool;
    airbc::Type *gty = is_bool ? m.intTy(8) : types[c.type_id].air_ty;
    if (!gty) { set_err(err_buf, err_cap, "spec constant missing type"); return 2; }
    std::string tname = is_bool ? "bool" : msl_type_name(types, c.type_id);
    uint8_t mdt = mtl_data_type(types, c.type_id);
    std::string sfx;
    if (is_bool) {
      sfx = "_b";
    } else if (tname == "float") {
      sfx = "_f";
    } else if (tname == "half") {
      sfx = "_Dh";
    } else if (tname == "int") {
      sfx = "_i";
    } else if (tname == "uint") {
      sfx = "_j";
    } else if (tname == "short") {
      sfx = "_s";
    } else if (tname == "ushort") {
      sfx = "_t";
    } else if (tname == "char") {
      sfx = "_c";
    } else if (tname == "uchar") {
      sfx = "_h";
    } else if (tname == "long") {
      sfx = "_l";
    } else if (tname == "ulong") {
      sfx = "_m";
    } else {
      sfx = "_j";
    }
    std::string sym = "_Z" + std::to_string(cname.size()) + cname + ".MTL_FC_INIT_" + std::to_string(c.spec_id) + sfx;
    uint32_t align = is_bool ? 1 : std::max(1u, type_byte_size(types, c.type_id));
    auto *gv = m.addGlobal(sym, gty, 2, m.constUndef(gty), align, airbc::Link_Internal, 1, true);
    gv->section = "air.fc_initializer";
    gv->externallyInitialized = true;
    c.fc_global = gv;

    fc_names.push_back(cname);
    // Optional function constant (required = 0, 4-element metadata) matching SPIRV-Cross / xcrun metal:
    // if the caller does not specialize SpecId, entry_bb falls back to the SPIR-V default `c.raw`.
    fc_tags.push_back({fc_names.back(), mdt, static_cast<uint16_t>(c.spec_id), 0});
    fc_md_nodes.push_back(m.mdNode({
        m.mdValue(gv),
        m.mdString(tname),
        m.mdString(fc_names.back()),
        m.mdValue(m.constInt(m.intTy(32), c.spec_id)),
    }));
  }

  // Build function signature & resource bindings
  std::vector<airbc::Type *> param_tys;
  std::vector<std::vector<airbc::Attr>> param_attrs;
  std::unordered_map<uint32_t, unsigned> input_arg_idx;
  for (auto *iv : inputs) {
    input_arg_idx[iv->id] = static_cast<unsigned>(param_tys.size());
    if (iv->builtin == BI_SampleMask) {
      param_tys.push_back(m.intTy(32));
    } else {
      param_tys.push_back(types[iv->pointee_type_id].air_ty);
    }
    param_attrs.push_back({});
  }
  std::map<uint32_t, unsigned> per_vertex_args;  // attribute -> its vertex_value argument
  auto *per_vertex_ty = per_vertex_inputs.empty() ? nullptr : m.ptrTy(m.structTy("struct._vertex_value_t"), 1);
  for (const auto &pv : per_vertex_inputs) {
    if (!per_vertex_args.emplace(pv.loc, static_cast<unsigned>(param_tys.size())).second) continue;
    param_tys.push_back(per_vertex_ty);
    param_attrs.push_back({airbc::Attr::get("nocapture"), airbc::Attr::get("readonly")});
  }
  int32_t sample_id_arg_idx = -1;  // the sample_id argument gl_SamplePosition is computed from
  bool synth_sample_id = false;    // ... added for it (the shader has no SampleId input)
  if (!sample_pos_inputs.empty()) {
    for (auto *iv : inputs) {
      if (iv->builtin == BI_SampleId) {
        sample_id_arg_idx = static_cast<int32_t>(input_arg_idx[iv->id]);
        break;
      }
    }
    if (sample_id_arg_idx < 0) {
      sample_id_arg_idx = static_cast<int32_t>(param_tys.size());
      synth_sample_id = true;
      param_tys.push_back(m.intTy(32));
      param_attrs.push_back({});
    }
  }
  int32_t synth_lane_arg_idx = -1;
  const bool need_ballot_kk3 = parsed.need_ballot_kk3;
  const bool need_lane_arg = parsed.need_lane_arg;
  const bool has_subgroup_ops = parsed.has_subgroup_ops;
  const auto &subgroup_fns = parsed.subgroup_fns;
  if (exec_model == EM_Vertex) {
    for (auto *iv : inputs) {
      if (iv->builtin == BI_SubgroupSize || iv->builtin == BI_SubgroupLocalInvocationId) {
        set_err(err_buf, err_cap, "subgroup stage inputs not supported in vertex shader");
        return 2;
      }
    }
    if (!subgroup_mask_inputs.empty() || need_lane_arg) {
      set_err(err_buf, err_cap, "subgroup stage inputs not supported in vertex shader");
      return 2;
    }
  }
  bool active_kk3 = (side.enable_metalwa && exec_model != EM_Vertex && need_ballot_kk3);
  bool active_kk9 = (side.enable_metalwa && exec_model != EM_Vertex && has_subgroup_ops);
  if (!subgroup_mask_inputs.empty() || active_kk3 || need_lane_arg) {
    for (auto *iv : inputs) {
      if (iv->builtin == BI_SubgroupLocalInvocationId) {
        synth_lane_arg_idx = static_cast<int32_t>(input_arg_idx[iv->id]);
        break;
      }
    }
    if (synth_lane_arg_idx < 0) {
      synth_lane_arg_idx = static_cast<int32_t>(param_tys.size());
      param_tys.push_back(m.intTy(32));
      param_attrs.push_back({});
    }
  }

  uint32_t vp_c0_var_id = 0;
  int32_t synth_bi_arg_idx = -1;
  if (exec_model == EM_Vertex && side.rewrite_vp_base_instance) {
    for (uint32_t rv_id : global_var_order) {
      const auto &gv = global_vars[rv_id];
      if ((gv.storage_class == SC_Uniform || gv.storage_class == SC_StorageBuffer) && gv.name == "vp_c0") {
        vp_c0_var_id = rv_id;
        break;
      }
    }
    if (vp_c0_var_id != 0) {
      auto is_c_u32 = [&](uint32_t id, uint32_t want) -> bool {
        auto it = consts.find(id);
        return it != consts.end() && !it->second.is_spec && static_cast<uint32_t>(it->second.raw) == want;
      };
      std::unordered_set<uint32_t> vec4_ptrs;
      bool uses_bi = false;
      for (const auto &iv : insns) {
        if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc >= 5) {
          uint32_t res_id = iv.w[2], base_id = iv.w[3];
          if (base_id == vp_c0_var_id && iv.wc >= 6 && is_c_u32(iv.w[4], 0) && is_c_u32(iv.w[5], 100)) {
            if (iv.wc == 6) {
              vec4_ptrs.insert(res_id);
              uses_bi = true;
            } else if (iv.wc == 7 && is_c_u32(iv.w[6], 1)) {
              uses_bi = true;
            }
          } else if (vec4_ptrs.count(base_id) && iv.wc == 5 && is_c_u32(iv.w[4], 1)) {
            uses_bi = true;
          }
        }
      }
      if (uses_bi) {
        for (auto *iv : inputs) {
          if (iv->builtin == BI_BaseInstance) {
            synth_bi_arg_idx = static_cast<int32_t>(input_arg_idx[iv->id]);
            break;
          }
        }
        if (synth_bi_arg_idx < 0) {
          synth_bi_arg_idx = static_cast<int32_t>(param_tys.size());
          param_tys.push_back(m.intTy(32));
          param_attrs.push_back({});
        }
      } else {
        vp_c0_var_id = 0;
      }
    }
  }

  // Vertex shadow-input (_bv) state
  struct VsShadowParam {
    uint32_t input_var_id = 0;
    uint32_t float_slot = 0;
    int32_t other_slot = -1;
    bool other_is_sint = false;
    unsigned vf_arg_idx = UINT32_MAX;
    unsigned vo_arg_idx = UINT32_MAX;
    std::string var_name;
  };
  std::vector<VsShadowParam> vs_shadow_params;
  std::unordered_map<uint32_t, size_t> vs_shadow_by_var;
  if (side.vs_shadow_count > 0) {
    if (exec_model != EM_Vertex || !side.vs_shadows) {
      set_err(err_buf, err_cap, "vs_shadows only supported for vertex shaders");
      return 2;
    }
    for (size_t si = 0; si < side.vs_shadow_count; ++si) {
      const auto &sr = side.vs_shadows[si];
      SpvVar *match_iv = nullptr;
      for (auto *iv : inputs) {
        if (iv->builtin < 0 && iv->location == static_cast<int32_t>(sr.location)) {
          match_iv = iv;
          break;
        }
      }
      if (!match_iv) {
        set_err(err_buf, err_cap, "vs_shadows: missing active input at location " + std::to_string(sr.location));
        return 2;
      }
      const auto &pt = types[match_iv->pointee_type_id];
      const SpvType *et = (pt.kind == SpvType::Vector && types.count(pt.elem_id)) ? &types[pt.elem_id] : nullptr;
      if (!et || pt.count != 4 || et->kind != SpvType::Int || et->width != 32) {
        set_err(err_buf, err_cap, "vs_shadows: input at location " + std::to_string(sr.location) + " is not int4/uint4");
        return 2;
      }
      VsShadowParam sp;
      sp.input_var_id = match_iv->id;
      sp.float_slot = sr.float_slot;
      sp.other_slot = sr.other_slot;
      sp.other_is_sint = sr.other_is_sint != 0;
      sp.var_name = match_iv->name.empty() ? ("v_loc" + std::to_string(sr.location)) : match_iv->name;
      sp.vf_arg_idx = static_cast<unsigned>(param_tys.size());
      param_tys.push_back(m.vecTy(m.floatTy(), 4));
      param_attrs.push_back({});
      if (sr.other_slot >= 0) {
        sp.vo_arg_idx = static_cast<unsigned>(param_tys.size());
        param_tys.push_back(m.vecTy(m.intTy(32), 4));
        param_attrs.push_back({});
      }
      vs_shadow_by_var[match_iv->id] = vs_shadow_params.size();
      vs_shadow_params.push_back(std::move(sp));
    }
  }

  // Group resources by descriptor set for ArgumentBuffer mode
  struct ArgBufSet {
    int32_t set = 0;
    std::vector<SpvVar *> vars;
    airbc::Type *struct_ty = nullptr;
    unsigned arg_idx = 0;
  };
  std::map<int32_t, ArgBufSet> arg_sets;
  std::unordered_map<uint32_t, unsigned> direct_res_arg_idx;
  std::unordered_map<uint32_t, unsigned> direct_smp_arg_idx;
  std::unordered_map<uint32_t, std::pair<int32_t, unsigned>> argbuf_res_slot;
  std::unordered_map<uint32_t, std::pair<int32_t, unsigned>> argbuf_smp_slot;
  // A sampled texture_buffer (GLSL samplerBuffer) has no sampler in the MSL path's argument buffer: SPIRV-Cross
  // (CompilerMSL::analyze_argument_buffers) declares a sampler for a combined image sampler only when its dim is not
  // Buffer, and Metal cannot sample a texture_buffer anyway. Set 0 follows the reflection: a sampler it names is kept.
  std::unordered_set<uint32_t> argbuf_buffer_no_smp;

  // border_emu (dm_border + <smp>_w + FC 216) state
  struct BorderSampler {
    uint32_t smp_var_id = 0;
    std::string name_w;
    uint32_t bit = 0;
    unsigned argbuf_slot = 0;
  };
  std::vector<BorderSampler> border_samplers;
  std::unordered_map<uint32_t, uint32_t> border_smp_bit; // smp_var_id -> bit 0..31
  airbc::Type *dm_border_ty = nullptr;
  unsigned border_buf_slot = UINT32_MAX;
  airbc::GlobalVariable *fc_border_off = nullptr;
  airbc::GlobalVariable *fc_pool_mark_off = nullptr;
  airbc::GlobalVariable *fc_mwa3 = nullptr;

  struct PoolMeta {
    airbc::Type *struct_ty = nullptr;
    airbc::Type *smp_struct_ty = nullptr;
    bool marked = false;
    bool is_sampler = false;
    bool is_sampled_image = false;
    bool is_buffer_pool = false;
    std::string elem_msl;
    std::string smp_name;
    const SpvType *img_type = nullptr;
  };
  std::unordered_map<uint32_t, PoolMeta> pool_vars;
  bool any_marked_pool = false;

  for (auto *rv : resources) {
    const auto &pt = types[rv->pointee_type_id];
    const SpvType *img_t = nullptr;
    if (pt.kind == SpvType::Image) {
      img_t = &pt;
    } else if (pt.kind == SpvType::SampledImage && types.count(pt.elem_id)) {
      img_t = &types[pt.elem_id];
    } else if (pt.kind == SpvType::Array && types.count(pt.elem_id)) {
      const auto &et = types[pt.elem_id];
      if (et.kind == SpvType::Image) img_t = &et;
      else if (et.kind == SpvType::SampledImage && types.count(et.elem_id)) img_t = &types[et.elem_id];
    }
    if (img_t && !is_valid_metal_image_type(*img_t)) {
      set_err(err_buf, err_cap, "unsupported Metal image resource type");
      return 2;
    }
    // A Sampled Type Metal has no texture of (64-bit or narrow integers, double) would be declared texture<float>: refused
    if (img_t && image_texel_kind(*img_t, types) == TexelKind::None) {
      set_err(err_buf, err_cap, "unsupported image Sampled Type");
      return 2;
    }
  }

  if (binding_mode == 1) {
    for (auto *rv : resources) {
      if (res_as(rv) == 1 && !rv->non_writable) {
        has_own_side_effects = true;
      }
      arg_sets[rv->set].set = rv->set;
      arg_sets[rv->set].vars.push_back(rv);
    }
    for (auto &[sid, aset] : arg_sets) {
      auto res_cat = [&](const SpvVar *rv) -> int {
        if (rv->storage_class == SC_UniformConstant) return 2;
        if (res_as(rv) == 1) return 1;
        return 0;
      };
      if (sid == 0 && argbuf0.has_layout) {
        // The reflection's [[id]]s are the MSL path's (SPIRV-Cross's own order, not the bindings'): lay set 0 out in
        // that order. Each slot is checked against the reflection again where it is numbered (the metadata below).
        std::unordered_map<uint32_t, int32_t> want;
        for (auto *rv : aset.vars) {
          auto it = argbuf0.by_name.find(rv->name);
          if (it == argbuf0.by_name.end()) {
            set_err(err_buf, err_cap, "argbuf0: resource " + rv->name + " has no slot in the reflection");
            return 2;
          }
          want[rv->id] = it->second.arg_id;
        }
        std::sort(aset.vars.begin(), aset.vars.end(), [&](SpvVar *a, SpvVar *b) {
          int32_t wa = want[a->id], wb = want[b->id];
          if (wa != wb) return wa < wb;
          return a->id < b->id;
        });
      } else {
        std::sort(aset.vars.begin(), aset.vars.end(), [&](SpvVar *a, SpvVar *b) {
          int ca = res_cat(a), cb = res_cat(b);
          if (ca != cb) return ca < cb;
          if (a->binding != b->binding) return a->binding < b->binding;
          return a->id < b->id;
        });
      }
      std::vector<airbc::Type *> fields;
      for (auto *rv : aset.vars) {
        const auto &pt = types[rv->pointee_type_id];
        if (pt.kind == SpvType::Array && types.count(pt.elem_id)) {
          const auto &et = types[pt.elem_id];
          if (sid == 0 && pt.count >= kPoolMin && is_pool_row_fetch(rv->name)) {
            set_err(err_buf, err_cap, "unsupported row-fetch pool " + rv->name);
            return 2;
          }
          if (sid == 0 && is_pool_candidate(rv->name, pt.count)) {
            if (is_pool_image_name(rv->name) && !is_pool_fallback(rv->name)) {
              set_err(err_buf, err_cap, "unsupported image pool from UBO: " + rv->name);
              return 2;
            }
            if (et.kind != SpvType::Image && et.kind != SpvType::Sampler && et.kind != SpvType::SampledImage) {
              set_err(err_buf, err_cap, "unsupported non-descriptor pool " + rv->name);
              return 2;
            }
            const SpvType *img_t = (et.kind == SpvType::SampledImage && types.count(et.elem_id)) ? &types[et.elem_id]
                                 : (et.kind == SpvType::Image) ? &et : nullptr;
            bool is_buf_pool = (img_t && img_t->image_dim == Dim_Buffer);
            bool no_smp_pool = is_buf_pool && et.kind == SpvType::SampledImage &&
                               !(argbuf0.has_layout && argbuf0.by_name.count(rv->name + "Smplr"));
            if (et.kind == SpvType::SampledImage && !no_smp_pool && !is_pool_candidate(rv->name + "Smplr", pt.count)) {
              set_err(err_buf, err_cap, "unsupported non-pool sampler for sampled image pool " + rv->name);
              return 2;
            }
            auto make_pool_struct = [&](const std::string &pname, airbc::Type *elem_air_ty, const std::string &sfx, bool is_buf) -> airbc::Type * {
              auto *arr_wrap = m.structTy("struct.metal::array.pool." + std::to_string(sid) + "." + std::to_string(fields.size()) + sfx);
              m.setBody(arr_wrap, {m.arrayTy(elem_air_ty, 1)});
              auto *pstruct = m.structTy("struct.spvPool_" + pname);
              if (is_buf) {
                m.setBody(pstruct, {m.intTy(32), m.intTy(32), m.intTy(64), arr_wrap}, /*packed=*/false);
              } else {
                m.setBody(pstruct, {m.intTy(32), m.intTy(64), arr_wrap}, /*packed=*/false);
              }
              return pstruct;
            };
            bool is_smp = (et.kind == SpvType::Sampler);
            bool marked = !is_smp && !is_pool_image_name(rv->name) && is_pool_fallback(rv->name);
            if (marked) any_marked_pool = true;
            unsigned fi = static_cast<unsigned>(fields.size());
            PoolMeta pm;
            pm.marked = marked;
            pm.is_sampler = is_smp;
            pm.is_sampled_image = (et.kind == SpvType::SampledImage);
            pm.is_buffer_pool = is_buf_pool;
            pm.img_type = img_t;
            pm.elem_msl = is_smp ? "sampler" : image_msl_name(*img_t, types);
            airbc::Type *elem_air = is_smp ? samp_elem_ty : get_tex_elem_ty(*img_t);
            pm.struct_ty = make_pool_struct(rv->name, elem_air, "", is_buf_pool);
            fields.push_back(m.ptrTy(pm.struct_ty, 2));
            argbuf_res_slot[rv->id] = {sid, fi};
            if (no_smp_pool) {
              argbuf_buffer_no_smp.insert(rv->id);
            } else if (et.kind == SpvType::SampledImage) {
              pm.smp_name = rv->name + "Smplr";
              pm.smp_struct_ty = make_pool_struct(pm.smp_name, samp_elem_ty, ".s", false);
              fields.push_back(m.ptrTy(pm.smp_struct_ty, 2));
              argbuf_smp_slot[rv->id] = {sid, fi + 1};
            }
            pool_vars[rv->id] = std::move(pm);
            continue;
          }
          if (pt.count > 65536) {
            set_err(err_buf, err_cap, "ArgumentBuffer descriptor array count > 65536");
            return 2;
          }
        }
        unsigned fi = static_cast<unsigned>(fields.size());
        if (pt.kind == SpvType::Image) {
          fields.push_back(get_tex_elem_ty(pt));
          argbuf_res_slot[rv->id] = {sid, fi};
        } else if (pt.kind == SpvType::Sampler) {
          fields.push_back(samp_elem_ty);
          argbuf_res_slot[rv->id] = {sid, fi};
        } else if (pt.kind == SpvType::SampledImage) {
          const auto &img_t = types[pt.elem_id];
          fields.push_back(get_tex_elem_ty(img_t));
          argbuf_res_slot[rv->id] = {sid, fi};
          if (img_t.image_dim == Dim_Buffer &&
              !(sid == 0 && argbuf0.has_layout && argbuf0.by_name.count(rv->name + "Smplr"))) {
            argbuf_buffer_no_smp.insert(rv->id);
          } else {
            fields.push_back(samp_elem_ty);
            argbuf_smp_slot[rv->id] = {sid, fi + 1};
          }
        } else if (pt.kind == SpvType::Array && types.count(pt.elem_id)) {
          const auto &et = types[pt.elem_id];
          uint32_t cnt = std::max(1u, pt.count);
          if (et.kind == SpvType::SampledImage) {
            const auto &img_t = types[et.elem_id];
            auto *arr_t = m.structTy("struct.metal::array." + std::to_string(sid) + "." + std::to_string(fi));
            m.setBody(arr_t, {m.arrayTy(get_tex_elem_ty(img_t), cnt)});
            fields.push_back(arr_t);
            argbuf_res_slot[rv->id] = {sid, fi};
            // an array of samplerBuffer: no sampler array either, like the single one above
            if (img_t.image_dim == Dim_Buffer &&
                !(sid == 0 && argbuf0.has_layout && argbuf0.by_name.count(rv->name + "Smplr"))) {
              argbuf_buffer_no_smp.insert(rv->id);
              continue;
            }
            auto *arr_s = m.structTy("struct.metal::array." + std::to_string(sid) + "." + std::to_string(fi + 1));
            m.setBody(arr_s, {m.arrayTy(samp_elem_ty, cnt)});
            fields.push_back(arr_s);
            argbuf_smp_slot[rv->id] = {sid, fi + 1};
          } else {
            airbc::Type *ew = nullptr;
            if (et.kind == SpvType::Image) ew = get_tex_elem_ty(et);
            else if (et.kind == SpvType::Sampler) ew = samp_elem_ty;
            else {
              set_err(err_buf, err_cap, "UBO/SSBO descriptor arrays not supported in ArgumentBuffer mode");
              return 2;
            }
            auto *arr_wrap = m.structTy("struct.metal::array." + std::to_string(sid) + "." + std::to_string(fi));
            m.setBody(arr_wrap, {m.arrayTy(ew, cnt)});
            fields.push_back(arr_wrap);
            argbuf_res_slot[rv->id] = {sid, fi};
          }
        } else {
          unsigned as = res_as(rv);
          fields.push_back(m.ptrTy(pt.air_ty, as));
          argbuf_res_slot[rv->id] = {sid, fi};
        }
      }
      // Append border_emu twin samplers + dm_border pointer to set 0 matching border.rs exactly
      if (enable_border_emu && sid == 0 && !border_used_smp_vars.empty()) {
        for (auto *rv : aset.vars) {
          if (border_samplers.size() >= 32) break;
          const auto &pt = types[rv->pointee_type_id];
          if ((pt.kind == SpvType::Sampler || pt.kind == SpvType::SampledImage) &&
              border_used_smp_vars.count(rv->id)) {
            uint32_t bit = static_cast<uint32_t>(border_samplers.size());
            std::string nw = (pt.kind == SpvType::SampledImage ? (rv->name + "Smplr") : rv->name) + "_w";
            unsigned slot = static_cast<unsigned>(fields.size());
            fields.push_back(samp_elem_ty);
            border_smp_bit[rv->id] = bit;
            border_samplers.push_back({rv->id, std::move(nw), bit, slot});
          }
        }
        if (!border_samplers.empty()) {
          dm_border_ty = m.structTy("struct.dm_border_t");
          m.setBody(dm_border_ty, {m.intTy(32), m.arrayTy(m.vecTy(m.floatTy(), 4), 32)}, /*packed=*/false);
          border_buf_slot = static_cast<unsigned>(fields.size());
          fields.push_back(m.ptrTy(dm_border_ty, 2));
          fc_border_off = m.addGlobal("_Z13dm_border_off.MTL_FC_INIT_216_b", m.intTy(8), 2, m.constUndef(m.intTy(8)), 1, airbc::Link_Internal, 1, true);
          fc_border_off->section = "air.fc_initializer";
          fc_border_off->externallyInitialized = true;
          fc_names.push_back("dm_border_off");
          fc_tags.push_back({fc_names.back(), 53 /*MTLDataTypeBool*/, 216, 0 /*optional*/});
          fc_md_nodes.push_back(m.mdNode({
              m.mdValue(fc_border_off),
              m.mdString("bool"),
              m.mdString(fc_names.back()),
              m.mdValue(m.constInt(m.intTy(32), 216)),
          }));
        }
      }
      aset.struct_ty = m.structTy("struct.spvDescriptorSetBuffer" + std::to_string(sid));
      m.setBody(aset.struct_ty, fields);
      aset.arg_idx = static_cast<unsigned>(param_tys.size());
      param_tys.push_back(m.ptrTy(aset.struct_ty, 2));
      param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::get("align", 8), airbc::Attr::str("air-buffer-no-alias")});
    }
  } else {
    std::sort(resources.begin(), resources.end(), [](SpvVar *a, SpvVar *b) {
      return a->binding < b->binding;
    });
    for (auto *rv : resources) {
      direct_res_arg_idx[rv->id] = static_cast<unsigned>(param_tys.size());
      const auto &pt = types[rv->pointee_type_id];
      if (pt.kind == SpvType::Array) {
        set_err(err_buf, err_cap, "descriptor arrays require ArgumentBuffer binding mode");
        return 2;
      }
      if (pt.kind == SpvType::SampledImage) {
        param_tys.push_back(types[pt.elem_id].air_ty);
        if (types[pt.elem_id].image_sampled == 2) {
          param_attrs.push_back({});
        } else {
          param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture")});
        }
        direct_smp_arg_idx[rv->id] = static_cast<unsigned>(param_tys.size());
        param_tys.push_back(samp_ptr_ty);
        param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture")});
      } else if (pt.kind == SpvType::Image || pt.kind == SpvType::Sampler) {
        param_tys.push_back(pt.air_ty);
        if (pt.kind == SpvType::Image && pt.image_sampled == 2) {
          param_attrs.push_back({});
        } else {
          param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture")});
        }
      } else {
        unsigned as = res_as(rv);
        param_tys.push_back(m.ptrTy(pt.air_ty, as));
        std::vector<airbc::Attr> attrs = {airbc::Attr::get("nocapture"), airbc::Attr::str("air-buffer-no-alias")};
        if (as == 2 || rv->non_writable) attrs.push_back(airbc::Attr::get("readonly"));
        param_attrs.push_back(std::move(attrs));
      }
    }
  }
  std::unordered_map<uint32_t, unsigned> pc_arg_idx;
  for (auto *pc : push_constants) {
    pc_arg_idx[pc->id] = static_cast<unsigned>(param_tys.size());
    param_tys.push_back(m.ptrTy(types[pc->pointee_type_id].air_ty, 2));
    param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::str("air-buffer-no-alias")});
  }
  std::unordered_map<uint32_t, unsigned> direct_buf_arg_idx;
  for (auto *rv : direct_bufs) {
    const bool taken = binding_mode == 1 ? arg_sets.count(rv->binding) > 0
                                         : std::any_of(resources.begin(), resources.end(), [&](const SpvVar *o) { return o->binding == rv->binding; });
    if (taken || (side.emit_geometry_capture && rv->binding == 13)) {
      set_err(err_buf, err_cap, "direct buffer " + rv->name + " at [[buffer(" + std::to_string(rv->binding) + ")]] collides with another binding");
      return 2;
    }
    const unsigned as = res_as(rv);
    if (as == 1 && !rv->non_writable) has_own_side_effects = true;
    direct_buf_arg_idx[rv->id] = static_cast<unsigned>(param_tys.size());
    param_tys.push_back(m.ptrTy(types[rv->pointee_type_id].air_ty, as));
    std::vector<airbc::Attr> attrs = {airbc::Attr::get("nocapture"), airbc::Attr::str("air-buffer-no-alias")};
    if (as == 2 || rv->non_writable) attrs.push_back(airbc::Attr::get("readonly"));
    param_attrs.push_back(std::move(attrs));
  }

  // Flatten outputs (expanding gl_PerVertex struct members with MemberDecorate BuiltIn)
  struct FlatOutput {
    SpvVar *ov = nullptr;
    int32_t member_idx = -1; // -1: whole var, >=0: struct member index in ov->pointee_type_id
    int32_t builtin = -1;
    int32_t location = -1;
    uint32_t type_id = 0;
    std::string name;
    bool invariant = false; // the Invariant decoration, on the variable or on its block member
  };
  bool has_layer_out = pv_accessed_builtins.count(BI_Layer) > 0 || side.layer_from_loc >= 0;
  bool spv_has_layer_out = pv_accessed_builtins.count(BI_Layer) > 0;
  for (auto *ov : outputs) {
    if (ov->builtin == BI_Layer) {
      has_layer_out = true;
      spv_has_layer_out = true;
      break;
    }
  }
  if (side.layer_from_loc >= 0) {
    if (exec_model != EM_Vertex || spv_has_layer_out || side.emit_geometry_capture || side.emit_vs_discard || side.layer_from_comp >= 4) {
      set_err(err_buf, err_cap, "vs layer entry incompatible with shader outputs or side mode");
      return 2;
    }
  }
  std::vector<FlatOutput> flat_outputs;
  for (auto *ov : outputs) {
    const auto &pt = types[ov->pointee_type_id];
    auto dit = decos.find(ov->pointee_type_id);
    if (pt.kind == SpvType::Struct && dit != decos.end() && !dit->second.member_builtins.empty()) {
      for (uint32_t mi = 0; mi < pt.members.size(); ++mi) {
        auto mbit = dit->second.member_builtins.find(mi);
        if (mbit == dit->second.member_builtins.end()) continue;
        int32_t bi = mbit->second;
        if (bi == BI_Position) {
          const auto vit = decos.find(ov->id);
          const bool invariant = dit->second.member_invariant.count(mi) || (vit != decos.end() && vit->second.invariant);
          flat_outputs.push_back({ov, static_cast<int32_t>(mi), bi, -1, pt.members[mi], "gl_Position", invariant});
        } else if (bi == BI_PointSize) {
          // Metal forbids both [[point_size]] and [[render_target_array_index]] on a vertex function (matches vs_layer in ibuilder-shader);
          // geometry capture (main0_gs) still records gl_PointSize into its flat capture struct.
          if (pv_accessed_builtins.count(BI_PointSize) &&
              (side.emit_geometry_capture || !has_layer_out)) {
            flat_outputs.push_back({ov, static_cast<int32_t>(mi), bi, -1, pt.members[mi], "gl_PointSize"});
          }
        } else if (bi == BI_Layer) {
          if (pv_accessed_builtins.count(BI_Layer)) {
            flat_outputs.push_back({ov, static_cast<int32_t>(mi), bi, -1, pt.members[mi], "gl_Layer"});
          }
        } else if (bi == BI_ClipDistance) {
          // Ryujinx's gl_PerVertex { ...; float gl_ClipDistance[8]; } (Maxwell user clip planes): see `clip_fo` below
          if (pv_accessed_builtins.count(BI_ClipDistance)) {
            flat_outputs.push_back({ov, static_cast<int32_t>(mi), bi, -1, pt.members[mi], "gl_ClipDistance"});
          }
        } else if (pv_accessed_builtins.count(bi)) {
          set_err(err_buf, err_cap, "unsupported accessed gl_PerVertex builtin " + std::to_string(bi));
          return 2;
        }
      }
    } else {
      if (ov->builtin == BI_PointSize && !side.emit_geometry_capture && has_layer_out) continue;
      const auto vit = decos.find(ov->id);
      flat_outputs.push_back({ov, -1, ov->builtin, ov->location, ov->pointee_type_id, ov->name, vit != decos.end() && vit->second.invariant});
    }
  }

  if (exec_model == EM_Vertex && !side.emit_geometry_capture && !side.emit_vs_discard) {
    bool has_pos = false;
    for (const auto &fo : flat_outputs) {
      if (fo.builtin == BI_Position) { has_pos = true; break; }
    }
    if (!has_pos) {
      set_err(err_buf, err_cap, "vertex shader without BuiltIn Position output not supported");
      return 2;
    }
  }

  // Synthetic gl_Layer output for entry_layer (main0_l / main0_lz): reads component `layer_from_comp` of output `layer_from_loc`
  ssize_t synth_layer_src_fo = -1;
  if (side.layer_from_loc >= 0) {
    for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
      const auto &fo = flat_outputs[oi];
      if (fo.builtin < 0 && fo.location == side.layer_from_loc) {
        const auto &ft = types[fo.type_id];
        bool ok_scalar = (side.layer_from_comp == 0) &&
                         ((ft.kind == SpvType::Float && ft.width == 32) || (ft.kind == SpvType::Int && ft.width == 32));
        bool ok_vec = (ft.kind == SpvType::Vector && side.layer_from_comp < ft.count && types.count(ft.elem_id) &&
                       ((types[ft.elem_id].kind == SpvType::Float && types[ft.elem_id].width == 32) ||
                        (types[ft.elem_id].kind == SpvType::Int && types[ft.elem_id].width == 32)));
        if (ok_scalar || ok_vec) {
          synth_layer_src_fo = static_cast<ssize_t>(oi);
          break;
        }
      }
    }
    if (synth_layer_src_fo < 0) {
      set_err(err_buf, err_cap, "vs layer entry: missing or incompatible output at layer_from location");
      return 2;
    }
    flat_outputs.push_back({nullptr, -1, BI_Layer, -1, 0, "gl_Layer"});
  }

  // gl_ClipDistance (a gl_PerVertex member or its own Output variable). The MSL path's vertex function (SPIRV-Cross,
  // enable_clip_distance_user_varying on by default) returns `float gl_ClipDistance [[clip_distance]] [N];` and the same N
  // distances again as `float gl_ClipDistance_K [[user(clipK)]];`, which is how an MSL pixel shader reads gl_ClipDistance.
  // An AIR vertex function can be linked with an MSL pixel shader, so it returns exactly that: the array as
  // air.clip_distance (air.clip_distance_array_size N) in its flat-output slot, then N floats as air.vertex_output
  // user(clipK) after every flat output (before the vs_pad outputs). Geometry capture (main0_gs) stores the distances
  // into words 5.. instead and returns nothing.
  ssize_t clip_fo = -1;
  uint32_t clip_count = 0;
  for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
    if (flat_outputs[oi].builtin != BI_ClipDistance) continue;
    if (clip_fo >= 0) {
      set_err(err_buf, err_cap, "more than one ClipDistance output");
      return 2;
    }
    clip_fo = static_cast<ssize_t>(oi);
  }
  if (clip_fo >= 0) {
    const auto &ct = types[flat_outputs[static_cast<size_t>(clip_fo)].type_id];
    bool f32_elems = ct.kind == SpvType::Array && types.count(ct.elem_id) &&
                     types[ct.elem_id].kind == SpvType::Float && types[ct.elem_id].width == 32;
    if (exec_model != EM_Vertex) {
      set_err(err_buf, err_cap, "ClipDistance output outside a vertex shader");
      return 2;
    }
    if (ct.kind == SpvType::Array && ct.stride_wrapped) {
      set_err(err_buf, err_cap, "unsupported ClipDistance type (strided array)");
      return 2;
    }
    if (!side.emit_geometry_capture) {
      // Metal allows at most 8 clip distances (as many as Maxwell's user clip planes)
      if (!f32_elems || ct.count < 1 || ct.count > 8) {
        set_err(err_buf, err_cap, "unsupported ClipDistance type");
        return 2;
      }
      if (!side.emit_vs_discard) clip_count = ct.count;
    }
  }

  // Compute loop containment state (DMSH_LOOP_SLOT = 28)
  airbc::Type *dm_loop_state_ty = nullptr;
  unsigned loop_arg_idx = UINT32_MAX;
  if (exec_model == EM_GLCompute && side.enable_loop_guard) {
    if (binding_mode == 1 && arg_sets.count(28)) {
      set_err(err_buf, err_cap, "loop guard buffer(28) collides with descriptor set 28");
      return 2;
    }
    dm_loop_state_ty = m.literalStructTy({m.ptrTy(m.intTy(32), 1), m.intTy(32)});
    loop_arg_idx = static_cast<unsigned>(param_tys.size());
    param_tys.push_back(m.ptrTy(dm_loop_state_ty, 1));
    param_attrs.push_back({airbc::Attr::get("nocapture"), airbc::Attr::str("air-buffer-no-alias")});
  }

  // tg_spill: dm_tg (DMSH_TG_SLOT = 30), and the workgroup's place in the dispatch, which says which slice is its own
  constexpr int32_t kTgSpillSlot = 30;
  unsigned tg_arg_idx = UINT32_MAX;
  int32_t tg_wgid_arg_idx = -1, tg_ntg_arg_idx = -1;      // threadgroup_position_in_grid, threadgroups_per_grid
  bool synth_tg_wgid = false, synth_tg_ntg = false;       // ... arguments of their own when the shader does not read the builtin
  if (tg_spilled) {
    const bool taken = arg_sets.count(kTgSpillSlot) ||
                       std::any_of(direct_bufs.begin(), direct_bufs.end(), [&](const SpvVar *v) { return v->binding == kTgSpillSlot; });
    if (binding_mode != 1 || taken) {
      set_err(err_buf, err_cap, "tg_spill: [[buffer(30)]] is not free");
      return 2;
    }
    auto *uint3 = m.vecTy(m.intTy(32), 3);
    auto position = [&](int32_t builtin, int32_t &idx, bool &synth) {
      for (auto *iv : inputs) {
        if (iv->builtin == builtin && types[iv->pointee_type_id].air_ty == uint3) idx = static_cast<int32_t>(input_arg_idx[iv->id]);
      }
      if (idx >= 0) return;
      synth = true;
      idx = static_cast<int32_t>(param_tys.size());
      param_tys.push_back(uint3);
      param_attrs.push_back({});
    };
    position(BI_WorkgroupId, tg_wgid_arg_idx, synth_tg_wgid);
    position(BI_NumWorkgroups, tg_ntg_arg_idx, synth_tg_ntg);
    tg_arg_idx = static_cast<unsigned>(param_tys.size());
    param_tys.push_back(m.ptrTy(m.intTy(8), 1));
    param_attrs.push_back({airbc::Attr::get("nocapture"), airbc::Attr::str("air-buffer-no-alias")});
  }

  // dm_pool_mark_off (FC 218): when specialized to true, skips pool read-tracking bitmap check & atomic OR
  if (any_marked_pool) {
    fc_pool_mark_off = m.addGlobal("_Z16dm_pool_mark_off.MTL_FC_INIT_218_b", m.intTy(8), 2, m.constUndef(m.intTy(8)), 1, airbc::Link_Internal, 1, true);
    fc_pool_mark_off->section = "air.fc_initializer";
    fc_pool_mark_off->externallyInitialized = true;
    fc_names.push_back("dm_pool_mark_off");
    fc_tags.push_back({fc_names.back(), 53 /*MTLDataTypeBool*/, 218, 0 /*optional*/});
    fc_md_nodes.push_back(m.mdNode({
        m.mdValue(fc_pool_mark_off),
        m.mdString("bool"),
        m.mdString(fc_names.back()),
        m.mdValue(m.constInt(m.intTy(32), 218)),
    }));
  }

  // dm_mwa3_fc (FC 220): KK3 subgroup ballot workaround (PS/CS)
  if (active_kk3) {
    fc_mwa3 = m.addGlobal("_Z10dm_mwa3_fc.MTL_FC_INIT_220_b", m.intTy(8), 2, m.constUndef(m.intTy(8)), 1, airbc::Link_Internal, 1, true);
    fc_mwa3->section = "air.fc_initializer";
    fc_mwa3->externallyInitialized = true;
    fc_names.push_back("dm_mwa3_fc");
    fc_tags.push_back({fc_names.back(), 53 /*MTLDataTypeBool*/, 220, 0 /*optional*/});
    fc_md_nodes.push_back(m.mdNode({
        m.mdValue(fc_mwa3),
        m.mdString("bool"),
        m.mdString(fc_names.back()),
        m.mdValue(m.constInt(m.intTy(32), 220)),
    }));
  }

  // An optional function constant of the host's, by the name nvn_mtl.m looks it up by (fn_load, fn_off)
  auto host_fc = [&](const char *name, uint32_t idx, bool is_bool) -> airbc::GlobalVariable * {
    auto *ty = m.intTy(is_bool ? 8 : 32);
    auto *gv = m.addGlobal("_Z" + std::to_string(std::strlen(name)) + name + ".MTL_FC_INIT_" + std::to_string(idx) + (is_bool ? "_b" : "_j"),
                           ty, 2, m.constUndef(ty), is_bool ? 1 : 4, airbc::Link_Internal, 1, true);
    gv->section = "air.fc_initializer";
    gv->externallyInitialized = true;
    fc_names.push_back(name);
    fc_tags.push_back({fc_names.back(), static_cast<uint8_t>(is_bool ? 53 /*MTLDataTypeBool*/ : 33 /*MTLDataTypeUInt*/),
                       static_cast<uint16_t>(idx), 0 /*optional*/});
    fc_md_nodes.push_back(m.mdNode({
        m.mdValue(gv),
        m.mdString(is_bool ? "bool" : "uint"),
        m.mdString(fc_names.back()),
        m.mdValue(m.constInt(m.intTy(32), idx)),
    }));
    return gv;
  };
  auto *fc_sparse_off = parsed.calls_sparse_storage ? host_fc("dm_sparse_off", 219, /*is_bool=*/true) : nullptr;
  auto *fc_sb_fits = parsed.sb_length_tests.empty() ? nullptr : host_fc("dm_sb_fits", 223, /*is_bool=*/true);

  // blend_zero (dm_blend [[buffer(28)]] + FC 217, 221) on Fragment shaders with float4 color outputs
  airbc::Type *dm_blend_ty = nullptr;
  unsigned blend_arg_idx = UINT32_MAX;
  airbc::GlobalVariable *fc_blend_zero = nullptr, *fc_blend_round = nullptr;
  bool blend_zero_active = false;
  if (enable_blend_zero && exec_model == EM_Fragment) {
    for (const auto &fo : flat_outputs) {
      const auto &ft = types[fo.type_id];
      if (fo.builtin < 0 && ft.kind == SpvType::Vector && ft.count == 4 &&
          types.count(ft.elem_id) && types[ft.elem_id].kind == SpvType::Float && types[ft.elem_id].width == 32) {
        blend_zero_active = true;
        break;
      }
    }
    if (blend_zero_active) {
      dm_blend_ty = m.structTy("struct.dm_blend_state");
      m.setBody(dm_blend_ty, {m.intTy(32), m.intTy(32)}, /*packed=*/false);
      blend_arg_idx = static_cast<unsigned>(param_tys.size());
      param_tys.push_back(m.ptrTy(dm_blend_ty, 2));
      param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::get("align", 4), airbc::Attr::str("air-buffer-no-alias")});
      fc_blend_zero = host_fc("dm_bz_fc", 217, /*is_bool=*/false);
      fc_blend_round = host_fc("dm_rop_fc", 221, /*is_bool=*/false);
    }
  }

  // Side-library (main0_a / main0_l / main0_u / main0_f) state
  struct ColorOutInfo {
    size_t fo_idx = 0;
    uint32_t color = 0;
    uint32_t width = 4; // 1..4
    int kind = 0;       // 0=float, 1=uint, 2=int
  };
  std::vector<ColorOutInfo> color_outs;
  std::unordered_map<size_t, size_t> fo_to_color_idx;
  std::unordered_map<uint32_t, size_t> fo_color_to_j;
  std::vector<size_t> fetch_j_to_fo;
  if (side.mode != SideMode::None) {
    if (exec_model != EM_Fragment) {
      set_err(err_buf, err_cap, "side library only supported for fragment shaders");
      return 2;
    }
    for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
      const auto &fo = flat_outputs[oi];
      if (fo.builtin >= 0) continue;
      if (fo.location < 0 || fo.location > 7) {
        set_err(err_buf, err_cap, "side library color location out of 0..7");
        return 2;
      }
      const auto &ft = types[fo.type_id];
      const SpvType *et = (ft.kind == SpvType::Vector && types.count(ft.elem_id)) ? &types[ft.elem_id] : &ft;
      uint32_t w = (ft.kind == SpvType::Vector) ? ft.count : 1;
      int k = -1;
      if (et->kind == SpvType::Float && et->width == 32) k = 0;
      else if (et->kind == SpvType::Int && et->width == 32) k = et->is_signed ? 2 : 1;
      if (k < 0 || w < 1 || w > 4) {
        set_err(err_buf, err_cap, "side library unsupported color output type");
        return 2;
      }
      fo_to_color_idx[oi] = color_outs.size();
      color_outs.push_back({oi, static_cast<uint32_t>(fo.location), w, k});
    }
  }

  FcPredMgr fc_mgr{m, fc_tags, fc_names, fc_md_nodes, {}, {}, {}};
  airbc::Type *dm_alpha_ty = nullptr;
  unsigned alpha_arg_idx = UINT32_MAX;
  airbc::GlobalVariable *fc_dm_at = nullptr;
  std::pair<airbc::GlobalVariable *, std::string> pred_dm_at{};

  airbc::Type *dm_logic_ty = nullptr;
  unsigned logic_arg_idx = UINT32_MAX;
  airbc::GlobalVariable *fc_dm_lo = nullptr;
  std::pair<airbc::GlobalVariable *, std::string> pred_dm_lo{};
  airbc::GlobalVariable *fc_dm_du = nullptr;
  std::pair<airbc::GlobalVariable *, std::string> pred_dm_du{};
  airbc::GlobalVariable *fc_dm_wd = nullptr;
  std::pair<airbc::GlobalVariable *, std::string> pred_dm_wd{};

  struct TypedOutFcs {
    uint32_t color = 0;
    airbc::GlobalVariable *fc_ui = nullptr;
    airbc::GlobalVariable *fc_si = nullptr;
    airbc::GlobalVariable *fc_lfb = nullptr;
    std::pair<airbc::GlobalVariable *, std::string> pred_uf{};
    std::pair<airbc::GlobalVariable *, std::string> pred_ui{};
    std::pair<airbc::GlobalVariable *, std::string> pred_si{};
    std::pair<airbc::GlobalVariable *, std::string> pred_lfb_uf{};
    std::pair<airbc::GlobalVariable *, std::string> pred_lfb_ui{};
    unsigned fb_f_arg_idx = UINT32_MAX;
    unsigned fb_u_arg_idx = UINT32_MAX;
  };
  std::vector<TypedOutFcs> typed_fcs;
  std::unordered_map<uint32_t, size_t> color_to_typed_idx;

  // Fetch (main0_f) FCs and params
  std::vector<airbc::GlobalVariable *> fx_fcs;
  std::vector<airbc::GlobalVariable *> fb_fcs(8, nullptr);
  std::vector<std::pair<airbc::GlobalVariable *, std::string>> pred_fbs(8);
  std::vector<unsigned> fb_arg_idxs(8, UINT32_MAX);
  std::vector<std::vector<airbc::GlobalVariable *>> om_fcs;
  std::vector<std::vector<std::pair<airbc::GlobalVariable *, std::string>>> pred_oms;

  auto add_alpha_param = [&](bool has_fc, const std::pair<airbc::GlobalVariable *, std::string> &pred) {
    dm_alpha_ty = m.structTy("struct.dm_alpha_state");
    m.setBody(dm_alpha_ty, {m.intTy(32), m.floatTy()}, /*packed=*/false);
    alpha_arg_idx = static_cast<unsigned>(param_tys.size());
    param_tys.push_back(m.ptrTy(dm_alpha_ty, 2));
    param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::get("align", 4), airbc::Attr::str("air-buffer-no-alias")});
    (void)has_fc; (void)pred;
  };
  auto add_logic_param = [&]() {
    dm_logic_ty = m.structTy("struct.dm_logic_state");
    m.setBody(dm_logic_ty, {m.intTy(32), m.arrayTy(m.intTy(32), 3), m.arrayTy(m.vecTy(m.intTy(32), 4), 8)}, /*packed=*/false);
    logic_arg_idx = static_cast<unsigned>(param_tys.size());
    param_tys.push_back(m.ptrTy(dm_logic_ty, 2));
    param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::get("align", 16), airbc::Attr::str("air-buffer-no-alias")});
  };

  if (side.mode == SideMode::Alpha) {
    bool has_c0 = false;
    for (const auto &co : color_outs) {
      if (co.color == 0 && co.width == 4) { has_c0 = true; break; }
    }
    if (!has_c0) { set_err(err_buf, err_cap, "main0_a requires float4/uint4 color 0"); return 2; }
    add_alpha_param(false, {});
  } else if (side.mode == SideMode::Logic) {
    if (color_outs.empty()) { set_err(err_buf, err_cap, "main0_l requires color outputs"); return 2; }
    for (const auto &co : color_outs) {
      if (co.kind == 2) { set_err(err_buf, err_cap, "main0_l does not support signed int color output"); return 2; }
    }
    for (const auto &co : color_outs) {
      if (color_to_typed_idx.count(co.color)) continue;
      color_to_typed_idx[co.color] = typed_fcs.size();
      TypedOutFcs tf;
      tf.color = co.color;
      tf.fc_lfb = fc_mgr.add_fc("dm_lfb" + std::to_string(co.color), 200 + co.color, true);
      auto pred = fc_mgr.add_pred("dm_lfb" + std::to_string(co.color));
      if (co.kind == 1) {
        tf.pred_lfb_ui = pred;
        tf.fb_u_arg_idx = static_cast<unsigned>(param_tys.size());
        param_tys.push_back(m.vecTy(m.intTy(32), 4));
      } else {
        tf.pred_lfb_uf = pred;
        tf.fb_f_arg_idx = static_cast<unsigned>(param_tys.size());
        param_tys.push_back(m.vecTy(m.floatTy(), 4));
      }
      param_attrs.push_back({});
      typed_fcs.push_back(tf);
    }
    add_logic_param();
  } else if (side.mode == SideMode::Typed) {
    bool has_frag_depth = false;
    for (const auto &fo : flat_outputs) {
      if (fo.builtin == BI_FragDepth) { has_frag_depth = true; break; }
    }
    if (color_outs.empty() && !(side.u_depth && has_frag_depth)) {
      set_err(err_buf, err_cap, "main0_u requires color outputs or FragDepth");
      return 2;
    }
    if (side.u_alpha) {
      bool has_c0 = false;
      for (const auto &co : color_outs) {
        if (co.color == 0 && co.width == 4) { has_c0 = true; break; }
      }
      if (!has_c0) { set_err(err_buf, err_cap, "main0_u with alpha test requires 4-component color 0"); return 2; }
    }
    if (side.u_dual) {
      fc_dm_du = fc_mgr.add_fc("dm_du", 234, true);
      pred_dm_du = fc_mgr.add_pred("dm_du");
    }
    if (side.u_depth) {
      fc_dm_wd = fc_mgr.add_fc("dm_wd", 235, true);
      pred_dm_wd = fc_mgr.add_pred("dm_wd");
    }
    if (side.u_alpha) {
      fc_dm_at = fc_mgr.add_fc("dm_at", 232, true);
      pred_dm_at = fc_mgr.add_pred("dm_at");
    }
    if (side.u_logic) {
      fc_dm_lo = fc_mgr.add_fc("dm_lo", 233, true);
      pred_dm_lo = fc_mgr.add_pred("dm_lo");
    }
    for (const auto &co : color_outs) {
      if (color_to_typed_idx.count(co.color)) continue;
      color_to_typed_idx[co.color] = typed_fcs.size();
      TypedOutFcs tf;
      tf.color = co.color;
      tf.fc_ui = fc_mgr.add_fc("dm_ui" + std::to_string(co.color), 208 + co.color, true);
      tf.fc_si = fc_mgr.add_fc("dm_si" + std::to_string(co.color), 224 + co.color, true);
      tf.pred_uf = fc_mgr.add_pred("dm_uf" + std::to_string(co.color));
      tf.pred_ui = fc_mgr.add_pred("dm_ui" + std::to_string(co.color));
      tf.pred_si = fc_mgr.add_pred("dm_si" + std::to_string(co.color));
      if (side.u_logic) {
        tf.fc_lfb = fc_mgr.add_fc("dm_lfb" + std::to_string(co.color), 200 + co.color, true);
        tf.pred_lfb_uf = fc_mgr.add_pred("dm_lfb" + std::to_string(co.color) + "_dm_uf" + std::to_string(co.color));
        tf.pred_lfb_ui = fc_mgr.add_pred("dm_lfb" + std::to_string(co.color) + "_dm_ui" + std::to_string(co.color));
        tf.fb_f_arg_idx = static_cast<unsigned>(param_tys.size());
        param_tys.push_back(m.vecTy(m.floatTy(), 4));
        param_attrs.push_back({});
        tf.fb_u_arg_idx = static_cast<unsigned>(param_tys.size());
        param_tys.push_back(m.vecTy(m.intTy(32), 4));
        param_attrs.push_back({});
      }
      typed_fcs.push_back(tf);
    }
    if (side.u_alpha) add_alpha_param(true, pred_dm_at);
    if (side.u_logic) add_logic_param();
  } else if (side.mode == SideMode::Fetch) {
    // up to 8 outputs, as many as the tile colours: the MSL path's limit since nxnative 2b67b381 (finish/fetch.rs `NFB`); the
    // emission below is written for 8 (`FB_0..7`, `OM_j_0..7`), only this check still said 4, and every G-buffer pass with 5..8
    // targets fell back to the `.metal` (4 345 of Kirby's 5 940 `_bf`)
    if (color_outs.size() != flat_outputs.size() || color_outs.empty() || color_outs.size() > 8 ||
        side.fo_count != color_outs.size() || side.fetch_call_count > 32 || !side.fo_colors) {
      set_err(err_buf, err_cap, "main0_f requires 1..8 plain color outputs and <=32 fetch calls");
      return 2;
    }
    fetch_j_to_fo.resize(side.fo_count);
    for (size_t j = 0; j < side.fo_count; ++j) {
      uint32_t col = side.fo_colors[j];
      if (fo_color_to_j.count(col)) {
        set_err(err_buf, err_cap, "main0_f duplicate fo_colors entry");
        return 2;
      }
      bool found = false;
      for (const auto &co : color_outs) {
        if (co.color == col) {
          fo_color_to_j[col] = j;
          fetch_j_to_fo[j] = co.fo_idx;
          found = true;
          break;
        }
      }
      if (!found) {
        set_err(err_buf, err_cap, "main0_f fo_colors mismatch with shader color outputs");
        return 2;
      }
    }
    for (size_t i = 0; i < side.fetch_call_count; ++i) {
      fx_fcs.push_back(fc_mgr.add_fc("FX_" + std::to_string(i), static_cast<uint32_t>(i), false));
    }
    for (uint32_t k = 0; k < 8; ++k) {
      fb_fcs[k] = fc_mgr.add_fc("FB_" + std::to_string(k), 32 + k, true);
      pred_fbs[k] = fc_mgr.add_pred("FB_" + std::to_string(k));
      fb_arg_idxs[k] = static_cast<unsigned>(param_tys.size());
      param_tys.push_back(m.vecTy(m.floatTy(), 4));
      param_attrs.push_back({});
    }
    om_fcs.resize(color_outs.size());
    pred_oms.resize(color_outs.size());
    for (size_t j = 0; j < color_outs.size(); ++j) {
      om_fcs[j].resize(8);
      pred_oms[j].resize(8);
      for (uint32_t q = 0; q < 8; ++q) {
        std::string nm = "OM_" + std::to_string(j) + "_" + std::to_string(q);
        om_fcs[j][q] = fc_mgr.add_fc(nm, 64 + 8 * static_cast<uint32_t>(j) + q, true);
        pred_oms[j][q] = fc_mgr.add_pred(nm);
      }
    }
  }

  // Extra padded vertex outputs (vs_pad)
  std::vector<uint32_t> extra_pad_locs;
  if (exec_model == EM_Vertex && vs_pad_locs && vs_pad_count > 0) {
    std::set<int32_t> have_locs;
    for (const auto &fo : flat_outputs) {
      if (fo.builtin < 0) have_locs.insert(fo.location);
    }
    for (size_t pi = 0; pi < vs_pad_count; ++pi) {
      int32_t loc = static_cast<int32_t>(vs_pad_locs[pi]);
      if (!have_locs.count(loc)) {
        have_locs.insert(loc);
        extra_pad_locs.push_back(vs_pad_locs[pi]);
      }
    }
  }

  auto flat_out_air_ty = [&](const FlatOutput &fo) -> airbc::Type * {
    if (fo.builtin == BI_SampleMask || (fo.ov == nullptr && fo.builtin == BI_Layer)) return m.intTy(32);
    return types[fo.type_id].air_ty;
  };
  for (const auto &fo : flat_outputs) {
    if (exec_model == EM_Fragment && (fo.builtin == BI_FragDepth || fo.builtin == BI_SampleMask)) {
      has_own_side_effects = true;
    }
  }

  // Geometry capture (main0_gs) setup
  struct GsOutMap {
    size_t fo_idx = 0;
    uint32_t word_base = 0;
    uint32_t count = 0;
    bool is_float = false;
    bool is_array = false;
  };
  std::vector<GsOutMap> gs_out_maps;
  airbc::Type *dm_gs_ty = nullptr;
  unsigned gs_arg_idx = UINT32_MAX;
  unsigned gs_vid_arg_idx = UINT32_MAX;
  unsigned gs_iid_arg_idx = UINT32_MAX;
  bool gs_synth_vid = false;
  bool gs_synth_iid = false;
  if (side.emit_geometry_capture) {
    if (exec_model != EM_Vertex) {
      set_err(err_buf, err_cap, "geometry capture only supported for vertex shaders");
      return 2;
    }
    if (binding_mode == 1 && arg_sets.count(13)) {
      set_err(err_buf, err_cap, "geometry capture buffer(13) collides with descriptor set 13");
      return 2;
    }
    if (binding_mode == 0) {
      for (auto *rv : resources) {
        if (rv->binding == 13) {
          set_err(err_buf, err_cap, "geometry capture buffer(13) collides with direct binding 13");
          return 2;
        }
      }
    }
    for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
      const auto &fo = flat_outputs[oi];
      const auto &ft = types[fo.type_id];
      if (fo.builtin == BI_Position) {
        if (ft.kind != SpvType::Vector || ft.count != 4) {
          set_err(err_buf, err_cap, "geometry capture: unsupported gl_Position type");
          return 2;
        }
        gs_out_maps.push_back({oi, 0, 4, true, false});
      } else if (fo.builtin == BI_PointSize) {
        if (ft.kind != SpvType::Float || ft.width != 32) {
          set_err(err_buf, err_cap, "geometry capture: unsupported gl_PointSize type");
          return 2;
        }
        gs_out_maps.push_back({oi, 4, 1, true, false});
      } else if (fo.builtin == BI_Layer) {
        if (ft.kind != SpvType::Int || ft.width != 32) {
          set_err(err_buf, err_cap, "geometry capture: unsupported gl_Layer type");
          return 2;
        }
        gs_out_maps.push_back({oi, 13, 1, false, false});
      } else if (fo.builtin == BI_ViewportIndex) {
        if (ft.kind != SpvType::Int || ft.width != 32) {
          set_err(err_buf, err_cap, "geometry capture: unsupported gl_ViewportIndex type");
          return 2;
        }
        gs_out_maps.push_back({oi, 14, 1, false, false});
      } else if (fo.builtin == BI_ClipDistance) {
        if (ft.kind == SpvType::Float && ft.width == 32) {
          gs_out_maps.push_back({oi, 5, 1, true, false});
        } else if ((ft.kind == SpvType::Array || ft.kind == SpvType::Vector) && ft.count <= 8 &&
                   types.count(ft.elem_id) && types[ft.elem_id].kind == SpvType::Float && types[ft.elem_id].width == 32) {
          gs_out_maps.push_back({oi, 5, ft.count, true, ft.kind == SpvType::Array});
        } else {
          set_err(err_buf, err_cap, "geometry capture: unsupported ClipDistance type");
          return 2;
        }
      } else if (fo.builtin < 0) {
        if (fo.location < 0 || fo.location >= 32) {
          set_err(err_buf, err_cap, "geometry capture: attribute outside Maxwell map");
          return 2;
        }
        const SpvType *et = (ft.kind == SpvType::Vector && types.count(ft.elem_id)) ? &types[ft.elem_id] : &ft;
        uint32_t w = (ft.kind == SpvType::Vector) ? ft.count : 1;
        bool is_f = (et->kind == SpvType::Float && et->width == 32);
        bool is_i = (et->kind == SpvType::Int && et->width == 32);
        if ((!is_f && !is_i) || w < 1 || w > 4) {
          set_err(err_buf, err_cap, "geometry capture: unsupported user output type");
          return 2;
        }
        gs_out_maps.push_back({oi, static_cast<uint32_t>(16 + fo.location * 4), w, is_f, false});
      } else {
        set_err(err_buf, err_cap, "geometry capture: unsupported output builtin " + std::to_string(fo.builtin));
        return 2;
      }
    }
    for (auto *iv : inputs) {
      if (iv->builtin == BI_VertexIndex) gs_vid_arg_idx = input_arg_idx[iv->id];
      else if (iv->builtin == BI_InstanceIndex) gs_iid_arg_idx = input_arg_idx[iv->id];
    }
    if (gs_vid_arg_idx == UINT32_MAX) {
      gs_synth_vid = true;
      gs_vid_arg_idx = static_cast<unsigned>(param_tys.size());
      param_tys.push_back(m.intTy(32));
      param_attrs.push_back({});
    }
    if (gs_iid_arg_idx == UINT32_MAX) {
      gs_synth_iid = true;
      gs_iid_arg_idx = static_cast<unsigned>(param_tys.size());
      param_tys.push_back(m.intTy(32));
      param_attrs.push_back({});
    }
    dm_gs_ty = m.structTy("struct.dm_geometry_capture");
    m.setBody(dm_gs_ty, {
        m.ptrTy(m.intTy(32), 1),
        m.vecTy(m.intTy(32), 4),
        m.intTy(32),
        m.arrayTy(m.intTy(16), 144),
        m.arrayTy(m.intTy(8), 12),
    }, /*packed=*/false);
    gs_arg_idx = static_cast<unsigned>(param_tys.size());
    param_tys.push_back(m.ptrTy(dm_gs_ty, 2));
    param_attrs.push_back({airbc::Attr::get("readonly"), airbc::Attr::get("nocapture"), airbc::Attr::get("align", 16), airbc::Attr::str("air-buffer-no-alias")});
    has_own_side_effects = true;
  }

  // Return type
  airbc::Type *ret_ty = m.voidTy();
  bool scalar_ret = (side.mode != SideMode::Typed && side.mode != SideMode::Fetch &&
                     !side.emit_geometry_capture && exec_model == EM_Fragment && flat_outputs.size() == 1);
  if (side.emit_geometry_capture || side.emit_vs_discard) {
    ret_ty = m.voidTy();
  } else if (side.mode == SideMode::Typed) {
    std::vector<airbc::Type *> out_tys;
    for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
      if (!fo_to_color_idx.count(oi)) {
        out_tys.push_back(flat_out_air_ty(flat_outputs[oi]));
        continue;
      }
      const auto &co = color_outs[fo_to_color_idx[oi]];
      auto vec_or_scalar = [&](airbc::Type *elem) -> airbc::Type * {
        return (co.width > 1) ? m.vecTy(elem, co.width) : elem;
      };
      out_tys.push_back(vec_or_scalar(m.floatTy()));
      out_tys.push_back(vec_or_scalar(m.intTy(32)));
      out_tys.push_back(vec_or_scalar(m.intTy(32)));
      if (side.u_dual && co.color == 1) {
        out_tys.push_back(vec_or_scalar(m.floatTy()));
      }
    }
    ret_ty = m.literalStructTy(std::move(out_tys), /*packed=*/true);
  } else if (side.mode == SideMode::Fetch) {
    std::vector<airbc::Type *> out_tys;
    for (size_t j = 0; j < side.fo_count; ++j) {
      auto *ft = flat_out_air_ty(flat_outputs[fetch_j_to_fo[j]]);
      for (uint32_t q = 0; q < 8; ++q) out_tys.push_back(ft);
    }
    ret_ty = m.literalStructTy(std::move(out_tys), /*packed=*/true);
  } else if (exec_model != EM_GLCompute && (!flat_outputs.empty() || !extra_pad_locs.empty())) {
    if (scalar_ret) {
      ret_ty = flat_out_air_ty(flat_outputs[0]);
    } else {
      std::vector<airbc::Type *> out_tys;
      for (const auto &fo : flat_outputs) out_tys.push_back(flat_out_air_ty(fo));
      for (uint32_t k = 0; k < clip_count; ++k) out_tys.push_back(m.floatTy()); // gl_ClipDistance_K [[user(clipK)]]
      for (size_t pi = 0; pi < extra_pad_locs.size(); ++pi) out_tys.push_back(m.vecTy(m.floatTy(), 4));
      ret_ty = m.literalStructTy(std::move(out_tys), /*packed=*/true);
    }
  }

  auto *fn = m.addFunction(fn_name, m.fnTy(ret_ty, param_tys));
  uint64_t wg_sz = uint64_t(spv_local_size[0]) * uint64_t(spv_local_size[1]) * uint64_t(spv_local_size[2]);
  bool emit_max_wg_size = (exec_model == EM_GLCompute && wg_sz > 384 && wg_sz <= 1024);
  {
    // Match `xcrun metal -O1`: shader entry points are `convergent nounwind` and NOT `willreturn`.
    // Marking an entry `willreturn` makes KK9's side-effect-free self-loop (`kk9_dead: br label %kk9_dead`)
    // LLVM UB; Metal 4's unspecialized 4x MSAA specialization backend then drops the KK9 guard and hangs the GPU.
    std::vector<airbc::Attr> fn_attrs = {
        airbc::Attr::get("convergent"),
        airbc::Attr::get("nounwind"),
        airbc::Attr::str("no-builtins"),
    };
    if (emit_max_wg_size) {
      fn_attrs.push_back(airbc::Attr::str("max-work-group-size", std::to_string(wg_sz)));
    }
    fn->attrs = m.attrList(fn_attrs, {}, param_attrs);
  }

  // Module metadata
  auto *i32 = m.intTy(32);
  auto *sdk_arr = m.constAggregate(m.arrayTy(i32, 2), {m.constInt(i32, 18), m.constInt(i32, 0)});
  m.addNamedMD("llvm.module.flags", {
      m.mdNode({m.mdValue(m.constInt(i32, 2)), m.mdString("SDK Version"), m.mdValue(sdk_arr)}),
      m.mdNode({m.mdValue(m.constInt(i32, 1)), m.mdString("wchar_size"), m.mdValue(m.constInt(i32, 4))}),
      m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("frame-pointer"), m.mdValue(m.constInt(i32, 2))}),
      m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_device_buffers"), m.mdValue(m.constInt(i32, 31))}),
      m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_constant_buffers"), m.mdValue(m.constInt(i32, 31))}),
      m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_threadgroup_buffers"), m.mdValue(m.constInt(i32, 31))}),
      m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_textures"), m.mdValue(m.constInt(i32, 128))}),
      m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_read_write_textures"), m.mdValue(m.constInt(i32, 8))}),
      m.mdNode({m.mdValue(m.constInt(i32, 7)), m.mdString("air.max_samplers"), m.mdValue(m.constInt(i32, 16))}),
  });
  m.addNamedMD("air.compile_options", {
      m.mdNode({m.mdString("air.compile.denorms_disable")}),
      m.mdNode({m.mdString("air.compile.fast_math_disable")}),
      m.mdNode({m.mdString("air.compile.framebuffer_fetch_enable")}),
  });
  m.addNamedMD("llvm.ident", {m.mdNode({m.mdString("ibuilder-air 0.2")})});
  m.addNamedMD("air.version", {m.mdNode({m.mdValue(m.constInt(i32, air_v.major)), m.mdValue(m.constInt(i32, air_v.minor)), m.mdValue(m.constInt(i32, 0))})});
  m.addNamedMD("air.language_version", {m.mdNode({m.mdString("Metal"), m.mdValue(m.constInt(i32, lang_v.major)), m.mdValue(m.constInt(i32, lang_v.minor)), m.mdValue(m.constInt(i32, 0))})});
  m.addNamedMD("air.source_file_name", {m.mdNode({m.mdString(m.sourceFileName)})});
  if (!fc_md_nodes.empty()) m.addNamedMD("air.function_constants", fc_md_nodes);

  // Stage metadata
  std::vector<airbc::Metadata *> out_mds, in_mds;
  std::vector<mtlb::VertexAttribute> vattrs;
  std::deque<std::string> vattr_names;
  auto make_fc_pred_md = [&](const std::pair<airbc::GlobalVariable *, std::string> &pred) -> airbc::Metadata * {
    return m.mdNode({m.mdValue(pred.first), m.mdString("bool"), m.mdString(pred.second)});
  };
  if (!side.emit_geometry_capture && !side.emit_vs_discard) {
    if (side.mode == SideMode::Fetch) {
      // Emit color outputs in `j = 0..side.fo_count` order to match `ret_ty` and `OpReturn` struct packing.
      for (size_t j = 0; j < side.fo_count; ++j) {
        const auto &fo = flat_outputs[fetch_j_to_fo[j]];
        std::string tname = msl_type_name(types, fo.type_id);
        for (uint32_t q = 0; q < 8; ++q) {
          out_mds.push_back(m.mdNode({m.mdString("air.function_constant"), make_fc_pred_md(pred_oms[j][q]), m.mdString("air.render_target"), m.mdValue(m.constInt(i32, q)), m.mdValue(m.constInt(i32, 0)), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(fo.name + "_at" + std::to_string(q))}));
        }
      }
      for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
        const auto &fo = flat_outputs[oi];
        if (fo.builtin == BI_FragDepth) {
          out_mds.push_back(m.mdNode({m.mdString("air.depth"), m.mdString("air.depth_qualifier"), m.mdString("air.any"), m.mdString("air.arg_type_name"), m.mdString("float"), m.mdString("air.arg_name"), m.mdString(fo.name)}));
        } else if (fo.builtin == BI_SampleMask) {
          out_mds.push_back(m.mdNode({m.mdString("air.sample_mask"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(fo.name)}));
        }
      }
    } else {
    for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
      const auto &fo = flat_outputs[oi];
      std::string tname = (fo.type_id != 0) ? msl_type_name(types, fo.type_id) : "uint";
      if (exec_model == EM_Vertex && fo.builtin == BI_Position) {
        // `[[position, invariant]]` of the `.metal`: the mark keeps two shaders that compute one position in the same way at the same depth (a depth pass, then an
        // equal test), and a `.metallib` with a `.metal` neighbour
        std::vector<airbc::Metadata *> md = {m.mdString("air.position")};
        if (fo.invariant) md.push_back(m.mdString("air.invariant"));
        md.insert(md.end(), {m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(fo.name)});
        out_mds.push_back(m.mdNode(md));
      } else if (exec_model == EM_Vertex && fo.builtin == BI_PointSize) {
        out_mds.push_back(m.mdNode({m.mdString("air.point_size"), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(fo.name)}));
      } else if (exec_model == EM_Vertex && fo.builtin == BI_Layer) {
        out_mds.push_back(m.mdNode({m.mdString("air.render_target_array_index"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(fo.name)}));
      } else if (exec_model == EM_Vertex && fo.builtin == BI_ClipDistance && clip_count > 0) {
        // what metalfe writes for `float gl_ClipDistance [[clip_distance]] [N]`
        out_mds.push_back(m.mdNode({m.mdString("air.clip_distance"), m.mdString("air.clip_distance_array_size"), m.mdValue(m.constInt(i32, clip_count)), m.mdString("air.arg_type_name"), m.mdString("float"), m.mdString("air.arg_name"), m.mdString("gl_ClipDistance")}));
      } else if (exec_model == EM_Vertex && fo.builtin < 0) {
        std::string loc = (side.use_opname_for_user_attr && !fo.name.empty())
                              ? ("user(" + fo.name + ")")
                              : ("user(locn" + std::to_string(std::max(0, fo.location)) + ")");
        out_mds.push_back(m.mdNode({m.mdString("air.vertex_output"), m.mdString(loc), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(fo.name)}));
      } else if (exec_model == EM_Fragment && fo.builtin == BI_FragDepth) {
        if (side.mode == SideMode::Typed && side.u_depth && pred_dm_wd.first) {
          out_mds.push_back(m.mdNode({m.mdString("air.function_constant"), make_fc_pred_md(pred_dm_wd), m.mdString("air.depth"), m.mdString("air.depth_qualifier"), m.mdString("air.any"), m.mdString("air.arg_type_name"), m.mdString("float"), m.mdString("air.arg_name"), m.mdString(fo.name)}));
        } else {
          out_mds.push_back(m.mdNode({m.mdString("air.depth"), m.mdString("air.depth_qualifier"), m.mdString("air.any"), m.mdString("air.arg_type_name"), m.mdString("float"), m.mdString("air.arg_name"), m.mdString(fo.name)}));
        }
      } else if (exec_model == EM_Fragment && fo.builtin == BI_SampleMask) {
        out_mds.push_back(m.mdNode({m.mdString("air.sample_mask"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(fo.name)}));
      } else if (exec_model == EM_Fragment && fo.builtin < 0) {
        int32_t col_idx = std::max(0, fo.location);
        // dual-source blending: `Location N, Index 1` is [[color(N), index(1)]]; it was written as index 0, a second
        // (N, 0) render target that Metal refused ("duplicated indices pair"). Only 0 and 1 exist.
        const uint32_t blend_idx = fo.ov ? fo.ov->index : 0;
        if (blend_idx > 1) {
          set_err(err_buf, err_cap, "fragment output Index > 1");
          return 3;
        }
        if (blend_idx != 0 && side.mode != SideMode::None) {
          set_err(err_buf, err_cap, "dual-source (Index 1) output in a side library");
          return 2;
        }
        if (side.mode == SideMode::Typed && fo_to_color_idx.count(oi)) {
          const auto &co = color_outs[fo_to_color_idx[oi]];
          const auto &tf = typed_fcs[color_to_typed_idx[co.color]];
          std::string wsfx = (co.width > 1) ? std::to_string(co.width) : "";
          out_mds.push_back(m.mdNode({m.mdString("air.function_constant"), make_fc_pred_md(tf.pred_uf), m.mdString("air.render_target"), m.mdValue(m.constInt(i32, col_idx)), m.mdValue(m.constInt(i32, 0)), m.mdString("air.arg_type_name"), m.mdString("float" + wsfx), m.mdString("air.arg_name"), m.mdString(fo.name)}));
          out_mds.push_back(m.mdNode({m.mdString("air.function_constant"), make_fc_pred_md(tf.pred_ui), m.mdString("air.render_target"), m.mdValue(m.constInt(i32, col_idx)), m.mdValue(m.constInt(i32, 0)), m.mdString("air.arg_type_name"), m.mdString("uint" + wsfx), m.mdString("air.arg_name"), m.mdString(fo.name + "_ui")}));
          out_mds.push_back(m.mdNode({m.mdString("air.function_constant"), make_fc_pred_md(tf.pred_si), m.mdString("air.render_target"), m.mdValue(m.constInt(i32, col_idx)), m.mdValue(m.constInt(i32, 0)), m.mdString("air.arg_type_name"), m.mdString("int" + wsfx), m.mdString("air.arg_name"), m.mdString(fo.name + "_si")}));
          if (side.u_dual && co.color == 1) {
            out_mds.push_back(m.mdNode({m.mdString("air.function_constant"), make_fc_pred_md(pred_dm_du), m.mdString("air.render_target"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("float" + wsfx), m.mdString("air.arg_name"), m.mdString(fo.name + "_du")}));
          }
        } else {
          out_mds.push_back(m.mdNode({m.mdString("air.render_target"), m.mdValue(m.constInt(i32, col_idx)), m.mdValue(m.constInt(i32, static_cast<int32_t>(blend_idx))), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(fo.name)}));
        }
      } else {
        set_err(err_buf, err_cap, "unsupported output builtin " + std::to_string(fo.builtin));
        return 2;
      }
    }
    }
    for (uint32_t k = 0; k < clip_count; ++k) {
      std::string ks = std::to_string(k);
      out_mds.push_back(m.mdNode({m.mdString("air.vertex_output"), m.mdString("user(clip" + ks + ")"), m.mdString("air.arg_type_name"), m.mdString("float"), m.mdString("air.arg_name"), m.mdString("gl_ClipDistance_" + ks)}));
    }
    for (uint32_t loc : extra_pad_locs) {
      std::string lstr = "user(locn" + std::to_string(loc) + ")";
      std::string pname = "pad_locn" + std::to_string(loc);
      out_mds.push_back(m.mdNode({m.mdString("air.vertex_output"), m.mdString(lstr), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"), m.mdString(pname)}));
    }
  }
  for (auto *iv : inputs) {
    unsigned ai = input_arg_idx[iv->id];
    std::string tname = msl_type_name(types, iv->pointee_type_id);
    if (exec_model != EM_Vertex && (iv->builtin == BI_SubgroupSize || iv->builtin == BI_SubgroupLocalInvocationId)) {
      const char *bi = (iv->builtin == BI_SubgroupSize) ? "air.threads_per_simdgroup" : "air.thread_index_in_simdgroup";
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString(bi), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(iv->name)}));
    } else if (exec_model == EM_Vertex) {
      if (iv->builtin == BI_VertexIndex) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.vertex_id"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_InstanceIndex) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.instance_id"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_BaseInstance) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.base_instance"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_BaseVertex) {
        // [[base_vertex]]: as in Vulkan, Metal's vertex_id already includes it
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.base_vertex"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin < 0) {
        uint16_t loc = static_cast<uint16_t>(std::max(0, iv->location));
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.vertex_input"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, loc)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(iv->name)}));
        vattr_names.push_back(iv->name);
        vattrs.push_back({vattr_names.back(), loc, true, mtl_data_type(types, iv->pointee_type_id)});
      } else {
        set_err(err_buf, err_cap, "unsupported vertex input builtin " + std::to_string(iv->builtin));
        return 2;
      }
    } else if (exec_model == EM_Fragment) {
      if (iv->builtin == BI_FragCoord) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.position"), m.mdString("air.center"), m.mdString("air.no_perspective"), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_PointCoord) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.point_coord"), m.mdString("air.arg_type_name"), m.mdString("float2"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_FrontFacing) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.front_facing"), m.mdString("air.arg_type_name"), m.mdString("bool"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_SampleId) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.sample_id"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_SampleMask) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.sample_mask_in"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_Layer) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.render_target_array_index"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_PrimitiveId) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.primitive_id"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_ViewportIndex) {
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.viewport_array_index"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin == BI_BaryCoordKHR || iv->builtin == BI_BaryCoordNoPerspKHR) {
        const char *interp = (iv->builtin == BI_BaryCoordNoPerspKHR) ? "air.no_perspective" : "air.perspective";
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.barycentric_coord"), m.mdString("air.center"), m.mdString(interp), m.mdString("air.arg_type_name"), m.mdString("float3"), m.mdString("air.arg_name"), m.mdString(iv->name)}));
      } else if (iv->builtin < 0) {
        std::string loc = (side.use_opname_for_user_attr && !iv->name.empty())
                              ? ("user(" + iv->name + ")")
                              : ("user(locn" + std::to_string(std::max(0, iv->location)) + ")");
        const char *interp = iv->flat ? "air.flat" : iv->no_perspective ? "air.no_perspective" : "air.perspective";
        std::vector<airbc::Metadata *> md_ops = {
            m.mdValue(m.constInt(i32, ai)),
            m.mdString("air.fragment_input"),
            m.mdString(loc),
        };
        // the sampling point, as `xcrun metal` writes it for `[[centroid_perspective]]` / `[[sample_perspective]]`: it was always
        // the centre, so a centroid input (MSAA edges) or a per-sample one was interpolated elsewhere than the `.metal` path does
        if (!iv->flat) md_ops.push_back(m.mdString(iv->sample ? "air.sample" : iv->centroid ? "air.centroid" : "air.center"));
        md_ops.push_back(m.mdString(interp));
        md_ops.push_back(m.mdString("air.arg_type_name"));
        md_ops.push_back(m.mdString(tname));
        md_ops.push_back(m.mdString("air.arg_name"));
        md_ops.push_back(m.mdString(iv->name));
        in_mds.push_back(m.mdNode(std::move(md_ops)));
      } else {
        set_err(err_buf, err_cap, "unsupported fragment input builtin " + std::to_string(iv->builtin));
        return 2;
      }
    } else if (exec_model == EM_GLCompute) {
      const char *bi = (iv->builtin == BI_LocalInvocationId) ? "air.thread_position_in_threadgroup"
                       : (iv->builtin == BI_WorkgroupId) ? "air.threadgroup_position_in_grid"
                       : (iv->builtin == BI_GlobalInvocationId) ? "air.thread_position_in_grid"
                       : (iv->builtin == BI_NumWorkgroups) ? "air.threadgroups_per_grid"
                       : (iv->builtin == BI_WorkgroupSize) ? "air.threads_per_threadgroup"
                       : (iv->builtin == BI_LocalInvocationIndex) ? "air.thread_index_in_threadgroup"
                       : nullptr;
      if (!bi) {
        set_err(err_buf, err_cap, "unsupported compute input builtin " + std::to_string(iv->builtin));
        return 2;
      }
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString(bi), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(iv->name)}));
    }
  }
  if ((!subgroup_mask_inputs.empty() || active_kk3 || need_lane_arg) && synth_lane_arg_idx >= 0) {
    bool already_in_md = false;
    for (auto *iv : inputs) {
      if (iv->builtin == BI_SubgroupLocalInvocationId) { already_in_md = true; break; }
    }
    if (!already_in_md) {
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, synth_lane_arg_idx)), m.mdString("air.thread_index_in_simdgroup"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("sg_lane")}));
    }
  }
  for (const auto &[loc, ai] : per_vertex_args) {
    in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, ai)), m.mdString("air.fragment_input"), m.mdString("user(locn" + std::to_string(loc) + ")"),
                               m.mdString("air.vertex_value"), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"),
                               m.mdString("dm_pv" + std::to_string(loc))}));
  }
  if (synth_sample_id) {
    in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, sample_id_arg_idx)), m.mdString("air.sample_id"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("gl_SampleID")}));
  }
  if (synth_bi_arg_idx >= 0) {
    bool already_in_md = false;
    for (auto *iv : inputs) {
      if (iv->builtin == BI_BaseInstance) { already_in_md = true; break; }
    }
    if (!already_in_md) {
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, synth_bi_arg_idx)), m.mdString("air.base_instance"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("gl_BaseInstance")}));
    }
  }
  for (const auto &sp : vs_shadow_params) {
    vattr_names.push_back(sp.var_name + "_vf");
    in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, sp.vf_arg_idx)), m.mdString("air.vertex_input"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, sp.float_slot)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"), m.mdString(vattr_names.back())}));
    vattrs.push_back({vattr_names.back(), static_cast<uint16_t>(sp.float_slot), true, 6 /*MTLDataTypeFloat4*/});
    if (sp.vo_arg_idx != UINT32_MAX) {
      vattr_names.push_back(sp.var_name + "_vo");
      const char *tname = sp.other_is_sint ? "int4" : "uint4";
      uint8_t dt = sp.other_is_sint ? 32 /*MTLDataTypeInt4*/ : 36 /*MTLDataTypeUInt4*/;
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, sp.vo_arg_idx)), m.mdString("air.vertex_input"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, sp.other_slot)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString(tname), m.mdString("air.arg_name"), m.mdString(vattr_names.back())}));
      vattrs.push_back({vattr_names.back(), static_cast<uint16_t>(sp.other_slot), true, dt});
    }
  }
  auto make_res_md = [&](uint32_t idx, SpvVar *rv, bool is_indirect = false, int32_t override_bind = -1) -> airbc::Metadata * {
    const auto &raw_pt = types[rv->pointee_type_id];
    uint32_t count = 1;
    const SpvType *ptp = &raw_pt;
    if (raw_pt.kind == SpvType::Array && types.count(raw_pt.elem_id)) {
      count = std::max(1u, raw_pt.count);
      ptp = &types[raw_pt.elem_id];
    }
    const auto &pt = *ptp;
    uint32_t bind = (override_bind >= 0) ? static_cast<uint32_t>(override_bind)
                                         : static_cast<uint32_t>(std::max(0, rv->binding));
    if (pt.kind == SpvType::Image) {
      std::string itname = image_msl_name(pt, types, wide_atomics.images.count(rv->id) > 0);
      if (count > 1) itname = "array<" + itname + ", " + std::to_string(count) + ">";
      const char *acc = (pt.image_sampled == 2) ? "air.read_write" : (pt.image_ms || pt.image_dim == Dim_Buffer) ? "air.read" : "air.sample";
      return m.mdNode({m.mdValue(m.constInt(i32, idx)), m.mdString("air.texture"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, bind)), m.mdValue(m.constInt(i32, count)), m.mdString(acc), m.mdString("air.arg_type_name"), m.mdString(itname), m.mdString("air.arg_name"), m.mdString(rv->name)});
    }
    if (pt.kind == SpvType::Sampler) {
      std::string stname = (count > 1) ? ("array<sampler, " + std::to_string(count) + ">") : "sampler";
      return m.mdNode({m.mdValue(m.constInt(i32, idx)), m.mdString("air.sampler"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, bind)), m.mdValue(m.constInt(i32, count)), m.mdString("air.arg_type_name"), m.mdString(stname), m.mdString("air.arg_name"), m.mdString(rv->name)});
    }
    unsigned as = res_as(rv);
    const char *acc = (as == 2 || rv->non_writable) ? "air.read" : "air.read_write";
    uint32_t sz = type_byte_size(types, (raw_pt.kind == SpvType::Array && types.count(raw_pt.elem_id)) ? raw_pt.elem_id : rv->pointee_type_id);
    if (as == 2) {
      std::vector<airbc::Metadata *> md = {
          m.mdValue(m.constInt(i32, idx)), m.mdString("air.buffer"),
      };
      if (!is_indirect) {
        md.push_back(m.mdString("air.buffer_size"));
        md.push_back(m.mdValue(m.constInt(i32, sz)));
      }
      md.push_back(m.mdString("air.location_index"));
      md.push_back(m.mdValue(m.constInt(i32, bind)));
      md.push_back(m.mdValue(m.constInt(i32, count)));
      md.push_back(m.mdString(acc));
      md.push_back(m.mdString("air.address_space"));
      md.push_back(m.mdValue(m.constInt(i32, as)));
      md.push_back(m.mdString("air.arg_type_size"));
      md.push_back(m.mdValue(m.constInt(i32, sz)));
      md.push_back(m.mdString("air.arg_type_align_size"));
      md.push_back(m.mdValue(m.constInt(i32, 16)));
      md.push_back(m.mdString("air.arg_type_name"));
      md.push_back(m.mdString(rv->name));
      md.push_back(m.mdString("air.arg_name"));
      md.push_back(m.mdString(rv->name));
      return m.mdNode(std::move(md));
    }
    return m.mdNode({m.mdValue(m.constInt(i32, idx)), m.mdString("air.buffer"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, bind)), m.mdValue(m.constInt(i32, count)), m.mdString(acc), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, as)), m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, sz)), m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)), m.mdString("air.arg_type_name"), m.mdString("float4"), m.mdString("air.arg_name"), m.mdString(rv->name)});
  };

  if (binding_mode == 1) {
    for (auto &[sid, aset] : arg_sets) {
      std::vector<airbc::Metadata *> sinfo;
      uint32_t byte_off = 0;
      uint32_t arg_idx_counter = 0;
      uint32_t next_id = 0;
      // With the reflection's layout, every slot numbered below must be the one the reflection names (first mismatch
      // kept in layout_err), and every slot the reflection names must be numbered.
      const bool check_layout = sid == 0 && argbuf0.has_layout;
      std::string layout_err;
      std::unordered_set<std::string> placed;
      auto place = [&](const std::string &name, uint32_t slot, uint32_t cnt) {
        if (!check_layout || !layout_err.empty()) return;
        auto it = argbuf0.by_name.find(name);
        if (it == argbuf0.by_name.end()) {
          layout_err = "argbuf0: " + name + " has no slot in the reflection";
        } else if (static_cast<uint32_t>(it->second.arg_id) != slot) {
          layout_err = "argbuf0: " + name + " at [[id(" + std::to_string(slot) + ")]], the reflection has it at " +
                       std::to_string(it->second.arg_id);
        } else if (it->second.n > 0 && static_cast<uint32_t>(it->second.n) != cnt) {
          layout_err = "argbuf0: " + name + " has " + std::to_string(cnt) + " elements, the reflection " +
                       std::to_string(it->second.n);
        } else if (!placed.insert(name).second) {
          layout_err = "argbuf0: " + name + " placed twice";
        }
      };
      for (auto *rv : aset.vars) {
        if (pool_vars.count(rv->id)) {
          const auto &pm = pool_vars[rv->id];
          auto emit_pool_md = [&](const std::string &pname, const std::string &elem_msl, bool is_smp, const SpvType *img_t, bool is_buf) {
            std::string stname = "spvPool_" + pname;
            std::string arr_msl = "array<" + elem_msl + ", 1>";
            const uint32_t e_idx = is_buf ? 3u : 2u;
            airbc::Metadata *elem_md = nullptr;
            if (is_smp) {
              elem_md = m.mdNode({
                  m.mdValue(m.constInt(i32, e_idx)), m.mdString("air.sampler"),
                  m.mdString("air.location_index"), m.mdValue(m.constInt(i32, e_idx)), m.mdValue(m.constInt(i32, 1)),
                  m.mdString("air.arg_type_name"), m.mdString(arr_msl),
                  m.mdString("air.arg_name"), m.mdString("e"),
              });
            } else {
              const char *acc = (img_t && img_t->image_sampled == 2) ? "air.read_write"
                              : (img_t && (img_t->image_ms || img_t->image_dim == Dim_Buffer)) ? "air.read" : "air.sample";
              elem_md = m.mdNode({
                  m.mdValue(m.constInt(i32, e_idx)), m.mdString("air.texture"),
                  m.mdString("air.location_index"), m.mdValue(m.constInt(i32, e_idx)), m.mdValue(m.constInt(i32, 1)),
                  m.mdString(acc),
                  m.mdString("air.arg_type_name"), m.mdString(arr_msl),
                  m.mdString("air.arg_name"), m.mdString("e"),
              });
            }
            std::vector<airbc::Metadata *> p_fields = {
                m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint"), m.mdString("n"),
                m.mdString("air.indirect_argument"),
                m.mdNode({m.mdValue(m.constInt(i32, 0)), m.mdString("air.indirect_constant"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("n")}),
            };
            if (is_buf) {
              p_fields.push_back(m.mdValue(m.constInt(i32, 4)));
              p_fields.push_back(m.mdValue(m.constInt(i32, 4)));
              p_fields.push_back(m.mdValue(m.constInt(i32, 0)));
              p_fields.push_back(m.mdString("uint"));
              p_fields.push_back(m.mdString("bias"));
              p_fields.push_back(m.mdString("air.indirect_argument"));
              p_fields.push_back(m.mdNode({m.mdValue(m.constInt(i32, 1)), m.mdString("air.indirect_constant"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 1)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("bias")}));
            }
            const uint32_t seen_idx = is_buf ? 2u : 1u;
            p_fields.push_back(m.mdValue(m.constInt(i32, 8)));
            p_fields.push_back(m.mdValue(m.constInt(i32, 8)));
            p_fields.push_back(m.mdValue(m.constInt(i32, 0)));
            p_fields.push_back(m.mdString("ulong"));
            p_fields.push_back(m.mdString("seen"));
            p_fields.push_back(m.mdString("air.indirect_argument"));
            p_fields.push_back(m.mdNode({m.mdValue(m.constInt(i32, seen_idx)), m.mdString("air.indirect_constant"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, seen_idx)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("ulong"), m.mdString("air.arg_name"), m.mdString("seen")}));
            p_fields.push_back(m.mdValue(m.constInt(i32, 16)));
            p_fields.push_back(m.mdValue(m.constInt(i32, 8)));
            p_fields.push_back(m.mdValue(m.constInt(i32, 0)));
            p_fields.push_back(m.mdString(arr_msl));
            p_fields.push_back(m.mdString("e"));
            p_fields.push_back(m.mdString("air.indirect_argument"));
            p_fields.push_back(elem_md);
            auto *p_sinfo = m.mdNode(std::move(p_fields));
            place(pname, next_id, 1);
            sinfo.push_back(m.mdValue(m.constInt(i32, byte_off)));
            sinfo.push_back(m.mdValue(m.constInt(i32, 8)));
            sinfo.push_back(m.mdValue(m.constInt(i32, 0)));
            sinfo.push_back(m.mdString(stname));
            sinfo.push_back(m.mdString(pname));
            sinfo.push_back(m.mdString("air.indirect_argument"));
            sinfo.push_back(m.mdNode({
                m.mdValue(m.constInt(i32, arg_idx_counter++)), m.mdString("air.indirect_buffer"),
                m.mdString("air.location_index"), m.mdValue(m.constInt(i32, next_id)), m.mdValue(m.constInt(i32, 1)),
                m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
                m.mdString("air.struct_type_info"), p_sinfo,
                m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 24)),
                m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 8)),
                m.mdString("air.arg_type_name"), m.mdString(stname),
                m.mdString("air.arg_name"), m.mdString(pname),
            }));
            byte_off += 8;
            next_id += 1;
          };
          emit_pool_md(rv->name, pm.elem_msl, pm.is_sampler, pm.img_type, pm.is_buffer_pool);
          if (pm.is_sampled_image && !argbuf_buffer_no_smp.count(rv->id)) {
            emit_pool_md(pm.smp_name, "sampler", true, nullptr, false);
          }
          continue;
        }
        const auto &raw_pt = types[rv->pointee_type_id];
        uint32_t cnt = (raw_pt.kind == SpvType::Array && types.count(raw_pt.elem_id)) ? std::max(1u, raw_pt.count) : 1;
        const auto &pt = (raw_pt.kind == SpvType::Array && types.count(raw_pt.elem_id)) ? types[raw_pt.elem_id] : raw_pt;
        if (pt.kind == SpvType::SampledImage) {
          const auto &img_t = types[pt.elem_id];
          std::string itname = image_msl_name(img_t, types);
          if (cnt > 1) itname = "array<" + itname + ", " + std::to_string(cnt) + ">";
          const char *acc = (img_t.image_sampled == 2) ? "air.read_write" : (img_t.image_ms || img_t.image_dim == Dim_Buffer) ? "air.read" : "air.sample";
          uint32_t fsz = cnt * 8;
          place(rv->name, next_id, cnt);
          sinfo.push_back(m.mdValue(m.constInt(i32, byte_off)));
          sinfo.push_back(m.mdValue(m.constInt(i32, fsz)));
          sinfo.push_back(m.mdValue(m.constInt(i32, 0)));
          sinfo.push_back(m.mdString(itname));
          sinfo.push_back(m.mdString(rv->name));
          sinfo.push_back(m.mdString("air.indirect_argument"));
          sinfo.push_back(m.mdNode({m.mdValue(m.constInt(i32, arg_idx_counter++)), m.mdString("air.texture"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, next_id)), m.mdValue(m.constInt(i32, cnt)), m.mdString(acc), m.mdString("air.arg_type_name"), m.mdString(itname), m.mdString("air.arg_name"), m.mdString(rv->name)}));
          byte_off += fsz;
          next_id += cnt;
          if (argbuf_buffer_no_smp.count(rv->id)) continue;

          std::string stname = (cnt > 1) ? ("array<sampler, " + std::to_string(cnt) + ">") : "sampler";
          place(rv->name + "Smplr", next_id, cnt);
          sinfo.push_back(m.mdValue(m.constInt(i32, byte_off)));
          sinfo.push_back(m.mdValue(m.constInt(i32, fsz)));
          sinfo.push_back(m.mdValue(m.constInt(i32, 0)));
          sinfo.push_back(m.mdString(stname));
          sinfo.push_back(m.mdString(rv->name + "Smplr"));
          sinfo.push_back(m.mdString("air.indirect_argument"));
          sinfo.push_back(m.mdNode({m.mdValue(m.constInt(i32, arg_idx_counter++)), m.mdString("air.sampler"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, next_id)), m.mdValue(m.constInt(i32, cnt)), m.mdString("air.arg_type_name"), m.mdString(stname), m.mdString("air.arg_name"), m.mdString(rv->name + "Smplr")}));
          byte_off += fsz;
          next_id += cnt;
          continue;
        }
        std::string tname = (pt.kind == SpvType::Image) ? image_msl_name(pt, types, wide_atomics.images.count(rv->id) > 0)
                          : (pt.kind == SpvType::Sampler) ? "sampler" : rv->name;
        if (cnt > 1) tname = "array<" + tname + ", " + std::to_string(cnt) + ">";
        uint32_t field_sz = cnt * 8;
        place(rv->name, next_id, cnt);
        sinfo.push_back(m.mdValue(m.constInt(i32, byte_off)));
        sinfo.push_back(m.mdValue(m.constInt(i32, field_sz)));
        sinfo.push_back(m.mdValue(m.constInt(i32, 0)));
        sinfo.push_back(m.mdString(tname));
        sinfo.push_back(m.mdString(rv->name));
        sinfo.push_back(m.mdString("air.indirect_argument"));
        sinfo.push_back(make_res_md(arg_idx_counter++, rv, /*is_indirect=*/true, static_cast<int32_t>(next_id)));
        byte_off += field_sz;
        next_id += cnt;
      }
      if (sid == 0 && !border_samplers.empty()) {
        for (const auto &bs : border_samplers) {
          place(bs.name_w, next_id, 1);
          sinfo.push_back(m.mdValue(m.constInt(i32, byte_off)));
          sinfo.push_back(m.mdValue(m.constInt(i32, 8)));
          sinfo.push_back(m.mdValue(m.constInt(i32, 0)));
          sinfo.push_back(m.mdString("sampler"));
          sinfo.push_back(m.mdString(bs.name_w));
          sinfo.push_back(m.mdString("air.indirect_argument"));
          sinfo.push_back(m.mdNode({m.mdValue(m.constInt(i32, arg_idx_counter++)), m.mdString("air.sampler"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, next_id)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("sampler"), m.mdString("air.arg_name"), m.mdString(bs.name_w)}));
          byte_off += 8;
          next_id += 1;
        }
        auto *border_sinfo = m.mdNode({
            m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint"), m.mdString("mask"),
            m.mdValue(m.constInt(i32, 16)), m.mdValue(m.constInt(i32, 16)), m.mdValue(m.constInt(i32, 32)), m.mdString("float4"), m.mdString("k"),
        });
        place("dm_border", next_id, 1);
        sinfo.push_back(m.mdValue(m.constInt(i32, byte_off)));
        sinfo.push_back(m.mdValue(m.constInt(i32, 8)));
        sinfo.push_back(m.mdValue(m.constInt(i32, 0)));
        sinfo.push_back(m.mdString("dm_border_t"));
        sinfo.push_back(m.mdString("dm_border"));
        sinfo.push_back(m.mdString("air.indirect_argument"));
        sinfo.push_back(m.mdNode({
            m.mdValue(m.constInt(i32, arg_idx_counter++)), m.mdString("air.buffer"),
            m.mdString("air.location_index"), m.mdValue(m.constInt(i32, next_id)), m.mdValue(m.constInt(i32, 1)),
            m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
            m.mdString("air.struct_type_info"), border_sinfo,
            m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 528)),
            m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)),
            m.mdString("air.arg_type_name"), m.mdString("dm_border_t"),
            m.mdString("air.arg_name"), m.mdString("dm_border"),
        }));
        byte_off += 8;
        next_id += 1;
      }
      uint32_t total_sz = byte_off;
      if (check_layout && layout_err.empty() && placed.size() != argbuf0.by_name.size()) {
        for (const auto &[nm, sl] : argbuf0.by_name) {
          if (!placed.count(nm)) {
            layout_err = "argbuf0: the reflection's " + nm + " [[id(" + std::to_string(sl.arg_id) + ")]] has no resource here";
            break;
          }
        }
      }
      if (!layout_err.empty()) {
        set_err(err_buf, err_cap, layout_err);
        return 2;
      }
      if (sid == 0 && expected_argbuf0_slots >= 0 && static_cast<int32_t>(next_id) != expected_argbuf0_slots) {
        set_err(err_buf, err_cap, "argbuf0 slot count mismatch (" + std::to_string(next_id) + " vs expected " + std::to_string(expected_argbuf0_slots) + ")");
        return 2;
      }
      std::string set_name = "spvDescriptorSetBuffer" + std::to_string(sid);
      std::string arg_name = "spvDescriptorSet" + std::to_string(sid);
      in_mds.push_back(m.mdNode({
          m.mdValue(m.constInt(i32, aset.arg_idx)),
          m.mdString("air.indirect_buffer"),
          m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, total_sz)),
          m.mdString("air.location_index"), m.mdValue(m.constInt(i32, sid)),
          m.mdValue(m.constInt(i32, 1)),
          m.mdString("air.read"),
          m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
          m.mdString("air.struct_type_info"), m.mdNode(std::move(sinfo)),
          m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, total_sz)),
          m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 8)),
          m.mdString("air.arg_type_name"), m.mdString(set_name),
          m.mdString("air.arg_name"), m.mdString(arg_name),
      }));
    }
    if (argbuf0.has_layout && !argbuf0.by_name.empty() && !arg_sets.count(0)) {
      set_err(err_buf, err_cap, "argbuf0 missing while the reflection lays out " + std::to_string(argbuf0.by_name.size()) + " members");
      return 2;
    }
    if (expected_argbuf0_slots > 0 && !arg_sets.count(0)) {
      set_err(err_buf, err_cap, "argbuf0 missing while reflection expects " + std::to_string(expected_argbuf0_slots) + " slots");
      return 2;
    }
  } else {
    for (auto *rv : resources) {
      const auto &raw_pt = types[rv->pointee_type_id];
      if (raw_pt.kind == SpvType::SampledImage && types.count(raw_pt.elem_id)) {
        const auto &img_t = types[raw_pt.elem_id];
        std::string itname = image_msl_name(img_t, types);
        const char *acc = (img_t.image_sampled == 2) ? "air.read_write" : (img_t.image_ms || img_t.image_dim == Dim_Buffer) ? "air.read" : "air.sample";
        uint32_t bind = static_cast<uint32_t>(std::max(0, rv->binding));
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, direct_res_arg_idx[rv->id])), m.mdString("air.texture"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, bind)), m.mdValue(m.constInt(i32, 1)), m.mdString(acc), m.mdString("air.arg_type_name"), m.mdString(itname), m.mdString("air.arg_name"), m.mdString(rv->name)}));
        in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, direct_smp_arg_idx[rv->id])), m.mdString("air.sampler"), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, bind)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.arg_type_name"), m.mdString("sampler"), m.mdString("air.arg_name"), m.mdString(rv->name + "Smplr")}));
      } else {
        in_mds.push_back(make_res_md(direct_res_arg_idx[rv->id], rv));
      }
    }
  }
  uint32_t next_pc_bind = binding_mode == 1 ? (arg_sets.empty() ? 0 : static_cast<uint32_t>(arg_sets.rbegin()->first + 1)) : static_cast<uint32_t>(resources.size());
  // Direct mode: a buffer resource sits at [[buffer(binding)]], so "after the resources" can be a binding in use (a UBO at
  // binding 1 and the push constants at 1 too: Metal refused "buffer argument has invalid location (<1,1>)"). The push
  // constants skip every buffer index a resource holds.
  std::set<uint32_t> direct_buffer_locs, direct_tex_locs, direct_smp_locs;
  if (binding_mode != 1) {
    for (auto *rv : resources) {
      const auto &raw_pt = types[rv->pointee_type_id];
      const SpvType *ptp = (raw_pt.kind == SpvType::Array && types.count(raw_pt.elem_id)) ? &types[raw_pt.elem_id] : &raw_pt;
      uint32_t base_bind = static_cast<uint32_t>(std::max(0, rv->binding));
      uint32_t count = raw_pt.kind == SpvType::Array ? std::max(1u, raw_pt.count) : 1u;
      if (ptp->kind == SpvType::Image) {
        for (uint32_t k = 0; k < count; ++k) {
          if (!direct_tex_locs.insert(base_bind + k).second) {
            set_err(err_buf, err_cap, "duplicate texture binding in Direct mode");
            return 2;
          }
        }
        continue;
      }
      if (ptp->kind == SpvType::Sampler) {
        for (uint32_t k = 0; k < count; ++k) {
          if (!direct_smp_locs.insert(base_bind + k).second) {
            set_err(err_buf, err_cap, "duplicate sampler binding in Direct mode");
            return 2;
          }
        }
        continue;
      }
      if (ptp->kind == SpvType::SampledImage) {
        for (uint32_t k = 0; k < count; ++k) {
          if (!direct_tex_locs.insert(base_bind + k).second || !direct_smp_locs.insert(base_bind + k).second) {
            set_err(err_buf, err_cap, "duplicate sampled image binding in Direct mode");
            return 2;
          }
        }
        continue;
      }
      for (uint32_t k = 0; k < count; ++k) {
        if (!direct_buffer_locs.insert(base_bind + k).second) {
          set_err(err_buf, err_cap, "duplicate buffer binding in Direct mode");
          return 2;
        }
      }
    }
  }
  for (auto *rv : direct_bufs) {
    direct_buffer_locs.insert(static_cast<uint32_t>(rv->binding));
    in_mds.push_back(make_res_md(direct_buf_arg_idx[rv->id], rv));
  }
  for (auto *pc : push_constants) {
    while (direct_buffer_locs.count(next_pc_bind)) ++next_pc_bind;
    uint32_t sz = type_byte_size(types, pc->pointee_type_id);
    in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, pc_arg_idx[pc->id])), m.mdString("air.buffer"), m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, sz)), m.mdString("air.location_index"), m.mdValue(m.constInt(i32, next_pc_bind++)), m.mdValue(m.constInt(i32, 1)), m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)), m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, sz)), m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)), m.mdString("air.arg_type_name"), m.mdString(pc->name), m.mdString("air.arg_name"), m.mdString(pc->name)}));
  }
  if (blend_zero_active) {
    auto *blend_sinfo = m.mdNode({
        m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint"), m.mdString("zero"),
        m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint"), m.mdString("round"),
    });
    in_mds.push_back(m.mdNode({
        m.mdValue(m.constInt(i32, blend_arg_idx)), m.mdString("air.buffer"),
        m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, 8)),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 28)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
        m.mdString("air.struct_type_info"), blend_sinfo,
        m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 8)),
        m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 4)),
        m.mdString("air.arg_type_name"), m.mdString("dm_blend_state"),
        m.mdString("air.arg_name"), m.mdString("dm_blend"),
    }));
  }

  if (loop_arg_idx != UINT32_MAX) {
    auto *loop_sinfo = m.mdNode({
        m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 8)), m.mdValue(m.constInt(i32, 0)), m.mdString("atomic_uint*"), m.mdString("abort"),
        m.mdValue(m.constInt(i32, 8)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("atomic_uint"), m.mdString("hit"),
    });
    in_mds.push_back(m.mdNode({
        m.mdValue(m.constInt(i32, loop_arg_idx)), m.mdString("air.buffer"),
        m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, 16)),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 28)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.read_write"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.struct_type_info"), loop_sinfo,
        m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 16)),
        m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 8)),
        m.mdString("air.arg_type_name"), m.mdString("dm_loop_state"),
        m.mdString("air.arg_name"), m.mdString("dm_loop"),
    }));
  }

  if (tg_arg_idx != UINT32_MAX) {
    auto position_md = [&](int32_t idx, const char *what, const char *name) {
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, idx)), m.mdString(what), m.mdString("air.arg_type_name"), m.mdString("uint3"),
                                 m.mdString("air.arg_name"), m.mdString(name)}));
    };
    if (synth_tg_wgid) position_md(tg_wgid_arg_idx, "air.threadgroup_position_in_grid", "dm_tgid");
    if (synth_tg_ntg) position_md(tg_ntg_arg_idx, "air.threadgroups_per_grid", "dm_ntg");
    in_mds.push_back(m.mdNode({
        m.mdValue(m.constInt(i32, tg_arg_idx)), m.mdString("air.buffer"),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, kTgSpillSlot)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.read_write"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.arg_type_name"), m.mdString("uchar"),
        m.mdString("air.arg_name"), m.mdString("dm_tg"),
    }));
  }

  for (const auto &tf : typed_fcs) {
    if (tf.fb_f_arg_idx != UINT32_MAX && tf.pred_lfb_uf.first) {
      in_mds.push_back(m.mdNode({
          m.mdValue(m.constInt(i32, tf.fb_f_arg_idx)),
          m.mdString("air.function_constant"), make_fc_pred_md(tf.pred_lfb_uf),
          m.mdString("air.render_target"), m.mdValue(m.constInt(i32, tf.color)),
          m.mdString("air.arg_type_name"), m.mdString("float4"),
          m.mdString("air.arg_name"), m.mdString("dm_fb_f" + std::to_string(tf.color)),
      }));
    }
    if (tf.fb_u_arg_idx != UINT32_MAX && tf.pred_lfb_ui.first) {
      in_mds.push_back(m.mdNode({
          m.mdValue(m.constInt(i32, tf.fb_u_arg_idx)),
          m.mdString("air.function_constant"), make_fc_pred_md(tf.pred_lfb_ui),
          m.mdString("air.render_target"), m.mdValue(m.constInt(i32, tf.color)),
          m.mdString("air.arg_type_name"), m.mdString("uint4"),
          m.mdString("air.arg_name"), m.mdString("dm_fb_u" + std::to_string(tf.color)),
      }));
    }
  }
  if (alpha_arg_idx != UINT32_MAX) {
    auto *alpha_sinfo = m.mdNode({
        m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint"), m.mdString("func"),
        m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("float"), m.mdString("ref"),
    });
    std::vector<airbc::Metadata *> amd = {m.mdValue(m.constInt(i32, alpha_arg_idx))};
    if (side.mode == SideMode::Typed && pred_dm_at.first) {
      amd.push_back(m.mdString("air.function_constant"));
      amd.push_back(make_fc_pred_md(pred_dm_at));
    }
    amd.insert(amd.end(), {
        m.mdString("air.buffer"), m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, 8)),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 30)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
        m.mdString("air.struct_type_info"), alpha_sinfo,
        m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 8)),
        m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 4)),
        m.mdString("air.arg_type_name"), m.mdString("dm_alpha_state"),
        m.mdString("air.arg_name"), m.mdString("dm_alpha"),
    });
    in_mds.push_back(m.mdNode(std::move(amd)));
  }
  if (logic_arg_idx != UINT32_MAX) {
    auto *logic_sinfo = m.mdNode({
        m.mdValue(m.constInt(i32, 0)),  m.mdValue(m.constInt(i32, 4)),  m.mdValue(m.constInt(i32, 0)), m.mdString("uint"),  m.mdString("op"),
        m.mdValue(m.constInt(i32, 4)),  m.mdValue(m.constInt(i32, 4)),  m.mdValue(m.constInt(i32, 0)), m.mdString("uint"),  m.mdString("pad0"),
        m.mdValue(m.constInt(i32, 8)),  m.mdValue(m.constInt(i32, 4)),  m.mdValue(m.constInt(i32, 0)), m.mdString("uint"),  m.mdString("pad1"),
        m.mdValue(m.constInt(i32, 12)), m.mdValue(m.constInt(i32, 4)),  m.mdValue(m.constInt(i32, 0)), m.mdString("uint"),  m.mdString("pad2"),
        m.mdValue(m.constInt(i32, 16)), m.mdValue(m.constInt(i32, 16)), m.mdValue(m.constInt(i32, 8)), m.mdString("uint4"), m.mdString("mask"),
    });
    std::vector<airbc::Metadata *> lmd = {m.mdValue(m.constInt(i32, logic_arg_idx))};
    if (side.mode == SideMode::Typed && pred_dm_lo.first) {
      lmd.push_back(m.mdString("air.function_constant"));
      lmd.push_back(make_fc_pred_md(pred_dm_lo));
    }
    lmd.insert(lmd.end(), {
        m.mdString("air.buffer"), m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, 144)),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 29)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.read"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
        m.mdString("air.struct_type_info"), logic_sinfo,
        m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 144)),
        m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)),
        m.mdString("air.arg_type_name"), m.mdString("dm_logic_state"),
        m.mdString("air.arg_name"), m.mdString("dm_lop"),
    });
    in_mds.push_back(m.mdNode(std::move(lmd)));
  }
  if (side.mode == SideMode::Fetch) {
    for (uint32_t k = 0; k < 8; ++k) {
      in_mds.push_back(m.mdNode({
          m.mdValue(m.constInt(i32, fb_arg_idxs[k])),
          m.mdString("air.function_constant"), make_fc_pred_md(pred_fbs[k]),
          m.mdString("air.render_target"), m.mdValue(m.constInt(i32, k)),
          m.mdString("air.arg_type_name"), m.mdString("float4"),
          m.mdString("air.arg_name"), m.mdString("fb" + std::to_string(k)),
      }));
    }
  }
  if (side.emit_geometry_capture) {
    if (gs_synth_vid) {
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, gs_vid_arg_idx)), m.mdString("air.vertex_id"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("dm_vid")}));
    }
    if (gs_synth_iid) {
      in_mds.push_back(m.mdNode({m.mdValue(m.constInt(i32, gs_iid_arg_idx)), m.mdString("air.instance_id"), m.mdString("air.arg_type_name"), m.mdString("uint"), m.mdString("air.arg_name"), m.mdString("dm_iid")}));
    }
    auto *gs_dst_md = m.mdNode({
        m.mdValue(m.constInt(i32, 0)), m.mdString("air.buffer"),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.read_write"), m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 4)),
        m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 4)),
        m.mdString("air.arg_type_name"), m.mdString("uint"),
        m.mdString("air.arg_name"), m.mdString("dst"),
    });
    auto *gs_info_md = m.mdNode({
        m.mdValue(m.constInt(i32, 1)), m.mdString("air.indirect_constant"),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 1)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.arg_type_name"), m.mdString("uint4"),
        m.mdString("air.arg_name"), m.mdString("info"),
    });
    auto *gs_stride_md = m.mdNode({
        m.mdValue(m.constInt(i32, 2)), m.mdString("air.indirect_constant"),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 2)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.arg_type_name"), m.mdString("uint"),
        m.mdString("air.arg_name"), m.mdString("stride"),
    });
    auto *gs_slot_md = m.mdNode({
        m.mdValue(m.constInt(i32, 3)), m.mdString("air.indirect_constant"),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 3)), m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.arg_type_name"), m.mdString("short"),
        m.mdString("air.arg_name"), m.mdString("slot"),
    });
    auto *gs_sinfo = m.mdNode({
        m.mdValue(m.constInt(i32, 0)), m.mdValue(m.constInt(i32, 8)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint"), m.mdString("dst"), m.mdString("air.indirect_argument"), gs_dst_md,
        m.mdValue(m.constInt(i32, 16)), m.mdValue(m.constInt(i32, 16)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint4"), m.mdString("info"), m.mdString("air.indirect_argument"), gs_info_md,
        m.mdValue(m.constInt(i32, 32)), m.mdValue(m.constInt(i32, 4)), m.mdValue(m.constInt(i32, 0)), m.mdString("uint"), m.mdString("stride"), m.mdString("air.indirect_argument"), gs_stride_md,
        m.mdValue(m.constInt(i32, 36)), m.mdValue(m.constInt(i32, 2)), m.mdValue(m.constInt(i32, 144)), m.mdString("short"), m.mdString("slot"), m.mdString("air.indirect_argument"), gs_slot_md,
    });
    in_mds.push_back(m.mdNode({
        m.mdValue(m.constInt(i32, gs_arg_idx)),
        m.mdString("air.indirect_buffer"),
        m.mdString("air.buffer_size"), m.mdValue(m.constInt(i32, 336)),
        m.mdString("air.location_index"), m.mdValue(m.constInt(i32, 13)),
        m.mdValue(m.constInt(i32, 1)),
        m.mdString("air.read"),
        m.mdString("air.address_space"), m.mdValue(m.constInt(i32, 2)),
        m.mdString("air.struct_type_info"), gs_sinfo,
        m.mdString("air.arg_type_size"), m.mdValue(m.constInt(i32, 336)),
        m.mdString("air.arg_type_align_size"), m.mdValue(m.constInt(i32, 16)),
        m.mdString("air.arg_type_name"), m.mdString("dm_geometry_capture"),
        m.mdString("air.arg_name"), m.mdString("dm_gs"),
    }));
  }

  const char *stage_md = (exec_model == EM_Vertex) ? "air.vertex" : (exec_model == EM_Fragment) ? "air.fragment" : "air.kernel";
  auto *out_md_node = m.mdNode(std::move(out_mds));
  auto *in_md_node = m.mdNode(std::move(in_mds));
  std::vector<airbc::Metadata *> stage_ops = {m.mdValue(fn), out_md_node, in_md_node};
  if (exec_model == EM_Fragment && (side.early_fragment_tests || (side.honor_spv_early_fragment_tests && spv_early_fragment_tests))) {
    stage_ops.push_back(m.mdString("early_fragment_tests"));
  }
  if (emit_max_wg_size) {
    stage_ops.push_back(m.mdNode({
        m.mdString("air.max_work_group_size"),
        m.mdValue(m.constInt(i32, static_cast<uint32_t>(wg_sz))),
    }));
  }
  auto *stage_md_node = m.mdNode(std::move(stage_ops));
  m.addNamedMD(stage_md, {stage_md_node});

  if (!fc_mgr.preds.empty()) {
    std::unordered_map<std::string, airbc::Function *> init_icache;
    fc_mgr.emit_static_init([&](airbc::Builder &ib) {
      auto *i8 = m.intTy(8);
      auto load_b = [&](airbc::GlobalVariable *gv) -> airbc::Value * {
        return ib.icmp(33 /*NE*/, ib.load(i8, gv, 1), m.constInt(i8, 0));
      };
      auto inv_b = [&](airbc::Value *v) -> airbc::Value * {
        return ib.binop(airbc::Xor, v, m.constInt(m.intTy(1), 1));
      };
      auto to_i8 = [&](airbc::Value *v) -> airbc::Value * {
        return ib.cast(airbc::ZExt, v, i8);
      };
      std::vector<airbc::Value *> res;
      if (side.mode == SideMode::Logic) {
        for (const auto &tf : typed_fcs) res.push_back(to_i8(load_b(tf.fc_lfb)));
      } else if (side.mode == SideMode::Typed) {
        airbc::Value *du_v = fc_dm_du ? load_b(fc_dm_du) : nullptr;
        if (fc_dm_du) res.push_back(to_i8(du_v));
        if (fc_dm_wd) res.push_back(to_i8(load_b(fc_dm_wd)));
        airbc::Value *at_v = fc_dm_at ? load_b(fc_dm_at) : nullptr;
        if (fc_dm_at) res.push_back(to_i8(at_v));
        airbc::Value *lo_v = fc_dm_lo ? load_b(fc_dm_lo) : nullptr;
        if (fc_dm_lo) res.push_back(to_i8(lo_v));
        for (const auto &tf : typed_fcs) {
          airbc::Value *ui = load_b(tf.fc_ui);
          airbc::Value *si = load_b(tf.fc_si);
          airbc::Value *uf = ib.binop(airbc::And, inv_b(ui), inv_b(si));
          if (du_v && tf.color >= 1) uf = ib.binop(airbc::And, uf, inv_b(du_v));
          res.push_back(to_i8(uf));
          res.push_back(to_i8(ui));
          res.push_back(to_i8(si));
          if (side.u_logic) {
            airbc::Value *lfb = load_b(tf.fc_lfb);
            res.push_back(to_i8(ib.binop(airbc::And, ib.binop(airbc::And, lfb, uf), lo_v)));
            res.push_back(to_i8(ib.binop(airbc::And, ib.binop(airbc::And, lfb, ui), lo_v)));
          }
        }
      } else if (side.mode == SideMode::Fetch) {
        for (uint32_t k = 0; k < 8; ++k) res.push_back(to_i8(load_b(fb_fcs[k])));
        for (size_t j = 0; j < om_fcs.size(); ++j) {
          for (uint32_t q = 0; q < 8; ++q) res.push_back(to_i8(load_b(om_fcs[j][q])));
        }
      }
      return res;
    }, &init_icache);
  }

  // Pass 3: Collect all OpFunction..OpFunctionEnd spans for entry + inlining
  const auto &spv_funcs = parsed.fn_spans;
  if (!spv_funcs.count(entry_fn_id)) {
    set_err(err_buf, err_cap, "entry OpFunction not found");
    return 2;
  }

  const auto &entry_span = spv_funcs.at(entry_fn_id);
  std::vector<uint32_t> entry_block_order;
  for (size_t k = entry_span.start; k < entry_span.end; ++k) {
    if (insns[k].op == OpLabel) entry_block_order.push_back(insns[k].w[1]);
  }
  if (entry_block_order.empty()) {
    set_err(err_buf, err_cap, "entry function has no blocks");
    return 2;
  }

  // Workgroup global variables -> addrspace(3) globals (declared once per module), or with tg_spill their place in the workgroup's slice of dm_tg
  std::unordered_map<uint32_t, airbc::Value *> workgroup_globals;
  struct SpilledVar { uint32_t id; airbc::Type *ty; uint64_t off; };
  std::vector<SpilledVar> spilled_vars;
  uint64_t tg_bytes = 0;
  for (uint32_t rv_id : global_var_order) {
    const auto &gv = global_vars[rv_id];
    if (gv.storage_class == SC_Workgroup && types.count(gv.pointee_type_id) && types[gv.pointee_type_id].air_ty) {
      auto *wg_ty = types[gv.pointee_type_id].air_ty;
      // Metal keeps a bool in memory as an i8 (`xcrun metal` widens it on every store and narrows it on every load): an i1
      // (or <N x i1>) in threadgroup memory crashed MTLCompilerService at pipeline creation (SPIRV-Cross's shared bvec /
      // struct-with-bvec tests). The Switch shaders keep shared memory as u32 arrays; such a shader keeps its .metal.
      std::function<bool(const airbc::Type *)> holds_i1 = [&](const airbc::Type *t) -> bool {
        if (!t) return false;
        if (t->kind == airbc::Type::Int) return t->n == 1;
        if (t->kind == airbc::Type::Vector || t->kind == airbc::Type::Array) return holds_i1(t->elem);
        if (t->kind == airbc::Type::Struct) {
          for (auto *e : t->elems) if (holds_i1(e)) return true;
        }
        return false;
      };
      if (holds_i1(wg_ty)) {
        set_err(err_buf, err_cap, "bool in threadgroup memory not supported");
        return 2;
      }
      if (tg_spilled) {
        const airbc::Type *leaf = wg_ty;
        while (leaf->kind == airbc::Type::Array) leaf = leaf->elem;
        if (leaf->kind == airbc::Type::Struct) {  // the MSL path has no layout for it either (cs.rs tg_bytes)
          set_err(err_buf, err_cap, "tg_spill: a struct in shared memory");
          return 2;
        }
        spilled_vars.push_back({gv.id, wg_ty, tg_bytes});
        tg_bytes += (uint64_t(air_exact_size(wg_ty)) + 15) & ~uint64_t(15);
        continue;
      }
      std::string gname = gv.name.empty() ? ("wg_" + std::to_string(gv.id)) : (gv.name + "_" + std::to_string(gv.id));
      workgroup_globals[gv.id] = m.addGlobal(gname, wg_ty, 3, m.constNull(wg_ty), 16, airbc::Link_Internal);
    }
  }
  // The host makes dm_tg from the reflection's count, the MSL path's: a slice of another size would be another workgroup's memory
  if (tg_spilled && tg_bytes != side.tg_spill) {
    set_err(err_buf, err_cap, "tg_spill: " + std::to_string(tg_bytes) + " bytes of shared memory, the reflection has " + std::to_string(side.tg_spill));
    return 2;
  }

  // Pre-compute zsnap (gl_FragCoord.z vs texture depth read) pairs on entry_fn_id when requested.
  std::unordered_map<uint32_t, std::vector<uint32_t>> zsnap_pairs;
  // Use-site snaps when gl_FragCoord.z was hoisted before the texture read in SPIR-V (SPIRV-Cross sinks it to its use):
  // maps instruction index `k` -> { zv_id -> sorted list of dominating texture depth `xv_id`s }.
  std::unordered_map<size_t, std::unordered_map<uint32_t, std::vector<uint32_t>>> zsnap_use_pairs;
  int32_t zsnap_fc_arg_idx = -1;
  if (exec_model == EM_Fragment && side.enable_zsnap) {
    for (auto *iv : inputs) {
      if (iv->builtin == BI_FragCoord && input_arg_idx.count(iv->id)) {
        zsnap_fc_arg_idx = static_cast<int32_t>(input_arg_idx[iv->id]);
        break;
      }
    }
    auto efit = spv_funcs.find(entry_fn_id);
    if (zsnap_fc_arg_idx < 0 || efit == spv_funcs.end()) {
      set_err(err_buf, err_cap, "dm_zsnap requested but FragCoord input not found");
      return 2;
    }
    const auto &efspan = efit->second;
    std::vector<uint32_t> blk_ids;
    std::unordered_map<uint32_t, size_t> blk_pos;
    std::unordered_map<uint32_t, uint32_t> insn_blk;
    std::unordered_map<uint32_t, std::vector<uint32_t>> succs, preds;
    IdTable<uint32_t> z_tid(spv_id_bound);
    auto is_i64_id = [&](uint32_t id) -> bool {
      uint32_t tid = 0;
      if (auto cit = consts.find(id); cit != consts.end()) tid = cit->second.type_id;
      else if (auto zit = z_tid.find(id); zit != z_tid.end()) tid = zit->second;
      if (tid == 0) return false;
      auto tit = types.find(tid);
      return tit != types.end() && tit->second.kind == SpvType::Int && tit->second.width == 64;
    };
    uint32_t cur_b = 0;
    for (size_t k = efspan.start; k < efspan.end; ++k) {
      const auto &iv = insns[k];
      if (iv.wc >= 3 && spv_op_has_result(iv.op)) z_tid[iv.w[2]] = iv.w[1];
      if (iv.op == OpLabel && iv.wc >= 2) {
        cur_b = iv.w[1];
        blk_pos[cur_b] = blk_ids.size();
        blk_ids.push_back(cur_b);
      } else if (cur_b != 0) {
        insn_blk[static_cast<uint32_t>(k)] = cur_b;
        if (iv.op == OpBranch && iv.wc >= 2) {
          succs[cur_b].push_back(iv.w[1]);
        } else if (iv.op == OpBranchConditional && iv.wc >= 4) {
          succs[cur_b].push_back(iv.w[2]);
          succs[cur_b].push_back(iv.w[3]);
        } else if (iv.op == OpSwitch && iv.wc >= 3) {
          succs[cur_b].push_back(iv.w[2]);
          uint16_t step = is_i64_id(iv.w[1]) ? 3 : 2;
          for (uint16_t j = 3; j + step - 1 < iv.wc; j += step) succs[cur_b].push_back(iv.w[j + step - 1]);
        }
      }
    }
    for (const auto &[b_id, ss] : succs) {
      for (uint32_t s : ss) preds[s].push_back(b_id);
    }
    std::vector<uint32_t> rpo;
    std::unordered_set<uint32_t> vis;
    if (!blk_ids.empty()) {
      std::vector<std::pair<uint32_t, size_t>> stk;
      vis.insert(blk_ids[0]);
      stk.push_back({blk_ids[0], 0});
      while (!stk.empty()) {
        auto &[u, si] = stk.back();
        const auto &ss = succs[u];
        if (si < ss.size()) {
          uint32_t v = ss[si++];
          if (vis.insert(v).second) stk.push_back({v, 0});
        } else {
          rpo.push_back(u);
          stk.pop_back();
        }
      }
    }
    std::reverse(rpo.begin(), rpo.end());
    std::unordered_map<uint32_t, size_t> rpo_idx;
    for (size_t i = 0; i < rpo.size(); ++i) rpo_idx[rpo[i]] = i;
    std::unordered_map<uint32_t, uint32_t> idom;
    if (!rpo.empty()) idom[rpo[0]] = rpo[0];
    auto intersect_dom = [&](uint32_t b1, uint32_t b2) -> uint32_t {
      uint32_t f1 = b1, f2 = b2;
      while (f1 != f2) {
        while (rpo_idx[f1] > rpo_idx[f2]) f1 = idom[f1];
        while (rpo_idx[f2] > rpo_idx[f1]) f2 = idom[f2];
      }
      return f1;
    };
    bool dom_chg = true;
    while (dom_chg) {
      dom_chg = false;
      for (size_t i = 1; i < rpo.size(); ++i) {
        uint32_t b_id = rpo[i];
        uint32_t new_idom = 0;
        for (uint32_t p : preds[b_id]) {
          if (!idom.count(p)) continue;
          new_idom = (new_idom == 0) ? p : intersect_dom(p, new_idom);
        }
        if (new_idom != 0 && (!idom.count(b_id) || idom[b_id] != new_idom)) {
          idom[b_id] = new_idom;
          dom_chg = true;
        }
      }
    }
    auto dominates = [&](uint32_t a, uint32_t b_id) -> bool {
      if (!idom.count(a) || !idom.count(b_id)) return false;
      uint32_t cur = b_id;
      while (cur != a) {
        uint32_t p = idom[cur];
        if (p == cur) return false;
        cur = p;
      }
      return true;
    };

    std::unordered_set<uint32_t> base_fc_z_ptrs, base_fc_loads, base_tex_vec_res, func_vars;
    std::unordered_map<uint32_t, uint64_t> base_func_var_elem_key;
    std::unordered_map<uint64_t, size_t> first_store_idx;
    std::unordered_map<uint32_t, size_t> def_insn_idx;
    std::unordered_map<uint32_t, uint32_t> def_blk;
    std::unordered_map<size_t, uint32_t> insn_blk_of;
    auto fv_key_whole = [](uint32_t vid) -> uint64_t { return uint64_t(vid) << 32; };
    auto fv_key_comp = [](uint32_t vid, uint32_t idx) -> uint64_t { return (uint64_t(vid) << 32) | uint64_t(idx + 1); };
    cur_b = 0;
    for (size_t k = efspan.start; k < efspan.end; ++k) {
      const auto &iv = insns[k];
      if (iv.op == OpLabel && iv.wc >= 2) { cur_b = iv.w[1]; continue; }
      insn_blk_of[k] = cur_b;
      if (iv.op == OpVariable && iv.wc >= 4 && iv.w[3] == SC_Function) {
        func_vars.insert(iv.w[2]);
        base_func_var_elem_key[iv.w[2]] = fv_key_whole(iv.w[2]);
      } else if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc >= 5) {
        uint32_t base_id = iv.w[3];
        if (global_vars.count(base_id) && global_vars[base_id].builtin == BI_FragCoord &&
            consts.count(iv.w[4]) && !consts[iv.w[4]].is_spec && static_cast<uint32_t>(consts[iv.w[4]].raw) == 2) {
          base_fc_z_ptrs.insert(iv.w[2]);
        } else if (iv.wc == 5 && func_vars.count(base_id) && consts.count(iv.w[4]) && !consts[iv.w[4]].is_spec) {
          base_func_var_elem_key[iv.w[2]] = fv_key_comp(base_id, static_cast<uint32_t>(consts[iv.w[4]].raw));
        }
      } else if (iv.op == OpCopyObject && iv.wc >= 4) {
        auto fkit = base_func_var_elem_key.find(iv.w[3]);
        if (fkit != base_func_var_elem_key.end()) base_func_var_elem_key[iv.w[2]] = fkit->second;
      } else if (iv.op == OpStore && iv.wc >= 3) {
        auto fkit = base_func_var_elem_key.find(iv.w[1]);
        if (fkit != base_func_var_elem_key.end()) first_store_idx.emplace(fkit->second, k);
      } else if (iv.op == OpLoad && iv.wc >= 4) {
        uint32_t ptr_id = iv.w[3];
        if (global_vars.count(ptr_id) && global_vars[ptr_id].builtin == BI_FragCoord) {
          base_fc_loads.insert(iv.w[2]);
        }
      } else if ((iv.op >= OpImageSampleImplicitLod && iv.op <= OpImageSampleProjDrefExplicitLod) ||
                 iv.op == OpImageFetch || iv.op == OpImageRead) {
        if (iv.wc >= 3 && types.count(iv.w[1]) && types[iv.w[1]].kind == SpvType::Vector) {
          base_tex_vec_res.insert(iv.w[2]);
        }
      }
      if (iv.wc >= 3 && spv_op_has_result(iv.op)) {
        def_insn_idx[iv.w[2]] = k;
        def_blk[iv.w[2]] = cur_b;
      }
    }

    auto merge_set = [](std::set<uint32_t> &dst, const std::set<uint32_t> &src) -> bool {
      size_t before = dst.size();
      dst.insert(src.begin(), src.end());
      return dst.size() != before;
    };
    auto is_raw_tex_scalar_ty = [&](uint32_t tid) -> bool {
      if (!types.count(tid)) return false;
      const auto &t = types[tid];
      return (t.kind == SpvType::Int && t.width == 32) || (t.kind == SpvType::Float && t.width == 16);
    };
    auto run_zsnap_pass = [&](bool first_store_only) {
    auto fc_z_ptrs = base_fc_z_ptrs;
    auto fc_loads = base_fc_loads;
    auto tex_vec_res = base_tex_vec_res;
    auto func_var_elem_key = base_func_var_elem_key;
    std::unordered_set<uint32_t> tex_raw_scalar, var_fc_loads;
    std::unordered_map<uint32_t, std::set<uint32_t>> zr, xr;
    std::unordered_map<uint64_t, std::set<uint32_t>> var_zr, var_xr;
    std::unordered_set<uint64_t> var_tex_raw;
    bool taint_chg = true;
    while (taint_chg) {
      taint_chg = false;
      for (size_t k = efspan.start; k < efspan.end; ++k) {
        const auto &iv = insns[k];
        if (iv.op == OpCopyObject && iv.wc >= 4) {
          uint32_t dst = iv.w[2], src = iv.w[3];
          if (fc_z_ptrs.count(src)) taint_chg |= fc_z_ptrs.insert(dst).second;
          if (fc_loads.count(src)) taint_chg |= fc_loads.insert(dst).second;
          if (tex_vec_res.count(src)) taint_chg |= tex_vec_res.insert(dst).second;
          if (tex_raw_scalar.count(src)) taint_chg |= tex_raw_scalar.insert(dst).second;
          if (func_var_elem_key.count(src) && !func_var_elem_key.count(dst)) {
            func_var_elem_key[dst] = func_var_elem_key[src];
            taint_chg = true;
          }
          if (zr.count(src)) taint_chg |= merge_set(zr[dst], zr[src]);
          if (xr.count(src)) taint_chg |= merge_set(xr[dst], xr[src]);
          continue;
        }
        if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc == 5) {
          uint32_t base_id = iv.w[3];
          if (var_fc_loads.count(base_id) && consts.count(iv.w[4]) && !consts[iv.w[4]].is_spec &&
              static_cast<uint32_t>(consts[iv.w[4]].raw) == 2) {
            taint_chg |= fc_z_ptrs.insert(iv.w[2]).second;
          }
          continue;
        }
        if (iv.op == OpStore && iv.wc >= 3) {
          uint32_t ptr_id = iv.w[1], val_id = iv.w[2];
          auto fkit = func_var_elem_key.find(ptr_id);
          if (first_store_only && fkit != func_var_elem_key.end()) {
            auto sit = first_store_idx.find(fkit->second);
            if (sit != first_store_idx.end() && sit->second != k) continue;
          }
          if (func_vars.count(ptr_id) && fc_loads.count(val_id)) {
            taint_chg |= var_fc_loads.insert(ptr_id).second;
          }
          if (fkit != func_var_elem_key.end()) {
            uint64_t fk = fkit->second;
            if (zr.count(val_id)) taint_chg |= merge_set(var_zr[fk], zr[val_id]);
            if (xr.count(val_id)) taint_chg |= merge_set(var_xr[fk], xr[val_id]);
            if (tex_raw_scalar.count(val_id)) taint_chg |= var_tex_raw.insert(fk).second;
          }
          continue;
        }
        if (iv.op == OpLoad && iv.wc >= 4) {
          uint32_t res_id = iv.w[2], ptr_id = iv.w[3];
          if (fc_z_ptrs.count(ptr_id)) {
            taint_chg |= zr[res_id].insert(res_id).second;
          } else {
            if (func_vars.count(ptr_id) && var_fc_loads.count(ptr_id)) {
              taint_chg |= fc_loads.insert(res_id).second;
            }
            auto fkit = func_var_elem_key.find(ptr_id);
            if (fkit != func_var_elem_key.end()) {
              uint64_t fk = fkit->second;
              if (var_zr.count(fk)) taint_chg |= merge_set(zr[res_id], var_zr[fk]);
              if (var_xr.count(fk)) taint_chg |= merge_set(xr[res_id], var_xr[fk]);
              if (var_tex_raw.count(fk)) taint_chg |= tex_raw_scalar.insert(res_id).second;
            }
          }
          continue;
        }
        if (iv.op == OpCompositeExtract && iv.wc >= 5) {
          uint32_t ty_id = iv.w[1], res_id = iv.w[2], comp_id = iv.w[3], idx0 = iv.w[4];
          if (iv.wc == 5 && idx0 == 2 && fc_loads.count(comp_id)) {
            taint_chg |= zr[res_id].insert(res_id).second;
          } else if (iv.wc == 5 && tex_vec_res.count(comp_id) &&
                     (!zr.count(comp_id) || zr[comp_id].empty())) {
            if (types.count(ty_id) && types[ty_id].kind == SpvType::Float && types[ty_id].width == 32) {
              taint_chg |= xr[res_id].insert(res_id).second;
            } else if (is_raw_tex_scalar_ty(ty_id)) {
              taint_chg |= tex_raw_scalar.insert(res_id).second;
            }
          } else {
            if (zr.count(comp_id)) taint_chg |= merge_set(zr[res_id], zr[comp_id]);
            if (xr.count(comp_id)) taint_chg |= merge_set(xr[res_id], xr[comp_id]);
          }
          continue;
        }
        if ((iv.op == OpBitcast || iv.op == OpFConvert) && iv.wc >= 4) {
          uint32_t ty_id = iv.w[1], res_id = iv.w[2], src_id = iv.w[3];
          if (tex_raw_scalar.count(src_id) && (!zr.count(src_id) || zr[src_id].empty()) &&
              types.count(ty_id) && types[ty_id].kind == SpvType::Float && types[ty_id].width == 32) {
            taint_chg |= xr[res_id].insert(res_id).second;
          } else {
            if (zr.count(src_id)) taint_chg |= merge_set(zr[res_id], zr[src_id]);
            if (xr.count(src_id)) taint_chg |= merge_set(xr[res_id], xr[src_id]);
            if (tex_raw_scalar.count(src_id) && is_raw_tex_scalar_ty(ty_id)) {
              taint_chg |= tex_raw_scalar.insert(res_id).second;
            }
          }
          continue;
        }
        if ((iv.op >= OpImageSampleImplicitLod && iv.op <= OpImageSampleProjDrefExplicitLod) ||
            iv.op == OpImageFetch || iv.op == OpImageRead) {
          if (iv.wc >= 5) {
            uint32_t ty_id = iv.w[1], res_id = iv.w[2];
            uint16_t mask_word = (iv.op == OpImageSampleDrefImplicitLod || iv.op == OpImageSampleDrefExplicitLod ||
                                  iv.op == OpImageSampleProjDrefImplicitLod || iv.op == OpImageSampleProjDrefExplicitLod)
                                     ? 6 : 5;
            bool any_z = false;
            for (uint16_t j = 3; j < iv.wc; ++j) {
              if (j == mask_word) continue; // ImageOperands literal bitmask, not an SSA id
              if (zr.count(iv.w[j]) && !zr[iv.w[j]].empty()) {
                any_z = true;
                taint_chg |= merge_set(zr[res_id], zr[iv.w[j]]);
              }
            }
            if (!any_z) {
              if (types.count(ty_id) && types[ty_id].kind == SpvType::Float && types[ty_id].width == 32) {
                taint_chg |= xr[res_id].insert(res_id).second;
              } else if (is_raw_tex_scalar_ty(ty_id)) {
                taint_chg |= tex_raw_scalar.insert(res_id).second;
              }
            }
          }
          continue;
        }
        if (!spv_op_has_result(iv.op) || iv.op == OpVariable || iv.op == OpFunction || iv.op == OpFunctionParameter) {
          continue;
        }
        if (iv.wc >= 4) {
          uint32_t res_id = iv.w[2];
          uint16_t start_op = (iv.op == OpExtInst) ? 5 : 3;
          uint16_t end_op = iv.wc;
          uint16_t step = (iv.op == OpPhi) ? 2 : 1;
          if (iv.op == OpVectorShuffle || iv.op == OpCompositeInsert) end_op = std::min<uint16_t>(iv.wc, 5);
          else if (iv.op == OpImageGather || iv.op == OpImageDrefGather) end_op = std::min<uint16_t>(iv.wc, 6);
          if (iv.op == OpPhi || iv.op == OpSelect || iv.op == OpVectorShuffle) {
            uint16_t vstart = (iv.op == OpSelect) ? 4 : start_op;
            for (uint16_t j = vstart; j < end_op; j += step) {
              if (tex_vec_res.count(iv.w[j])) taint_chg |= tex_vec_res.insert(res_id).second;
              if (tex_raw_scalar.count(iv.w[j])) taint_chg |= tex_raw_scalar.insert(res_id).second;
            }
          }
          for (uint16_t j = start_op; j < end_op; j += step) {
            uint32_t op_id = iv.w[j];
            if (zr.count(op_id)) taint_chg |= merge_set(zr[res_id], zr[op_id]);
            if (xr.count(op_id)) taint_chg |= merge_set(xr[res_id], xr[op_id]);
          }
        }
      }
    }

    struct ZsnapCmpSite {
      size_t cmp_k;
      uint32_t zs;
      uint32_t zv;
      uint32_t xv;
    };
    std::vector<ZsnapCmpSite> cmp_sites;
    std::unordered_map<uint32_t, std::set<uint32_t>> raw_pairs;
    for (size_t k = efspan.start; k < efspan.end; ++k) {
      const auto &iv = insns[k];
      if (((iv.op >= OpFOrdEqual && iv.op <= OpFUnordGreaterThanEqual) ||
           (iv.op >= OpIEqual && iv.op <= OpSLessThanEqual)) &&
          iv.wc >= 5) {
        uint32_t a = iv.w[3], b_op = iv.w[4];
        for (auto [zs, xs] : {std::pair<uint32_t, uint32_t>{a, b_op}, std::pair<uint32_t, uint32_t>{b_op, a}}) {
          bool has_z = zr.count(zs) && !zr[zs].empty();
          bool has_x = xr.count(xs) && !xr[xs].empty();
          bool z_pure = !xr.count(zs) || xr[zs].empty();
          bool x_pure = !zr.count(xs) || zr[xs].empty();
          if (has_z && has_x && z_pure && x_pure) {
            for (uint32_t zv : zr[zs]) {
              for (uint32_t xv : xr[xs]) {
                raw_pairs[zv].insert(xv);
                cmp_sites.push_back({k, zs, zv, xv});
              }
            }
          }
        }
      }
    }

    auto insn_dominates = [&](size_t a_idx, size_t b_idx) -> bool {
      auto ba = insn_blk_of.find(a_idx);
      auto bb = insn_blk_of.find(b_idx);
      if (ba == insn_blk_of.end() || bb == insn_blk_of.end()) return false;
      return (ba->second == bb->second && a_idx < b_idx) || (ba->second != bb->second && dominates(ba->second, bb->second));
    };

    for (const auto &[zv, xset] : raw_pairs) {
      if (!def_blk.count(zv) || !def_insn_idx.count(zv)) continue;
      size_t iz = def_insn_idx[zv];
      std::vector<uint32_t> xs;
      for (uint32_t xv : xset) {
        if (!def_blk.count(xv) || !def_insn_idx.count(xv)) continue;
        if (insn_dominates(def_insn_idx[xv], iz)) {
          xs.push_back(xv);
        }
      }
      if (!xs.empty()) {
        std::sort(xs.begin(), xs.end(), [&](uint32_t u, uint32_t v) { return def_insn_idx[u] < def_insn_idx[v]; });
        zsnap_pairs[zv] = std::move(xs);
      }
    }
    // For pairs where FragCoord.z (`zv`) was hoisted before the texture depth (`xv`), walk backwards from `zs` at
    // the compare site: if every intermediate op on the `zv -> zs` chain is dominated by `xv`, snap `zv` at its
    // direct use instruction(s) on that chain (equivalent to SPIRV-Cross sinking `gl_FragCoord.z` after `xv`).
    std::unordered_map<size_t, std::unordered_map<uint32_t, std::set<uint32_t>>> use_pairs_set;
    for (const auto &cs : cmp_sites) {
      if (!def_insn_idx.count(cs.zv) || !def_insn_idx.count(cs.xv)) continue;
      size_t ix = def_insn_idx[cs.xv];
      size_t iz = def_insn_idx[cs.zv];
      if (insn_dominates(ix, iz)) continue; // already handled at zv's definition
      if (!insn_dominates(ix, cs.cmp_k)) continue;
      if (cs.zs == cs.zv) {
        use_pairs_set[cs.cmp_k][cs.zv].insert(cs.xv);
        continue;
      }
      std::vector<uint32_t> work = {cs.zs};
      std::unordered_set<uint32_t> seen;
      std::vector<size_t> direct_use_insns;
      bool chain_ok = true;
      while (!work.empty() && chain_ok) {
        uint32_t cur = work.back();
        work.pop_back();
        if (!seen.insert(cur).second) continue;
        auto dit = def_insn_idx.find(cur);
        if (dit == def_insn_idx.end()) { chain_ok = false; break; }
        size_t u = dit->second;
        if (!insn_dominates(ix, u)) { chain_ok = false; break; }
        const auto &uiv = insns[u];
        if (uiv.op == OpPhi || uiv.op == OpLoad || uiv.op == OpFunctionCall) { chain_ok = false; break; }
        uint16_t start_op = (uiv.op == OpExtInst) ? 5 : 3;
        uint16_t end_op = uiv.wc;
        if (uiv.op == OpVectorShuffle || uiv.op == OpCompositeInsert) end_op = std::min<uint16_t>(uiv.wc, 5);
        else if (uiv.op == OpCompositeExtract) end_op = std::min<uint16_t>(uiv.wc, 4);
        for (uint16_t j = start_op; j < end_op; ++j) {
          uint32_t op_id = uiv.w[j];
          if (op_id == cs.zv) {
            direct_use_insns.push_back(u);
          } else if (zr.count(op_id) && zr[op_id].count(cs.zv)) {
            work.push_back(op_id);
          }
        }
      }
      if (chain_ok && !direct_use_insns.empty()) {
        for (size_t u : direct_use_insns) {
          use_pairs_set[u][cs.zv].insert(cs.xv);
        }
      }
    }
    for (auto &[u, m_zv] : use_pairs_set) {
      for (auto &[zv, xset] : m_zv) {
        std::vector<uint32_t> xs(xset.begin(), xset.end());
        std::sort(xs.begin(), xs.end(), [&](uint32_t a, uint32_t b_id) { return def_insn_idx[a] < def_insn_idx[b_id]; });
        zsnap_use_pairs[u][zv] = std::move(xs);
      }
    }
    };
    run_zsnap_pass(false);
    // Fallback matching MSL `zsnap::frag_z_snap`: SPIRV-Cross lowers the first OpStore to a Function
    // variable as `float _N = <init>;` (tracked by zsnap.rs) and later conditional OpStores as bare
    // `_N = <rhs>;` (ignored by zsnap.rs). When flow-insensitive all-stores merging poisons `var_zr`
    // from a branch store, retry using each Function variable's first OpStore only.
    if (zsnap_pairs.empty() && zsnap_use_pairs.empty()) {
      run_zsnap_pass(true);
    }
    if (zsnap_pairs.empty() && zsnap_use_pairs.empty()) {
      set_err(err_buf, err_cap, "dm_zsnap requested but no FragCoord.z/texture compare site matched");
      return 2;
    }
  }

  auto emit_variant = [&](airbc::Function *cur_fn, bool gl_depth_rewrite) -> int {
  airbc::BasicBlock *entry_bb = m.addBlock(cur_fn, "entry");
  airbc::Builder entry_b(m, entry_bb);

  std::unordered_map<uint32_t, airbc::Value *> global_values;
  for (uint32_t cid : const_order) {
    const auto &c = consts[cid];
    if (!c.is_spec && c.air_const) global_values[cid] = c.air_const;
  }
  for (const auto &[wid, wgv] : workgroup_globals) {
    global_values[wid] = wgv;
  }
  if (tg_spilled) {
    // dm_tg + ((z * ntg.y + y) * ntg.x + x) * bytes, in 64 bits: a large dispatch passes 4 GiB
    auto *i64 = m.intTy(64);
    auto lane = [&](int32_t arg, uint32_t k) {
      return entry_b.cast(airbc::ZExt, entry_b.extractElement(cur_fn->args[static_cast<size_t>(arg)], m.constInt(i32, k)), i64);
    };
    auto *row = entry_b.binop(airbc::Add, entry_b.binop(airbc::Mul, lane(tg_wgid_arg_idx, 2), lane(tg_ntg_arg_idx, 1)), lane(tg_wgid_arg_idx, 1));
    auto *at = entry_b.binop(airbc::Add, entry_b.binop(airbc::Mul, row, lane(tg_ntg_arg_idx, 0)), lane(tg_wgid_arg_idx, 0));
    auto *base = entry_b.binop(airbc::Mul, at, m.constInt(i64, static_cast<int64_t>(tg_bytes)));
    for (const auto &sv : spilled_vars) {
      auto *off = sv.off ? entry_b.binop(airbc::Add, base, m.constInt(i64, static_cast<int64_t>(sv.off))) : base;
      auto *p = entry_b.gep(m.intTy(8), cur_fn->args[tg_arg_idx], {off}, true);
      global_values[sv.id] = entry_b.cast(airbc::BitCast, p, m.ptrTy(sv.ty, 1));
    }
  }
  // Whether the host's constant is set and true, once for the function
  auto host_fc_on = [&](airbc::GlobalVariable *gv) -> airbc::Value * {
    if (!gv) return nullptr;
    auto *fn_isdef = get_or_declare_intrinsic(
        m, "air.is_function_constant_defined", m.intTy(1), {m.ptrTy(m.intTy(8), 2)}, false, false, false, &intrinsic_cache);
    auto *is_def = entry_b.call(fn_isdef, {gv});
    auto *on = entry_b.icmp(33 /*ICMP_NE*/, entry_b.load(m.intTy(8), gv, 1), m.constInt(m.intTy(8), 0));
    return entry_b.select(is_def, on, m.constInt(m.intTy(1), 0));
  };
  auto *sparse_off = host_fc_on(fc_sparse_off);
  auto *sb_fits = host_fc_on(fc_sb_fits);
  // Load all spec constants once in entry_bb so their SSA values dominate all blocks,
  // falling back to each constant's SPIR-V default `c.raw` when the host did not specialize SpecId.
  for (uint32_t cid : spec_cids) {
    const auto &c = consts[cid];
    if (!c.fc_global) continue;
    const auto &cty = types[c.type_id];
    bool is_bool = cty.kind == SpvType::Bool;
    airbc::Type *gty = is_bool ? m.intTy(8) : cty.air_ty;
    uint32_t align = is_bool ? 1 : std::max(1u, type_byte_size(types, c.type_id));
    auto *i8p = m.ptrTy(m.intTy(8), 2);
    auto *fn_isdef = get_or_declare_intrinsic(
        m, "air.is_function_constant_defined", m.intTy(1), {i8p}, false, false, false, &intrinsic_cache);
    airbc::Value *fc_ptr = (gty == m.intTy(8))
                               ? static_cast<airbc::Value *>(c.fc_global)
                               : static_cast<airbc::Value *>(m.constCast(airbc::BitCast, c.fc_global, i8p));
    auto *is_def = entry_b.call(fn_isdef, {fc_ptr});
    auto *ld = entry_b.load(gty, c.fc_global, align);
    if (is_bool) {
      auto *lv = entry_b.icmp(33 /*ICMP_NE*/, ld, m.constInt(m.intTy(8), 0));
      auto *dv = m.constInt(m.intTy(1), c.raw ? 1 : 0);
      global_values[cid] = entry_b.select(is_def, lv, dv);
    } else {
      airbc::Constant *dv = (cty.kind == SpvType::Float)
                                ? m.constFPBits(cty.air_ty, (cty.width == 16) ? (c.raw & 0xffffu) : c.raw)
                                : m.constInt(cty.air_ty, static_cast<int64_t>(c.raw));
      global_values[cid] = entry_b.select(is_def, ld, dv);
    }
  }
  // Materialize OpSpecConstantComposite values containing spec elements in declaration order
  for (uint32_t cid : const_order) {
    const auto &c = consts[cid];
    if (!c.is_spec_composite) continue;
    const auto &ct = types[c.type_id];
    airbc::Type *aty = ct.air_ty;
    if (!aty) { set_err(err_buf, err_cap, "OpSpecConstantComposite missing type"); return 2; }
    auto get_elem_v = [&](uint32_t eid) -> airbc::Value * {
      auto git = global_values.find(eid);
      return git != global_values.end() ? git->second : nullptr;
    };
    airbc::Value *agg = nullptr;
    if (ct.kind == SpvType::Vector && aty->kind == airbc::Type::Vector) {
      if (c.elems.size() != aty->n) { set_err(err_buf, err_cap, "OpSpecConstantComposite does not match its type"); return 3; }
      agg = m.constUndef(aty);
      for (uint32_t k = 0; k < c.elems.size(); ++k) {
        auto *ev = get_elem_v(c.elems[k]);
        if (!ev || ev->type != aty->elem) { set_err(err_buf, err_cap, "OpSpecConstantComposite element mismatch"); return 3; }
        agg = entry_b.insertElement(agg, ev, m.constInt(i32, k));
      }
    } else if ((ct.kind == SpvType::Array || ct.kind == SpvType::Matrix) && aty->kind == airbc::Type::Array) {
      if (c.elems.size() != aty->n) { set_err(err_buf, err_cap, "OpSpecConstantComposite does not match its type"); return 3; }
      bool wrapped = ct.stride_wrapped && aty->elem && aty->elem->kind == airbc::Type::Struct && aty->elem->elems.size() == 2;
      agg = m.constUndef(aty);
      for (uint32_t k = 0; k < c.elems.size(); ++k) {
        auto *ev = get_elem_v(c.elems[k]);
        airbc::Type *want_ty = wrapped ? aty->elem->elems[0] : aty->elem;
        if (!ev || ev->type != want_ty) { set_err(err_buf, err_cap, "OpSpecConstantComposite element mismatch"); return 3; }
        airbc::Value *slot_v = ev;
        if (wrapped) {
          slot_v = m.constNull(aty->elem);
          slot_v = entry_b.insertValue(slot_v, ev, {0});
        }
        agg = entry_b.insertValue(agg, slot_v, {k});
      }
    } else if (ct.kind == SpvType::Struct && aty->kind == airbc::Type::Struct) {
      size_t expected = !ct.member_air_idx.empty() ? ct.member_air_idx.size() : aty->elems.size();
      if (c.elems.size() != expected) { set_err(err_buf, err_cap, "OpSpecConstantComposite does not match its type"); return 3; }
      agg = m.constNull(aty);
      for (uint32_t k = 0; k < c.elems.size(); ++k) {
        uint32_t slot = !ct.member_air_idx.empty() ? ct.member_air_idx[k] : k;
        auto *ev = get_elem_v(c.elems[k]);
        if (!ev || ev->type != aty->elems[slot]) { set_err(err_buf, err_cap, "OpSpecConstantComposite element mismatch"); return 3; }
        agg = entry_b.insertValue(agg, ev, {slot});
      }
    } else {
      set_err(err_buf, err_cap, "OpSpecConstantComposite unsupported type");
      return 2;
    }
    global_values[cid] = agg;
  }
  airbc::Value *dm_zw = nullptr;
  if ((!zsnap_pairs.empty() || !zsnap_use_pairs.empty()) && zsnap_fc_arg_idx >= 0) {
    auto *f32 = m.floatTy();
    auto *fc_z = entry_b.extractElement(cur_fn->args[static_cast<size_t>(zsnap_fc_arg_idx)], m.constInt(i32, 2));
    auto *fn_fw = get_or_declare_intrinsic(m, "air.fwidth.f32", f32, {f32}, false, false, true, &intrinsic_cache);
    dm_zw = entry_b.call(fn_fw, {fc_z}, nullptr, "", airbc::FMF_NSZ | airbc::FMF_ARcp | airbc::FMF_Afn);
  }
  airbc::Function *dm_atomic_add_f32_fn = nullptr;
  size_t atomic_fadd_matched = 0;

  // Input & Output allocas in entry block
  std::unordered_map<uint32_t, airbc::Instruction *> in_allocas;
  for (auto *iv : inputs) {
    auto *ty = types[iv->pointee_type_id].air_ty;
    auto *al = entry_b.allocaInst(ty, 16);
    if (iv->builtin == BI_SampleMask) {
      if (ty->kind == airbc::Type::Array && ty->elem == i32) {
        if (ty->n > 1) entry_b.store(m.constNull(ty), al, 16);
        auto *gep = entry_b.gep(ty, al, {m.constInt(i32, 0), m.constInt(i32, 0)}, true);
        entry_b.store(cur_fn->args[input_arg_idx[iv->id]], gep, 4);
      } else if (ty == i32) {
        entry_b.store(cur_fn->args[input_arg_idx[iv->id]], al, 4);
      } else {
        set_err(err_buf, err_cap, "unsupported SampleMask input type");
        return 2;
      }
    } else {
      airbc::Value *init_in = cur_fn->args[input_arg_idx[iv->id]];
      auto sit = vs_shadow_by_var.find(iv->id);
      if (sit != vs_shadow_by_var.end()) {
        const auto &sp = vs_shadow_params[sit->second];
        auto *vf_bits = entry_b.cast(airbc::BitCast, cur_fn->args[sp.vf_arg_idx], ty);
        init_in = entry_b.binop(airbc::Or, init_in, vf_bits);
        if (sp.vo_arg_idx != UINT32_MAX) {
          init_in = entry_b.binop(airbc::Or, init_in, cur_fn->args[sp.vo_arg_idx]);
        }
      }
      entry_b.store(init_in, al, 16);
    }
    in_allocas[iv->id] = al;
  }
  for (const auto &pv : per_vertex_inputs) {
    auto *v4 = m.vecTy(m.floatTy(), 4);
    auto *fn_vv = get_or_declare_intrinsic(m, "air.get_vertex_value.v4f32", v4, {per_vertex_ty, i32}, false, /*is_sample=*/true, false, &intrinsic_cache);
    auto *al = entry_b.allocaInst(v4, 16);
    entry_b.store(entry_b.call(fn_vv, {cur_fn->args[per_vertex_args[pv.loc]], m.constInt(i32, pv.vertex)}), al, 16);
    in_allocas[pv.var->id] = al;
  }
  for (auto *iv : sample_pos_inputs) {
    auto *ty = types[iv->pointee_type_id].air_ty;
    auto *f32 = m.floatTy();
    if (!ty || ty->kind != airbc::Type::Vector || ty->n != 2 || ty->elem != f32) {
      set_err(err_buf, err_cap, "unsupported SamplePosition input type");
      return 2;
    }
    auto *fn_sp = get_or_declare_intrinsic(m, "air.get_sample_position.v2f32", ty, {i32, i32}, false, false, false, &intrinsic_cache);
    auto *al = entry_b.allocaInst(ty, 16);
    entry_b.store(entry_b.call(fn_sp, {cur_fn->args[static_cast<size_t>(sample_id_arg_idx)], m.constInt(i32, 0)}), al, 16);
    in_allocas[iv->id] = al;
  }
  if (!subgroup_mask_inputs.empty() && synth_lane_arg_idx >= 0) {
    auto *lane = cur_fn->args[static_cast<size_t>(synth_lane_arg_idx)];
    auto *bit = entry_b.binop(airbc::Shl, m.constInt(i32, 1), lane);
    auto *lt = entry_b.binop(airbc::Sub, bit, m.constInt(i32, 1));
    auto *le = entry_b.binop(airbc::Or, lt, bit);
    auto *all1 = m.constInt(i32, -1);
    auto *ge = entry_b.binop(airbc::Xor, lt, all1);
    auto *gt = entry_b.binop(airbc::Xor, le, all1);
    for (auto *iv : subgroup_mask_inputs) {
      auto *ty = types[iv->pointee_type_id].air_ty;
      auto *al = entry_b.allocaInst(ty, 16);
      airbc::Value *mask = (iv->builtin == BI_SubgroupEqMask) ? bit
                         : (iv->builtin == BI_SubgroupLtMask) ? lt
                         : (iv->builtin == BI_SubgroupLeMask) ? le
                         : (iv->builtin == BI_SubgroupGeMask) ? ge
                                                              : gt;
      airbc::Value *v4 = m.constNull(ty);
      if (ty->kind == airbc::Type::Vector) {
        v4 = entry_b.insertElement(v4, mask, m.constInt(i32, 0));
      } else {
        v4 = mask;
      }
      entry_b.store(v4, al, 16);
      in_allocas[iv->id] = al;
    }
  }
  std::unordered_set<uint32_t> helper_invoc_var_ids;
  airbc::Function *fn_helper_invoc = nullptr;
  if (!helper_invoc_inputs.empty()) {
    fn_helper_invoc = get_or_declare_intrinsic(
        m, "air.simd_is_helper_thread", m.intTy(1), {}, false, false, true, &intrinsic_cache);
    for (auto *iv : helper_invoc_inputs) {
      helper_invoc_var_ids.insert(iv->id);
    }
  }
  std::unordered_map<uint32_t, airbc::Instruction *> out_allocas;
  for (auto *ov : outputs) {
    auto *ty = types[ov->pointee_type_id].air_ty;
    auto *al = entry_b.allocaInst(ty, 16);
    airbc::Value *init_v = m.constNull(ty);
    if (exec_model == EM_Vertex && ov->builtin < 0 && ty->kind == airbc::Type::Vector && ty->n == 4 && ty->elem->kind == airbc::Type::Float) {
      init_v = m.constAggregate(ty, {m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(1.0f)});
    }
    entry_b.store(init_v, al, 16);
    out_allocas[ov->id] = al;
  }
  // Private global variables -> entry allocas (with optional constant initializer)
  for (uint32_t rv_id : global_var_order) {
    const auto &gv = global_vars[rv_id];
    if (gv.storage_class == SC_Private) {
      auto *ty = types[gv.pointee_type_id].air_ty;
      auto *al = entry_b.allocaInst(ty, 16);
      if (gv.init_id != 0) {
        auto git = global_values.find(gv.init_id);
        if (!consts.count(gv.init_id) || git == global_values.end() || !git->second || git->second->type != ty) {
          set_err(err_buf, err_cap, "SC_Private variable initializer is not a constant");
          return 2;
        }
        entry_b.store(git->second, al, air_natural_align(ty));
      }
      global_values[gv.id] = al;
    }
  }
  // discard_late (dmsh_rewrite.py, blend.rs): the discards of a pixel shader only set this, and its return discards once, after everything the shader reads. Discarded in the
  // middle, with samples and outputs after it, Apple's compiler leaves the pixel stale tile memory (nxnative #4235)
  airbc::Instruction *late_alloca = nullptr;
  size_t late_discards = 0;
  if (side.discard_late && exec_model == EM_Fragment) {
    late_alloca = entry_b.allocaInst(m.intTy(8), 1);
    entry_b.store(m.constInt(m.intTy(8), 0), late_alloca, 1);
  }
  // Geometry capture (main0_gs) stack buffer in entry_bb
  airbc::Instruction *gs_words_alloca = nullptr;
  if (side.emit_geometry_capture) {
    gs_words_alloca = entry_b.allocaInst(m.arrayTy(i32, 144), 4);
  }
  // Load resource handles in entry block if ArgumentBuffer mode
  std::unordered_map<uint32_t, airbc::Value *> res_ptrs;
  std::unordered_map<uint32_t, airbc::Value *> res_smp_ptrs;
  std::unordered_map<uint32_t, SpvVar *> res_array_vars;
  std::unordered_map<airbc::Value *, SpvType> image_val_types;
  std::unordered_map<airbc::Value *, uint32_t> val_to_smp_var;
  std::unordered_map<airbc::Value *, std::string> val_to_tex_name;
  std::unordered_map<airbc::Value *, std::string> val_to_smp_name;
  std::unordered_map<uint32_t, airbc::Value *> border_smp_w_ptrs;
  airbc::Value *border_buf_ptr = nullptr;
  for (auto *rv : resources) {
    const auto &pt = types[rv->pointee_type_id];
    if (binding_mode == 1) {
      auto [sid, slot] = argbuf_res_slot[rv->id];
      const auto &aset = arg_sets[sid];
      auto *argbuf = cur_fn->args[aset.arg_idx];
      if (pt.kind == SpvType::Image) {
        auto *gep = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, slot), m.constInt(i32, 0)}, true);
        res_ptrs[rv->id] = entry_b.load(get_tex_ptr_ty(pt), gep, 8, rv->name);
        image_val_types[res_ptrs[rv->id]] = pt;
      } else if (pt.kind == SpvType::Sampler) {
        auto *gep = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, slot), m.constInt(i32, 0)}, true);
        res_ptrs[rv->id] = entry_b.load(samp_ptr_ty, gep, 8, rv->name);
        if (sid == 0) val_to_smp_var[res_ptrs[rv->id]] = rv->id;
      } else if (pt.kind == SpvType::SampledImage) {
        const auto &img_t = types[pt.elem_id];
        auto *gep_t = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, slot), m.constInt(i32, 0)}, true);
        res_ptrs[rv->id] = entry_b.load(get_tex_ptr_ty(img_t), gep_t, 8, rv->name);
        image_val_types[res_ptrs[rv->id]] = img_t;
        if (argbuf_smp_slot.count(rv->id)) {
          auto sslot = argbuf_smp_slot[rv->id].second;
          auto *gep_s = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, sslot), m.constInt(i32, 0)}, true);
          res_smp_ptrs[rv->id] = entry_b.load(samp_ptr_ty, gep_s, 8, rv->name + "Smplr");
          if (sid == 0) val_to_smp_var[res_smp_ptrs[rv->id]] = rv->id;
        }
      } else if (pt.kind == SpvType::Array && types.count(pt.elem_id)) {
        res_array_vars[rv->id] = rv;
        if (pool_vars.count(rv->id)) {
          const auto &pm = pool_vars[rv->id];
          auto *gep = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, slot)}, true);
          res_ptrs[rv->id] = entry_b.load(m.ptrTy(pm.struct_ty, 2), gep, 8, rv->name);
          if (pm.is_sampled_image && !argbuf_buffer_no_smp.count(rv->id)) {
            auto sslot = argbuf_smp_slot[rv->id].second;
            auto *gep_s = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, sslot)}, true);
            res_smp_ptrs[rv->id] = entry_b.load(m.ptrTy(pm.smp_struct_ty, 2), gep_s, 8, pm.smp_name);
          }
        } else {
          res_ptrs[rv->id] = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, slot), m.constInt(i32, 0)}, true);
          if (types[pt.elem_id].kind == SpvType::SampledImage && argbuf_smp_slot.count(rv->id)) {
            auto sslot = argbuf_smp_slot[rv->id].second;
            res_smp_ptrs[rv->id] = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, sslot), m.constInt(i32, 0)}, true);
          }
        }
      } else {
        auto *gep = entry_b.gep(aset.struct_ty, argbuf, {m.constInt(i32, 0), m.constInt(i32, slot)}, true);
        unsigned as = res_as(rv);
        res_ptrs[rv->id] = entry_b.load(m.ptrTy(pt.air_ty, as), gep, 8, rv->name);
      }
    } else {
      res_ptrs[rv->id] = cur_fn->args[direct_res_arg_idx[rv->id]];
      if (pt.kind == SpvType::SampledImage) {
        res_smp_ptrs[rv->id] = cur_fn->args[direct_smp_arg_idx[rv->id]];
        image_val_types[res_ptrs[rv->id]] = types[pt.elem_id];
      } else if (pt.kind == SpvType::Image) {
        image_val_types[res_ptrs[rv->id]] = pt;
      }
    }
    global_values[rv->id] = res_ptrs[rv->id];
    if (pt.kind == SpvType::Image || pt.kind == SpvType::SampledImage) {
      val_to_tex_name[res_ptrs[rv->id]] = rv->name;
    }
    if (pt.kind == SpvType::Sampler) {
      val_to_smp_name[res_ptrs[rv->id]] = rv->name;
    } else if (pt.kind == SpvType::SampledImage && res_smp_ptrs.count(rv->id)) {
      val_to_smp_name[res_smp_ptrs[rv->id]] = rv->name + "Smplr";
    }
  }
  if (binding_mode == 1 && !border_samplers.empty() && arg_sets.count(0)) {
    const auto &aset0 = arg_sets[0];
    auto *argbuf0 = cur_fn->args[aset0.arg_idx];
    for (const auto &bs : border_samplers) {
      auto *gep_w = entry_b.gep(aset0.struct_ty, argbuf0, {m.constInt(i32, 0), m.constInt(i32, bs.argbuf_slot), m.constInt(i32, 0)}, true);
      border_smp_w_ptrs[bs.smp_var_id] = entry_b.load(samp_ptr_ty, gep_w, 8, bs.name_w);
    }
    auto *gep_b = entry_b.gep(aset0.struct_ty, argbuf0, {m.constInt(i32, 0), m.constInt(i32, border_buf_slot)}, true);
    border_buf_ptr = entry_b.load(m.ptrTy(dm_border_ty, 2), gep_b, 8, "dm_border");
  }

  for (auto *pc : push_constants) {
    global_values[pc->id] = cur_fn->args[pc_arg_idx[pc->id]];
  }
  for (auto *rv : direct_bufs) {
    global_values[rv->id] = cur_fn->args[direct_buf_arg_idx[rv->id]];
  }
  std::unordered_map<uint32_t, std::pair<uint32_t, uint32_t>> sampled_images;
  std::unordered_map<uint32_t, std::pair<airbc::Value *, airbc::Value *>> sampled_var_pairs;
  for (auto *rv : resources) {
    if (types[rv->pointee_type_id].kind == SpvType::SampledImage) {
      auto smp_it = res_smp_ptrs.find(rv->id);
      sampled_var_pairs[rv->id] = {res_ptrs[rv->id], smp_it == res_smp_ptrs.end() ? nullptr : smp_it->second};
    }
  }

  // SideMode::Fetch: load FX_0.. and _fb0..7 in entry_bb + build SPIR-V SSA coordinate provenance
  std::vector<airbc::Value *> fx_vals;
  std::vector<airbc::Value *> fb_vals;
  struct CoordMatchInfo {
    uint32_t kind = UINT32_MAX; // 0=varying, 1=proj, 2=frag_pos
    uint32_t varying_locn = 0;
    int32_t frag_pos[6] = {};
  };
  std::unordered_map<uint32_t, CoordMatchInfo> spv_coord_info;
  std::unordered_set<uint32_t> spv_screen_uv;
  std::vector<bool> fetch_matched(side.mode == SideMode::Fetch ? side.fetch_call_count : 0, false);
  if (side.mode == SideMode::Fetch) {
    for (auto *fxgv : fx_fcs) {
      fx_vals.push_back(entry_b.load(i32, fxgv, 4));
    }
    auto *f4_ty = m.vecTy(m.floatTy(), 4);
    auto *f4_zero = m.constNull(f4_ty);
    for (uint32_t k = 0; k < 8; ++k) {
      auto *bval = entry_b.icmp(33 /*NE*/, entry_b.load(m.intTy(8), fb_fcs[k], 1), m.constInt(m.intTy(8), 0));
      fb_vals.push_back(entry_b.select(bval, cur_fn->args[fb_arg_idxs[k]], f4_zero));
    }
    if (side.fetch_call_count > 0) {
      struct ScalarSrc {
        enum K { None, InComp, FragCoordComp, SupportScale, PixelComp, UboComp, InvW, ProjComp, FragPosComp };
        K kind = None;
        int32_t a = 0, b = 0, c = 0, d = 0;
      };
      std::unordered_map<uint32_t, uint32_t> in_vec_loc;
      std::unordered_map<uint32_t, uint32_t> fragcoord_vec;
      std::unordered_map<uint32_t, std::pair<uint32_t, uint32_t>> ptr_in_comp;
      std::unordered_map<uint32_t, uint32_t> ptr_fc_comp;
      std::unordered_map<uint32_t, bool> ptr_support_scale;
      std::unordered_map<uint32_t, std::tuple<int32_t, int32_t, int32_t>> ptr_ubo_comp;
      std::unordered_map<uint32_t, ScalarSrc> ssrc;
      std::unordered_map<uint32_t, uint32_t> local_store_count;
      std::unordered_map<uint32_t, uint32_t> is_nan_of;
      std::unordered_map<uint32_t, ScalarSrc> local_store_src;
      for (const auto &iv : insns) {
        if (iv.op == OpStore && iv.wc >= 3) local_store_count[iv.w[1]]++;
        else if (iv.op == OpIsNan && iv.wc >= 4) is_nan_of[iv.w[2]] = iv.w[3];
      }

      auto const_u32 = [&](uint32_t id, uint32_t &out) -> bool {
        auto it = consts.find(id);
        if (it == consts.end() || it->second.is_spec) return false;
        out = static_cast<uint32_t>(it->second.raw);
        return true;
      };
      auto const_f32_eq = [&](uint32_t id, float target) -> bool {
        auto it = consts.find(id);
        if (it == consts.end() || it->second.is_spec) return false;
        float v = 0.0f;
        uint32_t raw32 = static_cast<uint32_t>(it->second.raw);
        std::memcpy(&v, &raw32, 4);
        return v == target;
      };
      auto is_plain_f4_in = [&](const SpvVar &gv) -> bool {
        if (gv.flat || gv.builtin >= 0 || gv.location < 0) return false;
        const auto &pt = types[gv.pointee_type_id];
        return pt.kind == SpvType::Vector && pt.count == 4 && types.count(pt.elem_id) &&
               types[pt.elem_id].kind == SpvType::Float && types[pt.elem_id].width == 32;
      };
      for (const auto &iv : insns) {
        if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc >= 5) {
          uint32_t res_id = iv.w[2], base_id = iv.w[3];
          if (global_vars.count(base_id)) {
            const auto &gv = global_vars[base_id];
            uint32_t idx0 = 0;
            if (gv.storage_class == SC_Input && const_u32(iv.w[4], idx0)) {
              if (gv.builtin == BI_FragCoord) ptr_fc_comp[res_id] = idx0;
              else if (is_plain_f4_in(gv)) ptr_in_comp[res_id] = {static_cast<uint32_t>(gv.location), idx0};
            } else if (gv.storage_class == SC_Uniform) {
              if (gv.name == "support_buffer") {
                uint32_t m_idx = 0, a_idx = 0, c_idx = 0;
                if (iv.wc == 6 && const_u32(iv.w[4], m_idx) && m_idx == 5 && const_u32(iv.w[5], a_idx) && a_idx == 0) {
                  ptr_support_scale[res_id] = true;
                } else if (iv.wc >= 7 && const_u32(iv.w[4], m_idx) && m_idx == 5 && const_u32(iv.w[5], a_idx) && a_idx == 0 && const_u32(iv.w[6], c_idx) && c_idx == 0) {
                  ptr_support_scale[res_id] = true;
                }
              } else if (gv.name.compare(0, 4, "fp_c") == 0 && gv.name.size() > 4 && iv.wc >= 7) {
                bool all_digits = true;
                int32_t slot = 0;
                for (size_t ci = 4; ci < gv.name.size(); ++ci) {
                  if (gv.name[ci] < '0' || gv.name[ci] > '9') { all_digits = false; break; }
                  if (slot > 1000000) { all_digits = false; break; }
                  slot = slot * 10 + (gv.name[ci] - '0');
                }
                uint32_t m_idx = 0, vec_idx = 0, cmp_idx = 0;
                if (all_digits && slot >= 3 && const_u32(iv.w[4], m_idx) && m_idx == 0 && const_u32(iv.w[5], vec_idx) && const_u32(iv.w[6], cmp_idx)) {
                  ptr_ubo_comp[res_id] = {slot - 3, static_cast<int32_t>(vec_idx), static_cast<int32_t>(cmp_idx)};
                }
              }
            }
          }
        } else if (iv.op == OpLoad && iv.wc >= 4) {
          uint32_t res_id = iv.w[2], ptr_id = iv.w[3];
          if (global_vars.count(ptr_id)) {
            const auto &gv = global_vars[ptr_id];
            if (gv.storage_class == SC_Input) {
              if (gv.builtin == BI_FragCoord) fragcoord_vec[res_id] = 1;
              else if (is_plain_f4_in(gv)) in_vec_loc[res_id] = static_cast<uint32_t>(gv.location);
            }
          } else if (ptr_in_comp.count(ptr_id)) {
            auto [loc, comp] = ptr_in_comp[ptr_id];
            ssrc[res_id] = {ScalarSrc::InComp, static_cast<int32_t>(loc), static_cast<int32_t>(comp), 0};
          } else if (ptr_fc_comp.count(ptr_id)) {
            ssrc[res_id] = {ScalarSrc::FragCoordComp, static_cast<int32_t>(ptr_fc_comp[ptr_id]), 0, 0};
          } else if (ptr_support_scale.count(ptr_id)) {
            ssrc[res_id] = {ScalarSrc::SupportScale, 0, 0, 0};
          } else if (ptr_ubo_comp.count(ptr_id)) {
            auto [sl, vc, cp] = ptr_ubo_comp[ptr_id];
            ssrc[res_id] = {ScalarSrc::UboComp, sl, vc, cp};
          } else if (local_store_src.count(ptr_id)) {
            ssrc[res_id] = local_store_src[ptr_id];
          }
        } else if (iv.op == OpStore && iv.wc >= 3) {
          uint32_t ptr_id = iv.w[1], val_id = iv.w[2];
          if (local_store_count[ptr_id] == 1 && ssrc.count(val_id)) {
            local_store_src[ptr_id] = ssrc[val_id];
          }
        } else if (iv.op == OpCompositeExtract && iv.wc == 5) {
          uint32_t res_id = iv.w[2], src_id = iv.w[3], idx0 = iv.w[4];
          if (in_vec_loc.count(src_id)) {
            ssrc[res_id] = {ScalarSrc::InComp, static_cast<int32_t>(in_vec_loc[src_id]), static_cast<int32_t>(idx0), 0};
          } else if (fragcoord_vec.count(src_id)) {
            ssrc[res_id] = {ScalarSrc::FragCoordComp, static_cast<int32_t>(idx0), 0, 0};
          }
        } else if (iv.op == OpCopyObject && iv.wc >= 4) {
          if (in_vec_loc.count(iv.w[3])) in_vec_loc[iv.w[2]] = in_vec_loc[iv.w[3]];
          if (ssrc.count(iv.w[3])) ssrc[iv.w[2]] = ssrc[iv.w[3]];
          if (spv_coord_info.count(iv.w[3])) spv_coord_info[iv.w[2]] = spv_coord_info[iv.w[3]];
        } else if (iv.op == OpFDiv && iv.wc >= 5) {
          uint32_t res_id = iv.w[2], a_id = iv.w[3], b_id = iv.w[4];
          auto sa = ssrc.count(a_id) ? ssrc[a_id] : ScalarSrc{};
          auto sb = ssrc.count(b_id) ? ssrc[b_id] : ScalarSrc{};
          if (const_f32_eq(a_id, 1.0f) && sb.kind == ScalarSrc::InComp && sb.b == 3) {
            ssrc[res_id] = {ScalarSrc::InvW, sb.a, 0, 0};
          } else if (sa.kind == ScalarSrc::InComp && sb.kind == ScalarSrc::InComp && sa.a == sb.a && sb.b == 3) {
            ssrc[res_id] = {ScalarSrc::ProjComp, sa.a, sa.b, 0};
          } else if (sa.kind == ScalarSrc::FragCoordComp && sb.kind == ScalarSrc::SupportScale) {
            ssrc[res_id] = {ScalarSrc::PixelComp, sa.a, 0, 0};
          }
        } else if (iv.op == OpFMul && iv.wc >= 5) {
          uint32_t res_id = iv.w[2], a_id = iv.w[3], b_id = iv.w[4];
          auto sa = ssrc.count(a_id) ? ssrc[a_id] : ScalarSrc{};
          auto sb = ssrc.count(b_id) ? ssrc[b_id] : ScalarSrc{};
          auto try_proj = [&](const ScalarSrc &x, const ScalarSrc &r) {
            if (x.kind == ScalarSrc::InComp && r.kind == ScalarSrc::InvW && x.a == r.a) {
              ssrc[res_id] = {ScalarSrc::ProjComp, x.a, x.b, 0};
            }
          };
          try_proj(sa, sb); try_proj(sb, sa);
          auto try_fp = [&](const ScalarSrc &px, const ScalarSrc &u) {
            if ((px.kind == ScalarSrc::FragCoordComp || px.kind == ScalarSrc::PixelComp) && u.kind == ScalarSrc::UboComp) {
              ssrc[res_id] = {ScalarSrc::FragPosComp, u.a, u.b, u.c, px.a};
            }
          };
          try_fp(sa, sb); try_fp(sb, sa);
        } else if (iv.op == OpVectorShuffle && iv.wc == 7) {
          uint32_t res_id = iv.w[2], v1 = iv.w[3];
          if (in_vec_loc.count(v1) && iv.w[5] == 0 && iv.w[6] == 1) {
            CoordMatchInfo cm;
            cm.kind = 0;
            cm.varying_locn = in_vec_loc[v1];
            spv_coord_info[res_id] = cm;
          }
        } else if (iv.op == OpCompositeConstruct && iv.wc == 5) {
          uint32_t res_id = iv.w[2], x_id = iv.w[3], y_id = iv.w[4];
          auto sx = ssrc.count(x_id) ? ssrc[x_id] : ScalarSrc{};
          auto sy = ssrc.count(y_id) ? ssrc[y_id] : ScalarSrc{};
          if (sx.kind == ScalarSrc::InComp && sy.kind == ScalarSrc::InComp && sx.a == sy.a && sx.b == 0 && sy.b == 1) {
            CoordMatchInfo cm;
            cm.kind = 0;
            cm.varying_locn = static_cast<uint32_t>(sx.a);
            spv_coord_info[res_id] = cm;
          } else if (sx.kind == ScalarSrc::ProjComp && sy.kind == ScalarSrc::ProjComp && sx.a == sy.a && sx.b == 0 && sy.b == 1) {
            CoordMatchInfo cm;
            cm.kind = 1;
            cm.varying_locn = static_cast<uint32_t>(sx.a);
            spv_coord_info[res_id] = cm;
          } else if (sx.kind == ScalarSrc::FragPosComp && sy.kind == ScalarSrc::FragPosComp && sx.d == 0 && sy.d == 1) {
            CoordMatchInfo cm;
            cm.kind = 2;
            cm.frag_pos[0] = sx.a; cm.frag_pos[1] = sx.b; cm.frag_pos[2] = sx.c;
            cm.frag_pos[3] = sy.a; cm.frag_pos[4] = sy.b; cm.frag_pos[5] = sy.c;
            spv_coord_info[res_id] = cm;
          }
        } else if (iv.op == OpSelect && iv.wc >= 6) {
          uint32_t res_id = iv.w[2], cond_id = iv.w[3], fval_id = iv.w[5];
          if (spv_coord_info.count(fval_id) && is_nan_of.count(cond_id) && is_nan_of[cond_id] == fval_id) {
            spv_coord_info[res_id] = spv_coord_info[fval_id];
          }
        }
      }

      // Port of finish/fetch.rs::screen_uv_vars onto SPIR-V SSA on entry_fn_id:
      // Taint bits: 1 = gl_FragCoord.x, 2 = gl_FragCoord.y, 4 = varying .w reciprocal, 8 = confirmed 2D screen UV.
      // Bool results (and OpSelect conditions) are never tainted so screen-space dither/branch tests cannot taint a mesh UV.
      auto efit = spv_funcs.find(entry_fn_id);
      if (efit != spv_funcs.end()) {
        const auto &efspan = efit->second;
        auto is_bool_ty = [&](uint32_t tid) -> bool {
          auto it = types.find(tid);
          if (it == types.end()) return false;
          if (it->second.kind == SpvType::Bool) return true;
          if (it->second.kind == SpvType::Vector) {
            auto eit = types.find(it->second.elem_id);
            return eit != types.end() && eit->second.kind == SpvType::Bool;
          }
          return false;
        };
        auto su_fv_whole = [](uint32_t vid) -> uint64_t { return uint64_t(vid) << 32; };
        auto su_fv_comp = [](uint32_t vid, uint32_t idx) -> uint64_t { return (uint64_t(vid) << 32) | uint64_t(idx + 1); };
        std::unordered_map<uint32_t, uint32_t> su_val_ty;
        std::unordered_set<uint32_t> su_func_vars, su_var_fc;
        std::unordered_map<uint32_t, uint32_t> su_var_in_loc;
        std::unordered_map<uint32_t, uint64_t> su_fv_key;
        for (size_t k = efspan.start; k < efspan.end; ++k) {
          const auto &iv = insns[k];
          if (iv.wc >= 3 && spv_op_has_result(iv.op)) su_val_ty[iv.w[2]] = iv.w[1];
          if (iv.op == OpVariable && iv.wc >= 4 && iv.w[3] == SC_Function) {
            su_func_vars.insert(iv.w[2]);
            su_fv_key[iv.w[2]] = su_fv_whole(iv.w[2]);
          } else if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc == 5) {
            uint32_t idx0 = 0;
            if (su_func_vars.count(iv.w[3]) && const_u32(iv.w[4], idx0)) {
              su_fv_key[iv.w[2]] = su_fv_comp(iv.w[3], idx0);
            }
          }
        }
        std::unordered_map<uint32_t, uint32_t> su_taint;
        std::unordered_map<uint64_t, uint32_t> fv_taint;
        std::unordered_set<uint32_t> var_w, var_w_vec2;
        std::unordered_set<uint64_t> fv_var_w, fv_var_w_vec2;
        auto or_taint = [&](uint32_t id, uint32_t bits) -> bool {
          if (!bits) return false;
          uint32_t &dst = su_taint[id];
          uint32_t next = dst | bits;
          if (next == dst) return false;
          dst = next;
          return true;
        };
        auto or_fv_taint = [&](uint64_t fk, uint32_t bits) -> bool {
          if (!bits) return false;
          uint32_t &dst = fv_taint[fk];
          uint32_t next = dst | bits;
          if (next == dst) return false;
          dst = next;
          return true;
        };
        bool su_chg = true;
        while (su_chg) {
          su_chg = false;
          for (size_t k = efspan.start; k < efspan.end; ++k) {
            const auto &iv = insns[k];
            if (iv.op == OpCopyObject && iv.wc >= 4) {
              uint32_t ty = iv.w[1], dst = iv.w[2], src = iv.w[3];
              if (is_bool_ty(ty)) continue;
              if (su_taint.count(src)) su_chg |= or_taint(dst, su_taint[src]);
              if (var_w.count(src)) su_chg |= var_w.insert(dst).second;
              if (var_w_vec2.count(src)) su_chg |= var_w_vec2.insert(dst).second;
              if (fragcoord_vec.count(src) && !fragcoord_vec.count(dst)) { fragcoord_vec[dst] = 1; su_chg = true; }
              if (in_vec_loc.count(src) && !in_vec_loc.count(dst)) { in_vec_loc[dst] = in_vec_loc[src]; su_chg = true; }
              if (ptr_fc_comp.count(src) && !ptr_fc_comp.count(dst)) { ptr_fc_comp[dst] = ptr_fc_comp[src]; su_chg = true; }
              if (ptr_in_comp.count(src) && !ptr_in_comp.count(dst)) { ptr_in_comp[dst] = ptr_in_comp[src]; su_chg = true; }
              if (su_fv_key.count(src) && !su_fv_key.count(dst)) { su_fv_key[dst] = su_fv_key[src]; su_chg = true; }
              continue;
            }
            if ((iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain) && iv.wc == 5) {
              uint32_t res_id = iv.w[2], base_id = iv.w[3], idx0 = 0;
              if (const_u32(iv.w[4], idx0)) {
                if (su_var_fc.count(base_id) && !ptr_fc_comp.count(res_id)) {
                  ptr_fc_comp[res_id] = idx0;
                  su_chg = true;
                } else if (su_var_in_loc.count(base_id) && !ptr_in_comp.count(res_id)) {
                  ptr_in_comp[res_id] = {su_var_in_loc[base_id], idx0};
                  su_chg = true;
                }
              }
              continue;
            }
            if (iv.op == OpStore && iv.wc >= 3) {
              uint32_t ptr_id = iv.w[1], val_id = iv.w[2];
              if (su_func_vars.count(ptr_id)) {
                if (fragcoord_vec.count(val_id)) su_chg |= su_var_fc.insert(ptr_id).second;
                if (in_vec_loc.count(val_id) && !su_var_in_loc.count(ptr_id)) {
                  su_var_in_loc[ptr_id] = in_vec_loc[val_id];
                  su_chg = true;
                }
              }
              auto fkit = su_fv_key.find(ptr_id);
              if (fkit != su_fv_key.end()) {
                uint64_t fk = fkit->second;
                if (su_taint.count(val_id)) su_chg |= or_fv_taint(fk, su_taint[val_id]);
                if (var_w.count(val_id)) su_chg |= fv_var_w.insert(fk).second;
                if (var_w_vec2.count(val_id)) su_chg |= fv_var_w_vec2.insert(fk).second;
              }
              continue;
            }
            if (iv.op == OpLoad && iv.wc >= 4) {
              uint32_t ty = iv.w[1], res_id = iv.w[2], ptr_id = iv.w[3];
              if (is_bool_ty(ty)) continue;
              if (ptr_fc_comp.count(ptr_id)) {
                uint32_t comp = ptr_fc_comp[ptr_id];
                if (comp == 0) su_chg |= or_taint(res_id, 1u);
                else if (comp == 1) su_chg |= or_taint(res_id, 2u);
              } else if (ptr_in_comp.count(ptr_id)) {
                if (ptr_in_comp[ptr_id].second == 3) su_chg |= var_w.insert(res_id).second;
              } else {
                if (su_var_fc.count(ptr_id) && !fragcoord_vec.count(res_id)) {
                  fragcoord_vec[res_id] = 1;
                  su_chg = true;
                }
                if (su_var_in_loc.count(ptr_id) && !in_vec_loc.count(res_id)) {
                  in_vec_loc[res_id] = su_var_in_loc[ptr_id];
                  su_chg = true;
                }
                auto fkit = su_fv_key.find(ptr_id);
                if (fkit != su_fv_key.end()) {
                  uint64_t fk = fkit->second;
                  if (fv_taint.count(fk)) su_chg |= or_taint(res_id, fv_taint[fk]);
                  if (fv_var_w.count(fk)) su_chg |= var_w.insert(res_id).second;
                  if (fv_var_w_vec2.count(fk)) su_chg |= var_w_vec2.insert(res_id).second;
                }
              }
              continue;
            }
            if (iv.op == OpCompositeExtract && iv.wc >= 5) {
              uint32_t ty = iv.w[1], res_id = iv.w[2], comp_id = iv.w[3], idx0 = iv.w[4];
              if (is_bool_ty(ty)) continue;
              if (iv.wc == 5 && fragcoord_vec.count(comp_id)) {
                if (idx0 == 0) su_chg |= or_taint(res_id, 1u);
                else if (idx0 == 1) su_chg |= or_taint(res_id, 2u);
              } else if (iv.wc == 5 && in_vec_loc.count(comp_id) && idx0 == 3) {
                su_chg |= var_w.insert(res_id).second;
              } else if (su_taint.count(comp_id)) {
                su_chg |= or_taint(res_id, su_taint[comp_id]);
              }
              continue;
            }
            if (iv.op == OpVectorShuffle && iv.wc >= 6) {
              uint32_t ty = iv.w[1], res_id = iv.w[2], v1 = iv.w[3], v2 = iv.w[4];
              if (is_bool_ty(ty)) continue;
              uint32_t n1 = 4;
              auto ty1_it = su_val_ty.find(v1);
              if (ty1_it != su_val_ty.end() && types.count(ty1_it->second) && types[ty1_it->second].kind == SpvType::Vector) {
                n1 = types[ty1_it->second].count;
              }
              bool uses_v1 = false, uses_v2 = false, fc_x = false, fc_y = false;
              uint32_t w_lanes = 0;
              for (uint16_t j = 5; j < iv.wc; ++j) {
                uint32_t c = iv.w[j];
                if (c == 0xFFFFFFFFu) continue;
                if (c < n1) {
                  uses_v1 = true;
                  if (fragcoord_vec.count(v1)) {
                    if (c == 0) fc_x = true;
                    else if (c == 1) fc_y = true;
                  }
                  if (in_vec_loc.count(v1) && c == 3) ++w_lanes;
                } else {
                  uint32_t c2 = c - n1;
                  uses_v2 = true;
                  if (fragcoord_vec.count(v2)) {
                    if (c2 == 0) fc_x = true;
                    else if (c2 == 1) fc_y = true;
                  }
                  if (in_vec_loc.count(v2) && c2 == 3) ++w_lanes;
                }
              }
              uint32_t t = 0;
              if (fc_x && fc_y) t |= 8u;
              else if (fc_x) t |= 1u;
              else if (fc_y) t |= 2u;
              if (uses_v1 && su_taint.count(v1)) t |= su_taint[v1];
              if (uses_v2 && su_taint.count(v2)) t |= su_taint[v2];
              su_chg |= or_taint(res_id, t);
              if (iv.wc == 7 && w_lanes == 2) su_chg |= var_w_vec2.insert(res_id).second;
              continue;
            }
            if (iv.op == OpCompositeConstruct && iv.wc >= 4) {
              uint32_t ty = iv.w[1], res_id = iv.w[2];
              if (is_bool_ty(ty)) continue;
              if (iv.wc == 5) {
                uint32_t a = iv.w[3], b_op = iv.w[4];
                uint32_t ta = su_taint.count(a) ? su_taint[a] : 0u;
                uint32_t tb = su_taint.count(b_op) ? su_taint[b_op] : 0u;
                uint32_t t = 0;
                if ((ta & 3u) != 0 && (tb & 3u) != 0 && ((ta | tb) & 3u) == 3u) t |= 8u;
                if ((ta & 4u) != 0 && (tb & 4u) != 0) t |= 8u;
                if ((ta & 8u) != 0 && (tb & 8u) != 0) t |= 8u;
                su_chg |= or_taint(res_id, t);
                if (var_w.count(a) && var_w.count(b_op)) su_chg |= var_w_vec2.insert(res_id).second;
              } else {
                uint32_t t = 0;
                for (uint16_t j = 3; j < iv.wc; ++j) {
                  if (su_taint.count(iv.w[j])) t |= su_taint[iv.w[j]];
                }
                su_chg |= or_taint(res_id, t);
              }
              continue;
            }
            if (iv.op == OpFDiv && iv.wc >= 5) {
              uint32_t ty = iv.w[1], res_id = iv.w[2], a = iv.w[3], b_op = iv.w[4];
              if (is_bool_ty(ty)) continue;
              uint32_t t = (su_taint.count(a) ? su_taint[a] : 0u) | (su_taint.count(b_op) ? su_taint[b_op] : 0u);
              if (var_w.count(b_op)) t |= 4u;
              if (var_w_vec2.count(b_op) && types.count(ty) && types[ty].kind == SpvType::Vector && types[ty].count == 2) {
                t |= 8u;
              }
              su_chg |= or_taint(res_id, t);
              continue;
            }
            if (iv.op == OpSelect && iv.wc >= 6) {
              uint32_t ty = iv.w[1], res_id = iv.w[2], tv = iv.w[4], fv = iv.w[5];
              if (is_bool_ty(ty)) continue;
              uint32_t t = (su_taint.count(tv) ? su_taint[tv] : 0u) | (su_taint.count(fv) ? su_taint[fv] : 0u);
              su_chg |= or_taint(res_id, t);
              if (var_w.count(tv) || var_w.count(fv)) su_chg |= var_w.insert(res_id).second;
              if (var_w_vec2.count(tv) || var_w_vec2.count(fv)) su_chg |= var_w_vec2.insert(res_id).second;
              continue;
            }
            if (iv.op == OpPhi && iv.wc >= 5) {
              uint32_t ty = iv.w[1], res_id = iv.w[2];
              if (is_bool_ty(ty)) continue;
              uint32_t t = 0;
              for (uint16_t j = 3; j + 1 < iv.wc; j += 2) {
                uint32_t op_id = iv.w[j];
                if (su_taint.count(op_id)) t |= su_taint[op_id];
                if (var_w.count(op_id)) su_chg |= var_w.insert(res_id).second;
                if (var_w_vec2.count(op_id)) su_chg |= var_w_vec2.insert(res_id).second;
              }
              su_chg |= or_taint(res_id, t);
              continue;
            }
            if (!spv_op_has_result(iv.op) || iv.wc < 4 || iv.op == OpVariable || iv.op == OpFunction ||
                iv.op == OpFunctionParameter || iv.op == OpAccessChain || iv.op == OpInBoundsAccessChain ||
                (iv.op >= OpSampledImage && iv.op <= OpImageQuerySamples)) {
              continue;
            }
            uint32_t ty = iv.w[1], res_id = iv.w[2];
            if (is_bool_ty(ty)) continue;
            uint16_t start_op = (iv.op == OpExtInst) ? 5 : 3;
            uint16_t end_op = (iv.op == OpCompositeInsert) ? std::min<uint16_t>(iv.wc, 5) : iv.wc;
            uint32_t t = 0;
            bool prop_var_w = (iv.op == OpFConvert || iv.op == OpBitcast ||
                               (iv.op == OpExtInst && iv.wc >= 5 && iv.w[4] != 31 /*Sqrt*/ && iv.w[4] != 32 /*InverseSqrt*/));
            for (uint16_t j = start_op; j < end_op; ++j) {
              uint32_t op_id = iv.w[j];
              if (su_taint.count(op_id)) t |= su_taint[op_id];
              if (prop_var_w && var_w.count(op_id)) su_chg |= var_w.insert(res_id).second;
            }
            su_chg |= or_taint(res_id, t);
          }
        }
        for (const auto &[id, bits] : su_taint) {
          if (bits & 8u) spv_screen_uv.insert(id);
        }
      }
    }
  }
  // Geometry capture (main0_gs) bounds check in entry_bb
  airbc::Value *gs_dm_p = nullptr;
  airbc::BasicBlock *fn_start_bb = entry_bb;
  if (side.emit_geometry_capture) {
    auto *dm_gs_ptr = cur_fn->args[gs_arg_idx];
    auto *dm_ci = entry_b.load(m.vecTy(i32, 4), entry_b.gep(dm_gs_ty, dm_gs_ptr, {m.constInt(i32, 0), m.constInt(i32, 1)}, true), 16);
    auto *dm_capture = entry_b.load(m.ptrTy(i32, 1), entry_b.gep(dm_gs_ty, dm_gs_ptr, {m.constInt(i32, 0), m.constInt(i32, 0)}, true), 16);
    auto *ci_x = entry_b.extractElement(dm_ci, m.constInt(i32, 0));
    auto *ci_y = entry_b.extractElement(dm_ci, m.constInt(i32, 1));
    auto *ci_z = entry_b.extractElement(dm_ci, m.constInt(i32, 2));
    auto *ci_w = entry_b.extractElement(dm_ci, m.constInt(i32, 3));
    auto *dv = entry_b.binop(airbc::Sub, cur_fn->args[gs_vid_arg_idx], ci_x);
    auto *di = entry_b.binop(airbc::Sub, cur_fn->args[gs_iid_arg_idx], ci_z);
    auto *in_bounds = entry_b.binop(airbc::And, entry_b.icmp(36 /*ULT*/, dv, ci_y), entry_b.icmp(36 /*ULT*/, di, ci_w));
    auto *oob_bb = m.addBlock(cur_fn, "gs_oob");
    auto *inb_bb = m.addBlock(cur_fn, "gs_inb");
    entry_b.condBr(in_bounds, inb_bb, oob_bb);
    airbc::Builder oob_b(m, oob_bb);
    oob_b.retVoid();
    airbc::Builder inb_b(m, inb_bb);
    auto *dm_stride = inb_b.load(i32, inb_b.gep(dm_gs_ty, dm_gs_ptr, {m.constInt(i32, 0), m.constInt(i32, 2)}, true), 16);
    auto *di64 = inb_b.cast(airbc::ZExt, di, m.intTy(64));
    auto *ciy64 = inb_b.cast(airbc::ZExt, ci_y, m.intTy(64));
    auto *dv64 = inb_b.cast(airbc::ZExt, dv, m.intTy(64));
    auto *stride64 = inb_b.cast(airbc::ZExt, dm_stride, m.intTy(64));
    auto *idx64 = inb_b.binop(airbc::Add, inb_b.binop(airbc::Mul, di64, ciy64), dv64);
    auto *word_off = inb_b.binop(airbc::Mul, idx64, stride64);
    gs_dm_p = inb_b.gep(i32, dm_capture, {word_off}, true);
    fn_start_bb = inb_bb;
  }

  uint32_t inline_uid = 0;
  uint32_t total_inlines = 0;
  uint32_t loop_site_counter = 0;
  constexpr uint8_t kFmfRelaxed = airbc::FMF_NSZ | airbc::FMF_ARcp | airbc::FMF_Afn;
  std::vector<airbc::Instruction *> hoisted_allocas;
  auto splat_int = [&](airbc::Builder &b, airbc::Type *ty, int64_t val) -> airbc::Value * {
    if (ty->kind == airbc::Type::Vector) {
      auto *sv = m.constInt(ty->elem, val);
      std::vector<airbc::Constant *> elems(ty->n, sv);
      return m.constAggregate(ty, std::move(elems));
    }
    return m.constInt(ty, val);
  };
  auto f32_to_f16_bits = [](float val) -> uint16_t {
    uint32_t f = 0;
    std::memcpy(&f, &val, sizeof(f));
    uint32_t sign = (f >> 16) & 0x8000u;
    int32_t exp = static_cast<int32_t>((f >> 23) & 0xffu) - 127;
    uint32_t mant = f & 0x7fffffu;
    if (exp == 128) {
      if (mant != 0) return static_cast<uint16_t>(sign | 0x7e00u | (mant >> 13));
      return static_cast<uint16_t>(sign | 0x7c00u);
    }
    if (exp > 15) return static_cast<uint16_t>(sign | 0x7c00u);
    if (exp >= -14) {
      uint32_t h = sign | (static_cast<uint32_t>(exp + 15) << 10) | (mant >> 13);
      uint32_t rem = mant & 0x1fffu;
      if (rem > 0x1000u || (rem == 0x1000u && (h & 1u))) h += 1u;
      return static_cast<uint16_t>(h);
    }
    if (exp >= -24) {
      mant |= 0x800000u;
      uint32_t shift = static_cast<uint32_t>(-1 - exp); // 14 .. 23
      uint32_t h = sign | (mant >> shift);
      uint32_t mask = (1u << shift) - 1u;
      uint32_t half_way = 1u << (shift - 1u);
      uint32_t rem = mant & mask;
      if (rem > half_way || (rem == half_way && (h & 1u))) h += 1u;
      return static_cast<uint16_t>(h);
    }
    if (exp == -25 && mant != 0) {
      return static_cast<uint16_t>(sign | 0x0001u);
    }
    return static_cast<uint16_t>(sign);
  };
  auto splat_fp = [&](airbc::Type *ty, float val) -> airbc::Value * {
    if (ty->kind == airbc::Type::Vector) {
      if (ty->elem->kind == airbc::Type::Half) {
        uint64_t bits = f32_to_f16_bits(val);
        auto *sv = m.constFPBits(ty->elem, bits);
        std::vector<airbc::Constant *> elems(ty->n, sv);
        return m.constAggregate(ty, std::move(elems));
      }
      auto *sv = m.constFloat(val);
      std::vector<airbc::Constant *> elems(ty->n, sv);
      return m.constAggregate(ty, std::move(elems));
    }
    if (ty->kind == airbc::Type::Half) {
      return m.constFPBits(ty, f32_to_f16_bits(val));
    }
    return m.constFloat(val);
  };
  auto emit_fp_classify_bits = [&](airbc::Builder &b, airbc::Value *v, bool check_inf) -> airbc::Value * {
    auto *scalar_ty = (v->type->kind == airbc::Type::Vector) ? v->type->elem : v->type;
    bool is_f16 = (scalar_ty->kind == airbc::Type::Half);
    unsigned bw = is_f16 ? 16u : 32u;
    uint64_t abs_mask = is_f16 ? 0x7fffu : 0x7fffffffu;
    uint64_t exp_mask = is_f16 ? 0x7c00u : 0x7f800000u;
    auto *int_scalar_ty = m.intTy(bw);
    auto *int_ty = (v->type->kind == airbc::Type::Vector) ? m.vecTy(int_scalar_ty, v->type->n) : int_scalar_ty;
    auto *bits = b.cast(airbc::BitCast, v, int_ty);
    auto *abs_bits = b.binop(airbc::And, bits, splat_int(b, int_ty, static_cast<int64_t>(abs_mask)));
    auto *exp_v = splat_int(b, int_ty, static_cast<int64_t>(exp_mask));
    return b.icmp(check_inf ? 32 /*EQ*/ : 34 /*UGT*/, abs_bits, exp_v);
  };

  // ---- Shared operand/result shape checks -------------------------------------------------------------------------
  // Error-code rule for every lowering that uses these helpers:
  //   3 = malformed: the SPIR-V spec forbids this shape (wrong element category, lane count, or a width the spec pins);
  //   2 = unsupported: valid SPIR-V whose element width this translator cannot lower.
  enum class ElemCat : uint8_t { Fp, Int };
  constexpr uint32_t kW8 = 1u, kW16 = 2u, kW32 = 4u, kW64 = 8u;
  constexpr uint32_t kWAll = kW8 | kW16 | kW32 | kW64;
  constexpr uint32_t kWFp = kW16 | kW32;  // f64 never reaches here (OpTypeFloat 64 is rejected with 2)
  constexpr unsigned kAnyLanes = 0;       // lanes: 0 = scalar or any vector, 1 = scalar only, N >= 2 = exactly N lanes
  auto ty_elem = [](airbc::Type *ty) -> airbc::Type * {
    return (ty && ty->kind == airbc::Type::Vector) ? ty->elem : ty;
  };
  auto ty_lanes = [](airbc::Type *ty) -> unsigned {
    return (ty && ty->kind == airbc::Type::Vector) ? ty->n : 1u;
  };
  auto width_bit = [](airbc::Type *e) -> uint32_t {
    unsigned w = !e ? 0u
               : e->kind == airbc::Type::Half ? 16u
               : e->kind == airbc::Type::Float ? 32u
               : e->kind == airbc::Type::Double ? 64u
               : e->kind == airbc::Type::Int ? e->n : 0u;
    return w == 8 ? kW8 : w == 16 ? kW16 : w == 32 ? kW32 : w == 64 ? kW64 : 0u;
  };
  // `supported`: widths this translator can lower (others -> 2). `spec`: widths the SPIR-V spec allows (others -> 3).
  auto require_ty = [&](airbc::Type *ty, ElemCat cat, unsigned lanes, uint32_t supported, uint32_t spec,
                        const std::string &what) -> int {
    airbc::Type *e = ty_elem(ty);
    bool cat_ok = e && ((cat == ElemCat::Fp &&
                         (e->kind == airbc::Type::Half || e->kind == airbc::Type::Float || e->kind == airbc::Type::Double)) ||
                        (cat == ElemCat::Int && e->kind == airbc::Type::Int && e->n > 1));
    const char *cat_name = (cat == ElemCat::Fp) ? "float" : "integer";
    if (!cat_ok) {
      set_err(err_buf, err_cap, what + (cat == ElemCat::Fp ? " must be a float" : " must be an integer") +
                                    " scalar or vector (malformed SPIR-V)");
      return 3;
    }
    unsigned n = ty_lanes(ty);
    if ((lanes == 1 && ty->kind == airbc::Type::Vector) || (lanes >= 2 && (ty->kind != airbc::Type::Vector || n != lanes))) {
      set_err(err_buf, err_cap, what + " has " + std::to_string(n) + " component(s), expected " + std::to_string(lanes) +
                                    " (malformed SPIR-V)");
      return 3;
    }
    uint32_t wb = width_bit(e);
    if (!(spec & wb)) {
      set_err(err_buf, err_cap, what + " has a " + cat_name + " width the SPIR-V spec forbids here (malformed SPIR-V)");
      return 3;
    }
    if (!(supported & wb)) {
      set_err(err_buf, err_cap, what + " has an unsupported " + cat_name + " width");
      return 2;
    }
    return 0;
  };
  // Result-type rule for every lowering whose Result type the spec pins to its operands: a declared Result type that
  // differs is malformed (3). AIR types carry no signedness, matching the spec, which lets signedness differ.
  auto result_err = [&](const std::string &what, const char *must_be) -> int {
    set_err(err_buf, err_cap, what + " Result type must be " + must_be + " (malformed SPIR-V)");
    return 3;
  };
  auto require_result = [&](uint32_t rty_id, airbc::Type *want, const std::string &what, const char *must_be) -> int {
    airbc::Type *rty = types[rty_id].air_ty;
    return (rty && want && rty == want) ? 0 : result_err(what, must_be);
  };
  // Bool scalar, or bool vector with `ty`'s component count (Result of comparisons and classifications).
  auto bool_like = [&](airbc::Type *ty) -> airbc::Type * {
    return (ty && ty->kind == airbc::Type::Vector) ? m.vecTy(m.intTy(1), ty->n) : m.intTy(1);
  };
  // struct { T, T } Result of OpIAddCarry / OpISubBorrow / OpUMulExtended / OpSMulExtended.
  auto require_result_pair = [&](uint32_t rty_id, airbc::Type *member, const std::string &what) -> int {
    airbc::Type *rty = types[rty_id].air_ty;
    bool ok = rty && member && rty->kind == airbc::Type::Struct && rty->elems.size() == 2 && rty->elems[0] == member &&
              rty->elems[1] == member;
    return ok ? 0 : result_err(what, "a struct of two members of the operand type");
  };
  // Comparisons: operands of one type, Result a bool with their component count.
  auto require_cmp = [&](const InsView &iv, airbc::Value *lhs, airbc::Value *rhs) -> int {
    const std::string on = "comparison opcode " + std::to_string(iv.op);
    if (lhs->type != rhs->type) {
      set_err(err_buf, err_cap, on + " operand types differ (malformed SPIR-V)");
      return 3;
    }
    return require_result(iv.w[1], bool_like(lhs->type), on, "bool with the operands' component count");
  };
  // Zero-extends (unsigned) or sign-extends (signed) / truncates an integer scalar or vector to `elem` per lane.
  auto resize_int = [&](airbc::Builder &b, airbc::Value *v, airbc::Type *elem, bool is_signed) -> airbc::Value * {
    airbc::Type *ve = ty_elem(v->type);
    if (ve == elem) return v;
    airbc::Type *to = (v->type->kind == airbc::Type::Vector) ? m.vecTy(elem, v->type->n) : elem;
    if (ve->n > elem->n) return b.cast(airbc::Trunc, v, to);
    return b.cast(is_signed ? airbc::SExt : airbc::ZExt, v, to);
  };
  // Every right shift of a user value goes through here. Apple's GPU compiler miscompiles 8/16-bit right shifts of a
  // value truncated from 32 bits: the shift reads the register's discarded high bits (0xe4b6 >> 11 gives 0x531c,
  // 0x8000 >> 12 gives 0xdb78; found by the differential fuzzer, difffuzz.rs, and reproduced from MSL). Doing the
  // shift at 32 bits does not help (the compiler narrows zext/lshr/trunc back to the broken 16-bit shift), so a
  // narrow shift is a bit-field extract of the 32-bit extension instead: air.extract_bits.{u,s}.i32(ext(x), s, W - s)
  // reads only bits [s, W) and zero- / sign-extends them, which is x >> s for every s < W (larger s stays undefined).
  auto shift_right = [&](airbc::Builder &b, bool arithmetic, airbc::Value *v, airbc::Value *amt) -> airbc::Value * {
    airbc::Type *ve = ty_elem(v->type);
    const airbc::BinOpc opc = arithmetic ? airbc::AShr : airbc::LShr;
    if (ve->kind != airbc::Type::Int || ve->n >= 32) return b.binop(opc, v, amt);
    auto *i32e = m.intTy(32);
    auto *fn = get_or_declare_intrinsic(m, arithmetic ? "air.extract_bits.s.i32" : "air.extract_bits.u.i32", i32e,
                                        {i32e, i32e, i32e}, false, false, false, &intrinsic_cache);
    auto scalar = [&](airbc::Value *sv, airbc::Value *sa) -> airbc::Value * {
      auto *off = resize_int(b, sa, i32e, /*is_signed=*/false);
      auto *cnt = b.binop(airbc::Sub, m.constInt(i32e, static_cast<int64_t>(ve->n)), off);
      auto *wide = b.call(fn, {resize_int(b, sv, i32e, arithmetic), off, cnt});
      return resize_int(b, wide, ve, /*is_signed=*/false);
    };
    if (v->type->kind != airbc::Type::Vector) return scalar(v, amt);
    airbc::Value *out = m.constUndef(v->type);
    for (unsigned l = 0; l < v->type->n; ++l) {
      auto *li = m.constInt(i32e, l);
      out = b.insertElement(out, scalar(b.extractElement(v, li), b.extractElement(amt, li)), li);
    }
    return out;
  };
  // Every OpUDiv / OpUMod goes through here. Apple's GPU compiler gets `C / d` and `C % d` wrong for a variable d when
  // the 32-bit dividend C folds to a constant >= 0xffffff80 (C rounds to 2^32 as a float; 0xffffffff % 7 gives 367,
  // -4u % 3 gives 147324948; found by the differential fuzzer, difffuzz.rs, and reproduced from MSL). Whether a
  // dividend folds is only known after mem2reg and the backend's own folding, so every 32-bit dividend that is not a
  // small literal is split in halves, which the compiler handles: q1 = (C >> 1) / d, r1 = C - 2 q1 d (< 2d, no wrap),
  // then q = 2 q1 + (r1 >= d) and r = r1 >= d ? r1 - d : r1. Exact for every d != 0 (d == 0 stays undefined). A
  // constant divisor keeps the plain instruction (the compiler multiplies by its reciprocal; not affected).
  auto udiv_urem = [&](airbc::Builder &b, bool rem, airbc::Value *a, airbc::Value *d) -> airbc::Value * {
    const airbc::BinOpc opc = rem ? airbc::URem : airbc::UDiv;
    airbc::Type *ae = ty_elem(a->type);
    if (ae->kind != airbc::Type::Int || ae->n != 32 || d->vk == airbc::Value::Const) return b.binop(opc, a, d);
    if (a->vk == airbc::Value::Const) {
      // A literal dividend below the threshold needs nothing.
      auto *ca = static_cast<airbc::Constant *>(a);
      auto big = [](const airbc::Constant *c) {
        return c->ck != airbc::Constant::Int || static_cast<uint32_t>(c->bits) >= 0xffffff80u;
      };
      bool any_big = ca->ck == airbc::Constant::Aggregate ? false : big(ca);
      if (ca->ck == airbc::Constant::Aggregate) {
        for (const auto *op : ca->ops) any_big = any_big || !op || big(op);
      }
      if (!any_big) return b.binop(opc, a, d);
    }
    auto splat = [&](int64_t k) -> airbc::Value * {
      airbc::Value *c = m.constInt(ae, k);
      if (a->type->kind != airbc::Type::Vector) return c;
      airbc::Value *v = m.constUndef(a->type);
      for (unsigned l = 0; l < a->type->n; ++l) v = b.insertElement(v, c, m.constInt(m.intTy(32), l));
      return v;
    };
    auto *q1x2 = b.binop(airbc::Shl, b.binop(airbc::UDiv, b.binop(airbc::LShr, a, splat(1)), d), splat(1));
    auto *r1 = b.binop(airbc::Sub, a, b.binop(airbc::Mul, q1x2, d));
    auto *ge = b.icmp(35 /*UGE*/, r1, d);
    if (rem) return b.select(ge, b.binop(airbc::Sub, r1, d), r1);
    return b.binop(airbc::Add, q1x2, b.select(ge, splat(1), splat(0)));
  };
  // Bit-field ops build shifts by `width - count` / `offset`; with Count == 0 (and so possibly Offset == width) those
  // shift by the full width, which is poison. SPIR-V defines Count == 0 as "Base unchanged" (insert) / "0" (extract),
  // so every bit-field lowering funnels its result through this select.
  auto guard_count_zero = [&](airbc::Builder &b, airbc::Value *vcnt, airbc::Value *when_zero, airbc::Value *val) -> airbc::Value * {
    auto *is_zero = b.icmp(32 /*EQ*/, vcnt, m.constNull(vcnt->type));
    return b.select(is_zero, when_zero, val);
  };

  // what an OpFunctionCall passes beside each argument's value: a combined image sampler's texture and sampler, as a value
  // (1: OpSampledImage, or an OpLoad of one) or as a pointer to the variable (2); 0 for any other argument.  Taken by the
  // callee's OpFunctionParameter: without it the callee's sample / OpImage / query of the parameter lost the sampler or the
  // image's type, and the shader fell back to .metal.
  std::vector<std::pair<int, std::pair<airbc::Value *, airbc::Value *>>> call_arg_sampled;
  auto lower_fn = [&](auto &self, uint32_t fid,
                      const std::vector<airbc::Value *> &call_args,
                      airbc::BasicBlock *start_bb,
                      airbc::BasicBlock *ret_cont_bb,
                      std::vector<std::pair<airbc::Value *, airbc::BasicBlock *>> *ret_vals,
                      int depth) -> int {
    if (depth > 16) { set_err(err_buf, err_cap, "OpFunctionCall recursion depth > 16"); return 2; }
    if (depth > 0 && ++total_inlines > 4096) { set_err(err_buf, err_cap, "OpFunctionCall inline budget exceeded"); return 2; }
    auto fit = spv_funcs.find(fid);
    if (fit == spv_funcs.end()) { set_err(err_buf, err_cap, "OpFunctionCall target not found"); return 2; }
    const auto &fspan = fit->second;
    const auto arg_sampled = std::move(call_arg_sampled);
    call_arg_sampled.clear();

    auto coord_matches = [&](airbc::Value *v, unsigned min_lanes, airbc::Type *elem_ty) -> bool {
      if (!v || !v->type || !elem_ty) return false;
      if (v->type == elem_ty) return min_lanes == 1;
      return v->type->kind == airbc::Type::Vector && v->type->elem == elem_ty && v->type->n >= min_lanes;
    };

    auto trim_coord = [&](airbc::Builder &tb, airbc::Value *v, unsigned n, airbc::Type *elem_ty) -> airbc::Value * {
      if (!v || !elem_ty) return v;
      if (n == 1) {
        return (v->type->kind == airbc::Type::Vector) ? tb.extractElement(v, m.constInt(i32, 0)) : v;
      }
      if (v->type->kind == airbc::Type::Vector && v->type->n == n) return v;
      if (v->type->kind == airbc::Type::Vector && v->type->n > n) {
        std::vector<airbc::Constant *> idxs;
        for (unsigned k = 0; k < n; ++k) idxs.push_back(m.constInt(i32, k));
        return tb.shuffleVector(v, v, m.constAggregate(m.vecTy(i32, n), std::move(idxs)));
      }
      airbc::Value *out = m.constNull(m.vecTy(elem_ty, n));
      if (v->type->kind == airbc::Type::Vector) {
        for (unsigned k = 0; k < std::min(n, v->type->n); ++k) {
          out = tb.insertElement(out, tb.extractElement(v, m.constInt(i32, k)), m.constInt(i32, k));
        }
      } else {
        out = tb.insertElement(out, v, m.constInt(i32, 0));
      }
      return out;
    };

    IdTable<airbc::BasicBlock *> blocks(spv_id_bound);
    IdTable<airbc::BasicBlock *> block_end_bb(spv_id_bound);
    IdTable<uint32_t> fn_val_tid(spv_id_bound);
    auto fn_is_i64_id = [&](uint32_t id) -> bool {
      uint32_t tid = 0;
      if (auto cit = consts.find(id); cit != consts.end()) tid = cit->second.type_id;
      else if (auto fit = fn_val_tid.find(id); fit != fn_val_tid.end()) tid = fit->second;
      if (tid == 0) return false;
      auto tit = types.find(tid);
      return tit != types.end() && tit->second.kind == SpvType::Int && tit->second.width == 64;
    };
    bool first_label = true;
    for (size_t k = fspan.start; k < fspan.end; ++k) {
      if (insns[k].wc >= 3 && spv_op_has_result(insns[k].op)) fn_val_tid[insns[k].w[2]] = insns[k].w[1];
      if (insns[k].op == OpLabel) {
        if (!need_wc(insns[k], 2)) return 1;
        uint32_t bid = insns[k].w[1];
        if (bid == 0 || bid >= spv_id_bound) {
          set_err(err_buf, err_cap, "invalid OpLabel block id");
          return 1;
        }
        if (first_label) {
          blocks[bid] = start_bb;
          first_label = false;
        } else {
          blocks[bid] = m.addBlock(cur_fn);
        }
        block_end_bb[bid] = blocks[bid];
      }
    }

    IdTable<airbc::Value *> values(spv_id_bound);
    std::unordered_map<uint32_t, std::vector<airbc::Value *>> composite_elems;
    IdTable<uint32_t> ptr_spv_elem_tid(spv_id_bound);
    std::unordered_map<uint32_t, airbc::Value *> res_array_elem_ptrs;
    std::unordered_map<uint32_t, airbc::Value *> res_array_buf_bias;
    std::unordered_map<airbc::Value *, airbc::Value *> tex_val_buf_bias;
    std::unordered_map<uint32_t, std::pair<airbc::Value *, airbc::Value *>> sampled_val_pairs;
    auto apply_buf_bias = [&](airbc::Builder &bb, airbc::Value *tex, airbc::Value *c1) -> airbc::Value * {
      auto bit = tex_val_buf_bias.find(tex);
      if (bit == tex_val_buf_bias.end() || !bit->second) return c1;
      auto *bv = bit->second;
      auto *mv = bb.binop(airbc::Add, c1, bv);
      return bb.select(bb.icmp(36 /*ULT*/, mv, bv), c1, mv);
    };
    IdTable<size_t> fn_insn_of(spv_id_bound);
    std::unordered_set<uint32_t> local_vars;
    std::unordered_map<uint32_t, std::pair<uint32_t, uint32_t>> var_last_store;
    std::unordered_map<uint32_t, std::pair<uint32_t, uint32_t>> load_var_gen;
    uint32_t fadd_store_gen = 0;
    auto apply_zsnap_list = [&](airbc::Builder &zb, airbc::Value *z_val, const std::vector<uint32_t> &xs) -> airbc::Value * {
      if (xs.empty() || !dm_zw) return z_val;
      auto *f32 = m.floatTy();
      auto *c_scale = m.constFloat(std::ldexp(1.0f, -20));
      for (uint32_t xv_id : xs) {
        auto xit = values.find(xv_id);
        if (xit == values.end() || !xit->second) {
          set_err(err_buf, err_cap, "dm_zsnap texture depth value not available at z read");
          return nullptr;
        }
        auto *d = xit->second;
        auto *z_i = zb.cast(airbc::BitCast, z_val, i32);
        auto *lo_f = zb.cast(airbc::BitCast, zb.binop(airbc::Sub, z_i, m.constInt(i32, 1)), f32);
        auto *lo = zb.binop(airbc::FSub, lo_f, zb.binop(airbc::FMul, dm_zw, c_scale, kFmfRelaxed), kFmfRelaxed);
        auto *c1 = zb.fcmp(2 /*OGT*/, z_val, m.constFloat(0.0f), airbc::FMF_Strict);
        auto *c2 = zb.fcmp(4 /*OLT*/, d, z_val, airbc::FMF_Strict);
        auto *c3 = zb.fcmp(3 /*OGE*/, d, lo, airbc::FMF_Strict);
        auto *cond = zb.binop(airbc::And, zb.binop(airbc::And, c1, c2), c3);
        z_val = zb.select(cond, d, z_val);
      }
      return z_val;
    };
    auto apply_zsnap = [&](airbc::Builder &zb, uint32_t res_id, airbc::Value *z_val) -> airbc::Value * {
      auto zit = zsnap_pairs.find(res_id);
      if (zit == zsnap_pairs.end() || !dm_zw) return z_val;
      return apply_zsnap_list(zb, z_val, zit->second);
    };
    std::unordered_map<uint32_t, airbc::Value *> zsnap_use_override;
    struct ImageTexelPtrInfo {
      airbc::Value *tex = nullptr;
      airbc::Value *coord = nullptr;
      airbc::Value *sample = nullptr;
      SpvType itype;
      bool is_signed = false;
      bool wide = false;  // texture<ulong>: the low or the high half of a 64-bit atomic
    };
    std::unordered_map<uint32_t, ImageTexelPtrInfo> image_texel_ptrs;
    // The images the module writes (a store or an atomic), by descriptor: only a read of one of these can come after a write of its own thread. A fence before
    // every read of an image that is only read costs two to three times the pass. An image that cannot be followed to its variable counts as any of them.
    // Looked for at the first read of a storage image (few shaders have one).
    std::unordered_map<uint32_t, uint32_t> image_id_var;
    std::unordered_set<uint64_t> images_written;
    bool unknown_image_written = false, image_writes_known = false;
    auto image_descriptor = [&](uint32_t id) -> std::optional<uint64_t> {
      auto at = image_id_var.find(id);
      auto var = global_vars.find(at == image_id_var.end() ? id : at->second);
      if (var == global_vars.end()) return std::nullopt;
      if (var->second.binding < 0) return (uint64_t{1} << 63) | var->first;
      return (static_cast<uint64_t>(static_cast<uint32_t>(var->second.set)) << 32) | static_cast<uint32_t>(var->second.binding);
    };
    auto find_image_writes = [&] {
      image_writes_known = true;
      if (std::none_of(insns.begin(), insns.end(), [](const auto &i) { return i.op == OpImageWrite || i.op == OpImageTexelPointer; })) return;
      for (const auto &i : insns) {
        if ((i.op == OpLoad || i.op == OpAccessChain || i.op == OpInBoundsAccessChain || i.op == OpCopyObject) && i.wc >= 4) {
          auto from = image_id_var.find(i.w[3]);
          const uint32_t root = from == image_id_var.end() ? i.w[3] : from->second;
          if (global_vars.count(root)) image_id_var[i.w[2]] = root;
        } else if ((i.op == OpImageWrite && i.wc >= 4) || (i.op == OpImageTexelPointer && i.wc >= 6)) {
          if (auto image = image_descriptor(i.w[i.op == OpImageWrite ? 1 : 3])) images_written.insert(*image);
          else unknown_image_written = true;
        }
      }
    };
    auto image_may_be_written = [&](uint32_t id) {
      if (!image_writes_known) find_image_writes();
      if (unknown_image_written) return true;
      auto image = image_descriptor(id);
      return image ? images_written.count(*image) != 0 : !images_written.empty();
    };
    struct ResArraySampledElem { airbc::Value *tex_ptr; airbc::Value *smp_ptr; uint32_t img_tid; };
    std::unordered_map<uint32_t, ResArraySampledElem> res_array_sampled_elems;
    struct PendingPhi {
      airbc::Instruction *phi;
      uint32_t dst_spv_bb_id;
      std::vector<std::pair<uint32_t, uint32_t>> incoming;
    };
    std::vector<PendingPhi> pending_phis;
    uint32_t cur_spv_bb_id = 0;
    std::unordered_map<uint64_t, airbc::BasicBlock *> kk9_edge_override;
    std::unordered_set<uint32_t> loop_merge_bbs;
    if (active_kk9 && subgroup_fns.count(fid)) {
      for (size_t k = fspan.start; k < fspan.end; ++k) {
        if (insns[k].op == OpLoopMerge && insns[k].wc >= 3) {
          loop_merge_bbs.insert(insns[k].w[1]);
        }
      }
    }
    enum class LoopGuardLoc { HeaderCond, ContCond, HeaderUncond };
    struct LoopGuardInfo {
      uint32_t site = 0;
      uint32_t merge_bb = 0;
      bool has_barrier = false;
      LoopGuardLoc loc = LoopGuardLoc::HeaderCond;
      airbc::Instruction *counter_alloca = nullptr;
    };
    std::unordered_map<uint32_t, LoopGuardInfo> loop_guard_at_bb;
    std::unordered_map<size_t, LoopGuardInfo> texel_cas_guards;  // instruction index of an OpAtomicCompareExchange on a texel: its retry is a loop of the text too
    std::unordered_map<uint32_t, std::vector<airbc::Instruction *>> barrier_reset_allocas;
    if (loop_arg_idx != UINT32_MAX) {
      struct SpvBbInfo {
        size_t start = 0;
        size_t end = 0;
        bool has_phi = false;
        uint16_t term_op = 0;
        size_t term_idx = 0;
        uint32_t merge_bb = 0;
        uint32_t cont_bb = 0;
        bool has_loop_merge = false;
        std::vector<uint32_t> succs;
      };
      std::unordered_map<uint32_t, SpvBbInfo> bb_info;
      std::vector<uint32_t> bb_order;
      uint32_t scan_bb = 0;
      for (size_t k = fspan.start; k < fspan.end; ++k) {
        const auto &iv = insns[k];
        if (iv.op == OpLabel) {
          scan_bb = iv.w[1];
          if (!bb_info.count(scan_bb)) bb_order.push_back(scan_bb);
          bb_info[scan_bb].start = k;
        } else if (scan_bb != 0) {
          auto &bi = bb_info[scan_bb];
          bi.end = k + 1;
          if (iv.op == OpPhi) bi.has_phi = true;
          if (iv.op == OpLoopMerge && iv.wc >= 3) {
            bi.has_loop_merge = true;
            bi.merge_bb = iv.w[1];
            bi.cont_bb = iv.w[2];
          }
          if (iv.op == OpBranch && iv.wc >= 2) {
            bi.term_op = iv.op; bi.term_idx = k; bi.succs.push_back(iv.w[1]);
          } else if (iv.op == OpBranchConditional && iv.wc >= 4) {
            bi.term_op = iv.op; bi.term_idx = k; bi.succs.push_back(iv.w[2]); bi.succs.push_back(iv.w[3]);
          } else if (iv.op == OpSwitch && iv.wc >= 3) {
            bi.term_op = iv.op; bi.term_idx = k; bi.succs.push_back(iv.w[2]);
            uint16_t step = fn_is_i64_id(iv.w[1]) ? 3 : 2;
            for (uint16_t j = 3; j + step - 1 < iv.wc; j += step) bi.succs.push_back(iv.w[j + step - 1]);
          } else if (iv.op == OpReturn || iv.op == OpReturnValue || iv.op == OpKill || iv.op == OpUnreachable) {
            bi.term_op = iv.op; bi.term_idx = k;
          }
        }
      }
      airbc::Instruction *fn_lg_alloca = nullptr;
      auto make_counter_alloca = [&]() -> airbc::Instruction * {
        airbc::Builder eb(m, entry_bb);
        auto *al = eb.allocaInst(i32, 4);
        entry_bb->insts.pop_back();
        hoisted_allocas.push_back(al);
        airbc::Builder sb(m, start_bb);
        sb.store(m.constInt(i32, 0), al, 4);
        return al;
      };
      // An execution barrier, as the text's guard sees one (cs.rs has_barrier): threads that wait for each other leave the loop together, so its guard has a counter of its own and does not read
      // the abort word. A fence is not one (OpMemoryBarrier, the translator's dmsh_tg_fence), and a loop taken for one by mistake is a loop nothing stops
      std::unordered_map<uint32_t, bool> fn_barrier_memo;
      std::unordered_set<uint32_t> fn_barrier_active;
      auto fn_contains_barrier = [&](auto &self_fb, uint32_t target_fid) -> bool {
        if (auto mit = fn_barrier_memo.find(target_fid); mit != fn_barrier_memo.end()) return mit->second;
        if (!fn_barrier_active.insert(target_fid).second) return false;
        bool found = false;
        if (auto fit = spv_funcs.find(target_fid); fit != spv_funcs.end()) {
          for (size_t kk = fit->second.start; kk < fit->second.end && !found; ++kk) {
            const auto &liv = insns[kk];
            if (liv.op == OpControlBarrier) {
              found = true;
            } else if (liv.op == OpFunctionCall && liv.wc >= 4) {
              if (self_fb(self_fb, liv.w[3])) found = true;
            }
          }
        }
        fn_barrier_active.erase(target_fid);
        fn_barrier_memo[target_fid] = found;
        return found;
      };
      std::unordered_set<uint32_t> texel_ptrs;
      for (size_t k = fspan.start; k < fspan.end; ++k)
        if (insns[k].op == OpImageTexelPointer) texel_ptrs.insert(insns[k].w[2]);
      for (uint32_t hdr_bb : bb_order) {
        const auto &hinfo = bb_info[hdr_bb];
        for (size_t k = hinfo.start; !texel_ptrs.empty() && k < hinfo.end; ++k) {
          if (insns[k].op != OpAtomicCompareExchange || !texel_ptrs.count(insns[k].w[3])) continue;
          if (!fn_lg_alloca) fn_lg_alloca = make_counter_alloca();
          LoopGuardInfo lgi;
          lgi.site = ++loop_site_counter;
          lgi.counter_alloca = fn_lg_alloca;
          texel_cas_guards[k] = lgi;
        }
        if (!hinfo.has_loop_merge) continue;
        bool has_bar = false;
        std::unordered_set<uint32_t> vis;
        std::vector<uint32_t> stack = {hdr_bb};
        while (!stack.empty()) {
          uint32_t cur = stack.back();
          stack.pop_back();
          if (cur == hinfo.merge_bb || !vis.insert(cur).second) continue;
          auto bit = bb_info.find(cur);
          if (bit == bb_info.end()) continue;
          for (size_t kk = bit->second.start; kk < bit->second.end; ++kk) {
            const auto &liv = insns[kk];
            if (liv.op == OpControlBarrier ||
                (liv.op == OpFunctionCall && liv.wc >= 4 && fn_contains_barrier(fn_contains_barrier, liv.w[3]))) {
              has_bar = true;
              break;
            }
          }
          if (has_bar) break;
          for (uint32_t s : bit->second.succs) {
            if (s != hinfo.merge_bb) stack.push_back(s);
          }
        }
        uint32_t guard_bb = 0;
        LoopGuardLoc gloc = LoopGuardLoc::HeaderCond;
        if (hinfo.term_op == OpBranchConditional && insns[hinfo.term_idx].wc >= 4 &&
            (insns[hinfo.term_idx].w[2] == hinfo.merge_bb || insns[hinfo.term_idx].w[3] == hinfo.merge_bb)) {
          guard_bb = hdr_bb;
          gloc = LoopGuardLoc::HeaderCond;
        } else if (bb_info.count(hinfo.cont_bb) && bb_info[hinfo.cont_bb].term_op == OpBranchConditional &&
                   insns[bb_info[hinfo.cont_bb].term_idx].wc >= 4 &&
                   ((insns[bb_info[hinfo.cont_bb].term_idx].w[2] == hdr_bb && insns[bb_info[hinfo.cont_bb].term_idx].w[3] == hinfo.merge_bb) ||
                    (insns[bb_info[hinfo.cont_bb].term_idx].w[3] == hdr_bb && insns[bb_info[hinfo.cont_bb].term_idx].w[2] == hinfo.merge_bb))) {
          guard_bb = hinfo.cont_bb;
          gloc = LoopGuardLoc::ContCond;
        } else if (bb_info.count(hinfo.merge_bb) && !bb_info[hinfo.merge_bb].has_phi) {
          guard_bb = hdr_bb;
          gloc = LoopGuardLoc::HeaderUncond;
        } else {
          set_err(err_buf, err_cap, "loop guard: unsupported loop with merge OpPhi");
          return 2;
        }
        airbc::Instruction *cal = nullptr;
        if (has_bar) {
          cal = make_counter_alloca();
          barrier_reset_allocas[hinfo.merge_bb].push_back(cal);
        } else {
          if (!fn_lg_alloca) fn_lg_alloca = make_counter_alloca();
          cal = fn_lg_alloca;
        }
        LoopGuardInfo lgi;
        lgi.site = ++loop_site_counter;
        lgi.merge_bb = hinfo.merge_bb;
        lgi.has_barrier = has_bar;
        lgi.loc = gloc;
        lgi.counter_alloca = cal;
        if (loop_guard_at_bb.count(guard_bb)) {
          set_err(err_buf, err_cap, "loop guard: multiple loops share guard block");
          return 2;
        }
        loop_guard_at_bb[guard_bb] = lgi;
      }
    }
    std::unordered_set<uint32_t> vp_bi_vec4_ptrs;
    std::unordered_set<uint32_t> vp_bi_scalar_ptrs;
    auto kk9_target = [&](uint32_t target_spv_bb) -> airbc::BasicBlock * {
      auto *tbb = blocks.count(target_spv_bb) ? blocks[target_spv_bb] : nullptr;
      if (!tbb || !loop_merge_bbs.count(target_spv_bb)) return tbb;
      uint64_t ek = (uint64_t(cur_spv_bb_id) << 32) | uint64_t(target_spv_bb);
      if (cur_spv_bb_id != 0 && kk9_edge_override.count(ek)) return kk9_edge_override[ek];
      auto *guard_bb = m.addBlock(cur_fn, "kk9_brk");
      auto *dead_bb = m.addBlock(cur_fn, "kk9_dead");
      airbc::Builder gb(m, guard_bb);
      auto *fn_mask = get_or_declare_intrinsic(m, "air.simd_active_threads_mask.i64", m.intTy(64), {}, false, false, true, &intrinsic_cache);
      auto *mask64 = gb.call(fn_mask, {});
      auto *nz = gb.icmp(33 /*NE*/, mask64, m.constInt(m.intTy(64), 0));
      gb.condBr(nz, tbb, dead_bb);
      airbc::Builder db(m, dead_bb);
      db.br(dead_bb);
      if (cur_spv_bb_id != 0) kk9_edge_override[ek] = guard_bb;
      return guard_bb;
    };

    auto get_val = [&](airbc::Builder &, uint32_t id) -> airbc::Value * {
      if (!zsnap_use_override.empty()) {
        auto oit = zsnap_use_override.find(id);
        if (oit != zsnap_use_override.end()) return oit->second;
      }
      auto it = values.find(id);
      if (it != values.end()) return it->second;
      auto git = global_values.find(id);
      if (git != global_values.end()) return git->second;
      if (in_allocas.count(id)) return in_allocas[id];
      if (out_allocas.count(id)) return out_allocas[id];
      return nullptr;
    };
    // An operand the handler cannot do without: an id the module never defined (or defined without a type) is
    // malformed input, reported by throwing SpvMalformed (the FFI entry points map it to status 3).
    auto need_val = [&](airbc::Builder &bb, uint32_t id) -> airbc::Value * {
      airbc::Value *v = get_val(bb, id);
      if (!v || !v->type) throw SpvMalformed("malformed SPIR-V: %" + std::to_string(id) + " used but not defined");
      return v;
    };
    auto get_bb = [&](uint32_t bid) -> airbc::BasicBlock * {
      auto bit = blocks.find(bid);
      return (bit != blocks.end()) ? bit->second : nullptr;
    };

    size_t param_idx = 0;
    airbc::BasicBlock *cur_bb = start_bb;
    airbc::Builder b(m, cur_bb);
    auto *i1 = m.intTy(1);
    std::vector<airbc::Instruction *> pending_barrier_resets;
    struct MatPtrInfo {
      airbc::Value *ptr = nullptr;
      SpvType::MatMemberLayout layout;
      uint32_t arr_consumed = 0;
    };
    struct RmColPtrInfo {
      airbc::Value *mat_ptr = nullptr;
      SpvType::MatMemberLayout layout;
      airbc::Value *col_idx = nullptr;
    };
    std::unordered_map<uint32_t, MatPtrInfo> mat_layout_ptrs;
    std::unordered_map<uint32_t, RmColPtrInfo> rm_col_ptrs;

    auto emit_loop_guard = [&](const LoopGuardInfo &lg) -> airbc::Value * {
      auto *n = b.load(i32, lg.counter_alloca, 4);
      auto *n1 = b.binop(airbc::Add, n, m.constInt(i32, 1));
      b.store(n1, lg.counter_alloca, 4);
      auto *under_cap = b.icmp(36 /*ULT*/, n1, m.constInt(i32, 262144));
      auto *cap_bb = m.addBlock(cur_fn, "lg_cap");
      auto *cap_eq_bb = m.addBlock(cur_fn, "lg_cap_eq");
      auto *ok_bb = lg.has_barrier ? nullptr : m.addBlock(cur_fn, "lg_ok");
      auto *abt_bb = lg.has_barrier ? nullptr : m.addBlock(cur_fn, "lg_abt");
      auto *join_bb = m.addBlock(cur_fn, "lg_join");
      auto *under_pred_bb = cur_bb;
      b.condBr(under_cap, lg.has_barrier ? join_bb : ok_bb, cap_bb);

      b.setInsertBlock(cap_bb);
      auto *is_exact = b.icmp(32 /*EQ*/, n1, m.constInt(i32, 262144));
      b.condBr(is_exact, cap_eq_bb, join_bb);

      b.setInsertBlock(cap_eq_bb);
      auto *dm_loop_ptr = cur_fn->args[loop_arg_idx];
      auto *hit_ptr = b.gep(dm_loop_state_ty, dm_loop_ptr, {m.constInt(i32, 0), m.constInt(i32, 1)}, true);
      auto *fn_amin = get_or_declare_intrinsic(m, "air.atomic.global.min.u.i32", i32, {hit_ptr->type, i32, i32, i32, i1}, false, false, true, &intrinsic_cache);
      b.call(fn_amin, {hit_ptr, m.constInt(i32, lg.site), m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(i1, 1)});
      auto *abt_ptr_ptr = b.gep(dm_loop_state_ty, dm_loop_ptr, {m.constInt(i32, 0), m.constInt(i32, 0)}, true);
      auto *abt_ptr = b.load(m.ptrTy(i32, 1), abt_ptr_ptr, 8);
      auto *fn_astore = get_or_declare_intrinsic(m, "air.atomic.global.store.i32", m.voidTy(), {abt_ptr->type, i32, i32, i32, i1}, false, false, true, &intrinsic_cache);
      b.call(fn_astore, {abt_ptr, m.constInt(i32, 1), m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(i1, 1)});
      b.br(join_bb);

      airbc::BasicBlock *abt_pred_bb = nullptr;
      airbc::Value *abt_ok = nullptr;
      if (!lg.has_barrier) {
        b.setInsertBlock(ok_bb);
        auto *tick = b.icmp(32 /*EQ*/, b.binop(airbc::And, n1, m.constInt(i32, 1023)), m.constInt(i32, 0));
        b.condBr(tick, abt_bb, join_bb);

        b.setInsertBlock(abt_bb);
        auto *dm_lp = cur_fn->args[loop_arg_idx];
        auto *ap_ptr = b.gep(dm_loop_state_ty, dm_lp, {m.constInt(i32, 0), m.constInt(i32, 0)}, true);
        auto *ap = b.load(m.ptrTy(i32, 1), ap_ptr, 8);
        auto *fn_aload = get_or_declare_intrinsic(m, "air.atomic.global.load.i32", i32, {ap->type, i32, i32, i1}, false, false, true, &intrinsic_cache);
        auto *abv = b.call(fn_aload, {ap, m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(i1, 1)});
        abt_ok = b.icmp(32 /*EQ*/, abv, m.constInt(i32, 0));
        abt_pred_bb = abt_bb;
        b.br(join_bb);
      }

      cur_bb = join_bb;
      if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
      b.setInsertBlock(join_bb);
      auto *phi = b.phi(i1, {});
      phi->ops.push_back(m.constInt(i1, 0)); phi->bbs.push_back(cap_bb);
      phi->ops.push_back(m.constInt(i1, 0)); phi->bbs.push_back(cap_eq_bb);
      if (lg.has_barrier) {
        phi->ops.push_back(m.constInt(i1, 1)); phi->bbs.push_back(under_pred_bb);
      } else {
        phi->ops.push_back(m.constInt(i1, 1)); phi->bbs.push_back(ok_bb);
        phi->ops.push_back(abt_ok);            phi->bbs.push_back(abt_pred_bb);
      }
      return phi;
    };

    std::unordered_set<uint32_t> safe_fadd_cas_ids;
    if (side.enable_atomic_fadd) {
      std::unordered_set<uint32_t> in_loop_bbs;
      std::unordered_map<uint32_t, std::vector<uint32_t>> f_succs;
      std::vector<std::pair<uint32_t, uint32_t>> loop_hdrs;
      uint32_t cur_lb = 0;
      for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
        const auto &liv = insns[kk];
        if (liv.op == OpLabel && liv.wc >= 2) { cur_lb = liv.w[1]; continue; }
        if (cur_lb == 0) continue;
        if (liv.op == OpLoopMerge && liv.wc >= 3) loop_hdrs.push_back({cur_lb, liv.w[1]});
        else if (liv.op == OpBranch && liv.wc >= 2) f_succs[cur_lb].push_back(liv.w[1]);
        else if (liv.op == OpBranchConditional && liv.wc >= 4) {
          f_succs[cur_lb].push_back(liv.w[2]);
          f_succs[cur_lb].push_back(liv.w[3]);
        } else if (liv.op == OpSwitch && liv.wc >= 3) {
          f_succs[cur_lb].push_back(liv.w[2]);
          uint16_t step = fn_is_i64_id(liv.w[1]) ? 3 : 2;
          for (uint16_t j = 3; j + step - 1 < liv.wc; j += step) f_succs[cur_lb].push_back(liv.w[j + step - 1]);
        }
      }
      for (auto [hdr, mrg] : loop_hdrs) {
        std::vector<uint32_t> st = {hdr};
        while (!st.empty()) {
          uint32_t cb = st.back(); st.pop_back();
          if (cb == mrg || !in_loop_bbs.insert(cb).second) continue;
          for (uint32_t nb : f_succs[cb]) if (nb != mrg) st.push_back(nb);
        }
      }
      // Check each OpAtomicCompareExchange result: safe iff inside a loop and every use of res_id is an equality compare against its cmp operand that directly controls a loop exit/continue OpBranchConditional.
      std::unordered_map<uint32_t, uint32_t> cas_cmp;
      uint32_t cb_scan = 0;
      std::unordered_set<uint32_t> fn_vars;   // OpVariable %type %id Function
      for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
        const auto &liv = insns[kk];
        if (liv.op == OpLabel && liv.wc >= 2) { cb_scan = liv.w[1]; continue; }
        if (liv.op == OpVariable && liv.wc >= 4 && liv.w[3] == 7) fn_vars.insert(liv.w[2]);
        if (liv.op == OpAtomicCompareExchange && liv.wc >= 9 && in_loop_bbs.count(cb_scan)) {
          cas_cmp[liv.w[2]] = liv.w[8];
          safe_fadd_cas_ids.insert(liv.w[2]);
        }
      }
      if (!safe_fadd_cas_ids.empty()) {
        std::unordered_set<uint32_t> cas_store_vars;
        std::unordered_map<uint32_t, uint32_t> cmp_cond_to_cas;
        for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
          const auto &liv = insns[kk];
          if (liv.op == OpLine || liv.op == OpNoLine || liv.op == OpModuleProcessed ||
              (liv.op == OpExtInst && liv.wc >= 4 && non_semantic_ext_ids.count(liv.w[3]))) continue;
          uint16_t start_op = (liv.op == OpExtInst) ? 5 : (liv.op == OpStore || liv.op == OpImageWrite || liv.op == OpAtomicStore || liv.op == OpBranchConditional || liv.op == OpSwitch || liv.op == OpReturnValue) ? 1 : (spv_op_has_result(liv.op) ? 3 : 1);
          if (liv.op == OpBranch) start_op = 1;
          uint16_t end_op = liv.wc;
          if (liv.op == OpVectorShuffle || liv.op == OpCompositeInsert) end_op = std::min<uint16_t>(liv.wc, 5);
          for (uint16_t j = start_op; j < end_op; ++j) {
            if (liv.op == OpPhi && (j % 2 == 0)) continue;
            uint32_t u = liv.w[j];
            auto cit = cas_cmp.find(u);
            if (cit == cas_cmp.end()) continue;
            bool ok_use = ((liv.op == OpIEqual || liv.op == OpINotEqual) && liv.wc >= 5 &&
                           ((liv.w[3] == u && liv.w[4] == cit->second) || (liv.w[4] == u && liv.w[3] == cit->second)));
            if (ok_use) {
              cmp_cond_to_cas[liv.w[2]] = u;
            } else if (liv.op == OpStore && liv.wc >= 3 && liv.w[2] == u && fn_vars.count(liv.w[1])) {   // a local only: a store anywhere else is a use of the old value
              cas_store_vars.insert(liv.w[1]);
              ok_use = true;
            }
            if (!ok_use) safe_fadd_cas_ids.erase(u);
          }
        }
        if (!cmp_cond_to_cas.empty()) {
          std::unordered_set<uint32_t> cond_used_in_loop_br;
          uint32_t cb_c = 0;
          for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
            const auto &liv = insns[kk];
            if (liv.op == OpLabel && liv.wc >= 2) { cb_c = liv.w[1]; continue; }
            if (liv.op == OpLine || liv.op == OpNoLine || liv.op == OpModuleProcessed ||
                (liv.op == OpExtInst && liv.wc >= 4 && non_semantic_ext_ids.count(liv.w[3]))) continue;
            uint16_t start_op = (liv.op == OpExtInst) ? 5 : (liv.op == OpStore || liv.op == OpImageWrite || liv.op == OpAtomicStore || liv.op == OpBranchConditional || liv.op == OpSwitch || liv.op == OpReturnValue) ? 1 : (spv_op_has_result(liv.op) ? 3 : 1);
            if (liv.op == OpBranch) start_op = 1;
            uint16_t end_op = liv.wc;
            if (liv.op == OpVectorShuffle || liv.op == OpCompositeInsert) end_op = std::min<uint16_t>(liv.wc, 5);
            for (uint16_t j = start_op; j < end_op; ++j) {
              if (liv.op == OpPhi && (j % 2 == 0)) continue;
              auto ccit = cmp_cond_to_cas.find(liv.w[j]);
              if (ccit == cmp_cond_to_cas.end()) continue;
              bool is_loop_br = (liv.op == OpBranchConditional && liv.wc >= 4 && j == 1 &&
                                 in_loop_bbs.count(cb_c) &&
                                 (in_loop_bbs.count(liv.w[2]) != in_loop_bbs.count(liv.w[3])));
              if (is_loop_br) {
                cond_used_in_loop_br.insert(liv.w[j]);
              } else {
                safe_fadd_cas_ids.erase(ccit->second);
              }
            }
          }
          for (const auto &[cond_id, cas_id] : cmp_cond_to_cas) {
            if (!cond_used_in_loop_br.count(cond_id)) safe_fadd_cas_ids.erase(cas_id);
          }
        }
        if (!cas_store_vars.empty()) {
          std::unordered_set<uint32_t> escaped_vars;
          for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
            const auto &liv = insns[kk];
            if (liv.op == OpLoad && liv.wc >= 4 && cas_store_vars.count(liv.w[3])) {
              escaped_vars.insert(liv.w[3]);
            }
          }
          if (!escaped_vars.empty()) {
            for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
              const auto &liv = insns[kk];
              if (liv.op == OpStore && liv.wc >= 3 && escaped_vars.count(liv.w[1])) {
                safe_fadd_cas_ids.erase(liv.w[2]);
              }
            }
          }
        }
      }
    }

    // Precompute texture coord uniqueness and screen_uv presence for FetchCallKind::Tiled before lowering
    auto fetch_tex_name_matches = [](const std::string &got, const char *allowed) -> bool {
      if (!allowed || !*allowed) return false;
      std::string s(allowed);
      size_t pos = 0;
      while (pos <= s.size()) {
        size_t comma = s.find(',', pos);
        std::string tok = (comma == std::string::npos) ? s.substr(pos) : s.substr(pos, comma - pos);
        if (tok == got) return true;
        if (comma == std::string::npos) break;
        pos = comma + 1;
      }
      return false;
    };
    std::unordered_set<std::string> tiled_ambiguous_tex_names;
    std::unordered_set<std::string> tex_has_screen_uv_sample;
    if (side.mode == SideMode::Fetch && depth == 0 && side.fetch_call_count > 0) {
      std::unordered_map<uint32_t, std::string> pre_id_to_tex_name;
      std::unordered_map<uint32_t, std::string> pre_id_to_smp_name;
      std::unordered_set<uint32_t> pre_id_is_2d_plain;
      for (int pass = 0; pass < 2; ++pass) {
        for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
          const auto &oiv = insns[kk];
          if (oiv.op == OpLoad && oiv.wc >= 4) {
            auto gvit = global_vars.find(oiv.w[3]);
            if (gvit != global_vars.end()) {
              const auto &pt = types[gvit->second.pointee_type_id];
              if (pt.kind == SpvType::Image) {
                pre_id_to_tex_name[oiv.w[2]] = gvit->second.name;
                if (pt.image_dim == Dim_2D && !pt.image_depth && !pt.image_arrayed && !pt.image_ms && pt.image_sampled == 1) {
                  pre_id_is_2d_plain.insert(oiv.w[2]);
                }
              } else if (pt.kind == SpvType::Sampler) {
                pre_id_to_smp_name[oiv.w[2]] = gvit->second.name;
              } else if (pt.kind == SpvType::SampledImage) {
                pre_id_to_tex_name[oiv.w[2]] = gvit->second.name;
                pre_id_to_smp_name[oiv.w[2]] = gvit->second.name + "Smplr";
                auto eit = types.find(pt.elem_id);
                if (eit != types.end() && eit->second.image_dim == Dim_2D && !eit->second.image_depth &&
                    !eit->second.image_arrayed && !eit->second.image_ms && eit->second.image_sampled == 1) {
                  pre_id_is_2d_plain.insert(oiv.w[2]);
                }
              }
            }
          } else if (oiv.op == OpSampledImage && oiv.wc >= 5) {
            auto tit = pre_id_to_tex_name.find(oiv.w[3]);
            if (tit != pre_id_to_tex_name.end()) pre_id_to_tex_name[oiv.w[2]] = tit->second;
            auto sit = pre_id_to_smp_name.find(oiv.w[4]);
            if (sit != pre_id_to_smp_name.end()) pre_id_to_smp_name[oiv.w[2]] = sit->second;
            if (pre_id_is_2d_plain.count(oiv.w[3])) pre_id_is_2d_plain.insert(oiv.w[2]);
          } else if (oiv.op == OpCopyObject && oiv.wc >= 4) {
            auto tit = pre_id_to_tex_name.find(oiv.w[3]);
            if (tit != pre_id_to_tex_name.end()) pre_id_to_tex_name[oiv.w[2]] = tit->second;
            auto sit = pre_id_to_smp_name.find(oiv.w[3]);
            if (sit != pre_id_to_smp_name.end()) pre_id_to_smp_name[oiv.w[2]] = sit->second;
            if (pre_id_is_2d_plain.count(oiv.w[3])) pre_id_is_2d_plain.insert(oiv.w[2]);
          }
        }
      }
      std::unordered_map<std::string, uint32_t> tex_first_coord;
      for (size_t kk = fspan.start; kk < fspan.end; ++kk) {
        const auto &oiv = insns[kk];
        if (oiv.op == OpImageSampleImplicitLod && oiv.wc >= 5) {
          // Only plain samples (no Bias/Lod/Grad/ConstOffset/Offset/MinLod) are eligible for fetch rewrite.
          if (oiv.wc > 5 && (oiv.w[5] & 0x9Fu) != 0) continue;
          auto tit = pre_id_to_tex_name.find(oiv.w[3]);
          auto sit = pre_id_to_smp_name.find(oiv.w[3]);
          if (tit == pre_id_to_tex_name.end() || sit == pre_id_to_smp_name.end() ||
              !pre_id_is_2d_plain.count(oiv.w[3]) || sit->second != tit->second + "Smplr") {
            continue;
          }
          uint32_t cid = oiv.w[4];
          // Sites matching an explicit Varying/Proj/FragPos FetchCall do not participate in Tiled ambiguity.
          bool matched_non_tiled = false;
          if (spv_coord_info.count(cid)) {
            const auto &ci = spv_coord_info[cid];
            for (size_t fi = 0; fi < side.fetch_call_count; ++fi) {
              const auto &fc_req = side.fetch_calls[fi];
              if (fc_req.fc >= fx_vals.size() || fc_req.kind == 3) continue;
              bool match = (fetch_tex_name_matches(tit->second, fc_req.tex_name) && ci.kind == fc_req.kind);
              if (match && (ci.kind == 0 || ci.kind == 1)) match = (ci.varying_locn == fc_req.varying_locn);
              else if (match && ci.kind == 2) {
                for (int p = 0; p < 6; ++p) if (ci.frag_pos[p] != fc_req.frag_pos[p]) match = false;
              }
              if (match) { matched_non_tiled = true; break; }
            }
          }
          if (matched_non_tiled) continue;
          if (spv_screen_uv.count(cid)) {
            tex_has_screen_uv_sample.insert(tit->second);
          }
          auto [it, inserted] = tex_first_coord.emplace(tit->second, cid);
          if (!inserted && it->second != cid) {
            tiled_ambiguous_tex_names.insert(tit->second);
          }
        }
      }
    }
    for (size_t k = fspan.start; k < fspan.end; ++k) {
      spirv2air::budget_tick();
      const auto &iv = insns[k];
      if (iv.wc >= 3 && spv_op_has_result(iv.op)) {
        fn_insn_of[iv.w[2]] = k;
      }
      if (!pending_barrier_resets.empty() && iv.op != OpPhi && iv.op != OpLabel && iv.op != OpLine && iv.op != OpNoLine &&
          iv.op != OpModuleProcessed && !(iv.op == OpExtInst && iv.wc >= 4 && non_semantic_ext_ids.count(iv.w[3]))) {
        for (auto *al : pending_barrier_resets) b.store(m.constInt(i32, 0), al, 4);
        pending_barrier_resets.clear();
      }
      if (!zsnap_use_override.empty()) zsnap_use_override.clear();
      if (depth == 0 && !zsnap_use_pairs.empty()) {
        auto uit = zsnap_use_pairs.find(k);
        if (uit != zsnap_use_pairs.end()) {
          for (const auto &[zv_id, xlist] : uit->second) {
            auto vit = values.find(zv_id);
            if (vit == values.end() || !vit->second) {
              set_err(err_buf, err_cap, "dm_zsnap FragCoord.z value not available at use site");
              return 3;
            }
            auto *snapped = apply_zsnap_list(b, vit->second, xlist);
            if (!snapped) return 3;
            zsnap_use_override[zv_id] = snapped;
          }
        }
      }
      switch (iv.op) {
        case OpFunctionParameter: {
          {
            const uint32_t pid = iv.w[2];
            const int kind = param_idx < arg_sampled.size() ? arg_sampled[param_idx].first : 0;
            // a parameter id is the same at every inline of its function: what an earlier call passed is not kept
            sampled_var_pairs.erase(pid);
            if (kind == 1) sampled_val_pairs[pid] = arg_sampled[param_idx].second;
            if (kind == 2) sampled_var_pairs[pid] = arg_sampled[param_idx].second;
          }
          if (param_idx < call_args.size()) values[iv.w[2]] = call_args[param_idx++];
          // a pointer parameter's pointee, so that access chains through it map struct members past layout padding
          if (types.count(iv.w[1]) && types[iv.w[1]].kind == SpvType::Pointer) ptr_spv_elem_tid[iv.w[2]] = types[iv.w[1]].elem_id;
          break;
        }
        case OpLabel:
          cur_spv_bb_id = iv.w[1];
          cur_bb = blocks[iv.w[1]];
          block_end_bb[cur_spv_bb_id] = cur_bb;
          b.setInsertBlock(cur_bb);
          var_last_store.clear();
          load_var_gen.clear();
          if (auto rit = barrier_reset_allocas.find(cur_spv_bb_id); rit != barrier_reset_allocas.end()) {
            pending_barrier_resets = rit->second;
          }
          break;
        case OpSelectionMerge:
        case OpLoopMerge:
        case OpNop:
        case OpLine:
        case OpNoLine:
        case OpModuleProcessed:
          break;
        case OpUndef: {
          auto tit = types.find(iv.w[1]);
          if (tit == types.end() || !tit->second.air_ty || tit->second.kind == SpvType::Void ||
              tit->second.kind == SpvType::Pointer || tit->second.kind == SpvType::Image ||
              tit->second.kind == SpvType::Sampler || tit->second.kind == SpvType::SampledImage ||
              tit->second.kind == SpvType::Function) {
            set_err(err_buf, err_cap, "unsupported OpUndef type");
            return 2;
          }
          values[iv.w[2]] = m.constUndef(tit->second.air_ty);
          break;
        }
        case OpVariable: {
          if (!need_wc(iv, 4)) return 1;
          uint32_t pty = iv.w[1], vid = iv.w[2];
          local_vars.insert(vid);
          auto *ety = types[types[pty].elem_id].air_ty;
          if (!ety) { set_err(err_buf, err_cap, "OpVariable missing pointee type"); return 2; }
          airbc::Instruction *al = nullptr;
          if (cur_bb == entry_bb && depth == 0) {
            al = b.allocaInst(ety, 16);
          } else {
            airbc::Builder eb(m, entry_bb);
            al = eb.allocaInst(ety, 16);
            entry_bb->insts.pop_back();
            hoisted_allocas.push_back(al);
          }
          values[vid] = al;
          if (iv.wc >= 5) {
            auto *init_v = get_val(b, iv.w[4]);
            if (!init_v) { set_err(err_buf, err_cap, "OpVariable missing initializer"); return 2; }
            b.store(init_v, al, air_natural_align(ety));
          }
          ptr_spv_elem_tid[vid] = types[pty].elem_id;
          break;
        }
        case OpPhi: {
          if (!need_wc(iv, 3)) return 1;
          uint32_t ty_id = iv.w[1], res_id = iv.w[2];
          auto *phi_ty = types[ty_id].air_ty;
          if (!phi_ty) { set_err(err_buf, err_cap, "OpPhi missing type"); return 3; }
          auto *phi = b.phi(phi_ty, {});
          PendingPhi pp{phi, cur_spv_bb_id, {}};
          for (uint16_t j = 3; j + 1 < iv.wc; j += 2) {
            pp.incoming.push_back({iv.w[j], iv.w[j + 1]});
          }
          pending_phis.push_back(std::move(pp));
          values[res_id] = phi;
          break;
        }
        case OpFunctionCall: {
          if (!need_wc(iv, 4)) return 1;
          uint32_t ret_tid = iv.w[1], res_id = iv.w[2], callee_id = iv.w[3];
          if (has_name_eq(names, callee_id, "dmsh_tg_fence")) {
            auto *fn_f = get_or_declare_intrinsic(m, "air.atomic.fence", m.voidTy(), {i32, i32, i32}, false, false, true, &intrinsic_cache);
            // mem_device | mem_threadgroup: with mem_threadgroup alone Apple's compiler emits no instruction on the M1, M2 and A14 to A16 (the engine's TG_FENCE, which
            // the `.metal` path writes)
            b.call(fn_f, {m.constInt(i32, 3), m.constInt(i32, 5), m.constInt(i32, 4)});
            break;
          }
          if (int ss_bits = match_dmsh_shared_store_bits(names, callee_id); ss_bits != 0) {
            if ((iv.wc != 6 && iv.wc != 7) || types[ret_tid].kind != SpvType::Void) {
              set_err(err_buf, err_cap, "dmsh_shared_store: unexpected call signature");
              return 2;
            }
            auto load_i32_arg = [&](uint32_t aid) -> airbc::Value * {
              auto *v = get_val(b, aid);
              if (!v) return nullptr;
              if (v->type->kind == airbc::Type::Pointer && v->type->elem == i32) {
                return b.load(i32, v, 4);
              }
              return (v->type == i32) ? v : nullptr;
            };
            auto *off = load_i32_arg(iv.w[4]);
            auto *val = load_i32_arg(iv.w[5]);
            airbc::Value *mem = nullptr;
            if (iv.wc == 7) {
              mem = get_val(b, iv.w[6]);
            } else {
              uint32_t gvid = resolve_dmsh_shared_store_global(callee_id);
              if (gvid == 0) {
                set_err(err_buf, err_cap, "dmsh_shared_store: cannot uniquely resolve target shared global");
                return 2;
              }
              mem = get_val(b, gvid);
            }
            if (!off || !val || !mem || mem->type->kind != airbc::Type::Pointer ||
                (mem->type->n != 3 && mem->type->n != 1)) {
              set_err(err_buf, err_cap, "dmsh_shared_store: unexpected argument types or address space");
              return 2;
            }
            unsigned as = mem->type->n;
            if (ss_bits == 8) {
              auto *p8 = b.cast(airbc::BitCast, mem, m.ptrTy(m.intTy(8), as));
              auto *idx64 = b.cast(airbc::ZExt, off, m.intTy(64));
              auto *dst = b.gep(m.intTy(8), p8, {idx64}, true);
              b.store(b.cast(airbc::Trunc, val, m.intTy(8)), dst, 1);
            } else {
              auto *p16 = b.cast(airbc::BitCast, mem, m.ptrTy(m.intTy(16), as));
              auto *idx64 = b.cast(airbc::ZExt, b.binop(airbc::LShr, off, m.constInt(i32, 1)), m.intTy(64));
              auto *dst = b.gep(m.intTy(16), p16, {idx64}, true);
              b.store(b.cast(airbc::Trunc, val, m.intTy(16)), dst, 2);
            }
            break;
          }
          std::vector<airbc::Value *> cargs;
          std::vector<std::pair<int, std::pair<airbc::Value *, airbc::Value *>>> csampled;
          for (uint16_t j = 4; j < iv.wc; ++j) {
            if (pool_vars.count(iv.w[j]) ||
                (res_array_vars.count(iv.w[j]) && pool_vars.count(res_array_vars[iv.w[j]]->id))) {
              set_err(err_buf, err_cap, "passing spvPool_ to helper function not supported");
              return 2;
            }
            if (mat_layout_ptrs.count(iv.w[j]) || rm_col_ptrs.count(iv.w[j])) {
              set_err(err_buf, err_cap, "passing custom-layout matrix pointer to helper function not supported");
              return 2;
            }
            const uint32_t aid = iv.w[j];
            std::pair<int, std::pair<airbc::Value *, airbc::Value *>> side{0, {nullptr, nullptr}};
            if (sampled_images.count(aid)) {
              side = {1, {need_val(b, sampled_images[aid].first), need_val(b, sampled_images[aid].second)}};
            } else if (sampled_val_pairs.count(aid)) {
              side = {1, sampled_val_pairs[aid]};
            } else if (sampled_var_pairs.count(aid)) {
              side = {2, sampled_var_pairs[aid]};
            }
            auto *ca = get_val(b, aid);
            // a combined image sampler is passed as its texture (an OpSampledImage has no value of its own)
            if (!ca && side.first != 0) ca = side.second.first;
            if (!ca) { set_err(err_buf, err_cap, "OpFunctionCall missing arg"); return 3; }
            cargs.push_back(ca);
            csampled.push_back(side);
          }
          call_arg_sampled = std::move(csampled);
          ++inline_uid;
          auto *cont_bb = m.addBlock(cur_fn);
          std::vector<std::pair<airbc::Value *, airbc::BasicBlock *>> crets;
          auto *callee_bb = cur_bb;
          if (sparse_off && is_sparse_storage_helper(names, callee_id)) {
            // as steps::sparse_storage_inline: a load gives its last argument, what the buffer itself gave, an address 0
            callee_bb = m.addBlock(cur_fn);
            b.condBr(sparse_off, cont_bb, callee_bb);
            if (types[ret_tid].kind != SpvType::Void)
              crets.push_back({cargs.size() >= 4 && cargs.back()->type == types[ret_tid].air_ty ? cargs.back()
                                                                                               : m.constNull(types[ret_tid].air_ty),
                               cur_bb});
          }
          int rc = self(self, callee_id, cargs, callee_bb, cont_bb, &crets, depth + 1);
          if (rc != 0) return rc;
          cur_bb = cont_bb;
          if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
          b.setInsertBlock(cont_bb);
          if (types[ret_tid].kind != SpvType::Void && !crets.empty()) {
            if (crets.size() == 1) {
              values[res_id] = crets[0].first;
            } else {
              auto *phi = b.phi(types[ret_tid].air_ty, {});
              for (auto &[rv, rbb] : crets) {
                phi->ops.push_back(rv);
                phi->bbs.push_back(rbb);
              }
              values[res_id] = phi;
            }
          }
          break;
        }
        case OpLoad: {
          uint32_t ty_id = iv.w[1], res_id = iv.w[2], ptr_id = iv.w[3];
          if (types.count(ty_id) && types[ty_id].stride_wrapped) {
            set_err(err_buf, err_cap, "direct OpLoad of stride-wrapped array not supported");
            return 2;
          }
          if (types.count(ty_id) && !types[ty_id].member_mat_layouts.empty()) {
            set_err(err_buf, err_cap, "whole OpLoad of struct with custom matrix layout not supported");
            return 2;
          }
          if (mat_layout_ptrs.count(ptr_id)) {
            const auto &mp = mat_layout_ptrs[ptr_id];
            if (mp.arr_consumed != mp.layout.arr_level_wrapped.size()) {
              set_err(err_buf, err_cap, "whole OpLoad of custom-layout matrix array not supported");
              return 2;
            }
            const auto &ml = mp.layout;
            auto *spv_mat_ty = types[ty_id].air_ty;
            if (!spv_mat_ty || spv_mat_ty->kind != airbc::Type::Array || !spv_mat_ty->elem || spv_mat_ty->elem->kind != airbc::Type::Vector) {
              set_err(err_buf, err_cap, "OpLoad custom matrix result type mismatch");
              return 3;
            }
            std::vector<airbc::Value *> maj(ml.major_count);
            uint32_t m_align = air_natural_align(ml.major_vec_ty);
            for (uint32_t k = 0; k < ml.major_count; ++k) {
              std::vector<airbc::Value *> gidxs = {m.constInt(i32, 0), m.constInt(i32, k)};
              if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
              auto *vp = b.gep(ml.mem_mat_ty, mp.ptr, gidxs, true);
              maj[k] = b.load(ml.major_vec_ty, vp, m_align, "", volatile_ubo_loads.count(res_id) > 0);
            }
            airbc::Value *out_mat = m.constUndef(spv_mat_ty);
            if (!ml.row_major) {
              for (uint32_t c = 0; c < ml.major_count; ++c) {
                out_mat = b.insertValue(out_mat, maj[c], {c});
              }
            } else {
              uint32_t ncols = spv_mat_ty->n, nrows = spv_mat_ty->elem->n;
              for (uint32_t c = 0; c < ncols; ++c) {
                airbc::Value *col_v = m.constUndef(spv_mat_ty->elem);
                for (uint32_t r = 0; r < nrows; ++r) {
                  auto *el = b.extractElement(maj[r], m.constInt(i32, c));
                  col_v = b.insertElement(col_v, el, m.constInt(i32, r));
                }
                out_mat = b.insertValue(out_mat, col_v, {c});
              }
            }
            values[res_id] = out_mat;
            break;
          }
          if (rm_col_ptrs.count(ptr_id)) {
            const auto &rcp = rm_col_ptrs[ptr_id];
            const auto &ml = rcp.layout;
            auto *col_ty = types[ty_id].air_ty;
            if (!col_ty || col_ty->kind != airbc::Type::Vector || col_ty->n != ml.major_count) {
              set_err(err_buf, err_cap, "OpLoad RowMajor column result type mismatch");
              return 3;
            }
            airbc::Value *col_v = m.constUndef(col_ty);
            uint32_t e_align = air_natural_align(col_ty->elem);
            for (uint32_t r = 0; r < ml.major_count; ++r) {
              std::vector<airbc::Value *> gidxs = {m.constInt(i32, 0), m.constInt(i32, r)};
              if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
              gidxs.push_back(rcp.col_idx);
              auto *ep = b.gep(ml.mem_mat_ty, rcp.mat_ptr, gidxs, true);
              auto *ev = b.load(col_ty->elem, ep, e_align);
              col_v = b.insertElement(col_v, ev, m.constInt(i32, r));
            }
            values[res_id] = col_v;
            break;
          }
          if (synth_bi_arg_idx >= 0 && vp_bi_scalar_ptrs.count(ptr_id)) {
            airbc::Value *bi_u = cur_fn->args[synth_bi_arg_idx];
            auto *lty = types[ty_id].air_ty;
            values[res_id] = (lty && lty->kind == airbc::Type::Float) ? static_cast<airbc::Value *>(b.cast(airbc::BitCast, bi_u, lty)) : bi_u;
          } else if (helper_invoc_var_ids.count(ptr_id) && fn_helper_invoc) {
            values[res_id] = b.call(fn_helper_invoc, {});
          } else if (in_allocas.count(ptr_id)) {
            values[res_id] = b.load(types[ty_id].air_ty, in_allocas[ptr_id], 16);
          } else if (out_allocas.count(ptr_id)) {
            values[res_id] = b.load(types[ty_id].air_ty, out_allocas[ptr_id], 16);
          } else if (sampled_var_pairs.count(ptr_id)) {
            auto [tv, sv] = sampled_var_pairs[ptr_id];
            sampled_val_pairs[res_id] = {tv, sv};
            values[res_id] = tv;
          } else if (res_array_sampled_elems.count(ptr_id)) {
            auto [gt, gs, img_tid] = res_array_sampled_elems[ptr_id];
            auto *tv = b.load(types[img_tid].air_ty, gt, 8);
            auto *sv = gs ? b.load(samp_ptr_ty, gs, 8) : nullptr;
            image_val_types[tv] = types[img_tid];
            if (res_array_buf_bias.count(ptr_id)) {
              tex_val_buf_bias[tv] = res_array_buf_bias[ptr_id];
              res_array_buf_bias[res_id] = res_array_buf_bias[ptr_id];
            }
            sampled_val_pairs[res_id] = {tv, sv};
            values[res_id] = tv;
          } else if (global_vars.count(ptr_id) &&
                     (types[global_vars[ptr_id].pointee_type_id].kind == SpvType::Image ||
                      types[global_vars[ptr_id].pointee_type_id].kind == SpvType::Sampler)) {
            values[res_id] = get_val(b, ptr_id);
          } else if (types.count(ty_id) && (types[ty_id].kind == SpvType::Image || types[ty_id].kind == SpvType::Sampler) &&
                     !res_array_elem_ptrs.count(ptr_id) && get_val(b, ptr_id) && get_val(b, ptr_id)->type == types[ty_id].air_ty) {
            // an image / sampler pointer passed to a function: the caller passed the texture or sampler itself
            values[res_id] = get_val(b, ptr_id);
          } else if (res_array_elem_ptrs.count(ptr_id)) {
            auto *p = res_array_elem_ptrs[ptr_id];
            auto *lv = b.load(types[ty_id].air_ty, p, 8);
            if (types[ty_id].kind == SpvType::Image) image_val_types[lv] = types[ty_id];
            if (res_array_buf_bias.count(ptr_id)) {
              tex_val_buf_bias[lv] = res_array_buf_bias[ptr_id];
              res_array_buf_bias[res_id] = res_array_buf_bias[ptr_id];
            }
            values[res_id] = lv;
          } else {
            auto *p = get_val(b, ptr_id);
            if (!p || p->type->kind != airbc::Type::Pointer) { set_err(err_buf, err_cap, "OpLoad missing pointer"); return 3; }
            auto *lty = types[ty_id].air_ty;
            auto *lv = b.load(lty, p, air_natural_align(lty), "", volatile_ubo_loads.count(res_id) > 0);
            if (synth_bi_arg_idx >= 0 && vp_bi_vec4_ptrs.count(ptr_id) && lty && lty->kind == airbc::Type::Vector && lty->n == 4) {
              auto *bi_f = b.cast(airbc::BitCast, cur_fn->args[synth_bi_arg_idx], m.floatTy());
              lv = b.insertElement(lv, bi_f, m.constInt(i32, 1));
            }
            values[res_id] = lv;
          }
          if (local_vars.count(ptr_id)) {
            uint32_t gen = var_last_store.count(ptr_id) ? var_last_store[ptr_id].second : 0u;
            load_var_gen[res_id] = {ptr_id, gen};
          }
          if (depth == 0 && values.count(res_id)) {
            auto *snapped = apply_zsnap(b, res_id, values[res_id]);
            if (!snapped) return 3;
            values[res_id] = snapped;
          }
          break;
        }
        case OpStore: {
          uint32_t ptr_id = iv.w[1], val_id = iv.w[2];
          if (local_vars.count(ptr_id)) {
            var_last_store[ptr_id] = {val_id, ++fadd_store_gen};
          }
          auto *v = get_val(b, val_id);
          if (!v) { set_err(err_buf, err_cap, "OpStore missing value"); return 3; }
          if (ptr_spv_elem_tid.count(ptr_id) && types.count(ptr_spv_elem_tid[ptr_id]) &&
              !types[ptr_spv_elem_tid[ptr_id]].member_mat_layouts.empty()) {
            set_err(err_buf, err_cap, "whole OpStore of struct with custom matrix layout not supported");
            return 2;
          }
          if (mat_layout_ptrs.count(ptr_id)) {
            const auto &mp = mat_layout_ptrs[ptr_id];
            if (mp.arr_consumed != mp.layout.arr_level_wrapped.size()) {
              set_err(err_buf, err_cap, "whole OpStore of custom-layout matrix array not supported");
              return 2;
            }
            const auto &ml = mp.layout;
            if (v->type->kind != airbc::Type::Array || !v->type->elem || v->type->elem->kind != airbc::Type::Vector) {
              set_err(err_buf, err_cap, "OpStore custom matrix value type mismatch");
              return 3;
            }
            uint32_t m_align = air_natural_align(ml.major_vec_ty);
            if (!ml.row_major) {
              for (uint32_t c = 0; c < ml.major_count; ++c) {
                std::vector<airbc::Value *> gidxs = {m.constInt(i32, 0), m.constInt(i32, c)};
                if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
                auto *vp = b.gep(ml.mem_mat_ty, mp.ptr, gidxs, true);
                b.store(b.extractValue(v, {c}), vp, m_align);
              }
            } else {
              uint32_t ncols = v->type->n, nrows = v->type->elem->n;
              std::vector<airbc::Value *> cols(ncols);
              for (uint32_t c = 0; c < ncols; ++c) cols[c] = b.extractValue(v, {c});
              for (uint32_t r = 0; r < nrows; ++r) {
                airbc::Value *row_v = m.constUndef(ml.major_vec_ty);
                for (uint32_t c = 0; c < ncols; ++c) {
                  auto *el = b.extractElement(cols[c], m.constInt(i32, r));
                  row_v = b.insertElement(row_v, el, m.constInt(i32, c));
                }
                std::vector<airbc::Value *> gidxs = {m.constInt(i32, 0), m.constInt(i32, r)};
                if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
                auto *vp = b.gep(ml.mem_mat_ty, mp.ptr, gidxs, true);
                b.store(row_v, vp, m_align);
              }
            }
            break;
          }
          if (rm_col_ptrs.count(ptr_id)) {
            const auto &rcp = rm_col_ptrs[ptr_id];
            const auto &ml = rcp.layout;
            if (v->type->kind != airbc::Type::Vector || v->type->n != ml.major_count) {
              set_err(err_buf, err_cap, "OpStore RowMajor column value type mismatch");
              return 3;
            }
            uint32_t e_align = air_natural_align(v->type->elem);
            for (uint32_t r = 0; r < ml.major_count; ++r) {
              std::vector<airbc::Value *> gidxs = {m.constInt(i32, 0), m.constInt(i32, r)};
              if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
              gidxs.push_back(rcp.col_idx);
              auto *ep = b.gep(ml.mem_mat_ty, rcp.mat_ptr, gidxs, true);
              b.store(b.extractElement(v, m.constInt(i32, r)), ep, e_align);
            }
            break;
          }
          if (out_allocas.count(ptr_id)) {
            b.store(v, out_allocas[ptr_id], 16);
          } else {
            auto *p = get_val(b, ptr_id);
            if (!p) { set_err(err_buf, err_cap, "OpStore missing pointer"); return 3; }
            b.store(v, p, air_natural_align(v->type));
          }
          break;
        }
        case OpAccessChain:
        case OpInBoundsAccessChain: {
          uint32_t res_id = iv.w[2], base_id = iv.w[3];
          if (local_vars.count(base_id)) {
            var_last_store[base_id] = {0u, ++fadd_store_gen};
          }
          if (res_array_vars.count(base_id) && iv.wc >= 5) {
            auto *rv = res_array_vars[base_id];
            const auto &arr_pt = types[rv->pointee_type_id];
            const auto &et = types[arr_pt.elem_id];
            auto *idx = need_val(b, iv.w[4]);
            auto *arr_ptr = res_ptrs[base_id];
            if (pool_vars.count(rv->id)) {
              const auto &pm = pool_vars[rv->id];
              auto *idx_u32 = idx;
              if (idx_u32->type->kind == airbc::Type::Int && idx_u32->type->n != 32) {
                idx_u32 = b.cast(idx_u32->type->n > 32 ? airbc::Trunc : airbc::ZExt, idx_u32, i32);
              }
              auto *n_ptr = b.gep(pm.struct_ty, arr_ptr, {m.constInt(i32, 0), m.constInt(i32, 0)}, true);
              auto *n_val = b.load(i32, n_ptr, 4);
              auto *clamped = b.select(b.icmp(36 /*ULT*/, idx_u32, n_val), idx_u32, n_val);
              const uint32_t seen_fi = pm.is_buffer_pool ? 2u : 1u;
              const uint32_t e_fi = pm.is_buffer_pool ? 3u : 2u;
              if (pm.marked) {
                auto *fn_isdef = get_or_declare_intrinsic(
                    m, "air.is_function_constant_defined", m.intTy(1), {m.ptrTy(m.intTy(8), 2)}, false, false, false, &intrinsic_cache);
                auto *is_def = b.call(fn_isdef, {fc_pool_mark_off});
                auto *fc_val = b.load(m.intTy(8), fc_pool_mark_off, 1);
                auto *fc_false = b.icmp(32 /*EQ*/, fc_val, m.constInt(m.intTy(8), 0));
                auto *mark_live = b.select(is_def, fc_false, m.constInt(m.intTy(1), 1));
                auto *chk_bb = m.addBlock(cur_fn);
                auto *mark_bb = m.addBlock(cur_fn);
                auto *cont_bb = m.addBlock(cur_fn);
                b.condBr(mark_live, chk_bb, cont_bb);
                b.setInsertBlock(chk_bb);
                auto *seen_ptr_field = b.gep(pm.struct_ty, arr_ptr, {m.constInt(i32, 0), m.constInt(i32, seen_fi)}, true);
                auto *seen_u64 = b.load(m.intTy(64), seen_ptr_field, 8);
                auto *seen_ptr = b.cast(airbc::IntToPtr, seen_u64, m.ptrTy(i32, 1));
                auto *w_idx = b.cast(airbc::ZExt, b.binop(airbc::LShr, clamped, m.constInt(i32, 5)), m.intTy(64));
                auto *w_ptr = b.gep(i32, seen_ptr, {w_idx}, true);
                auto *bit = b.binop(airbc::Shl, m.constInt(i32, 1), b.binop(airbc::And, clamped, m.constInt(i32, 31)));
                auto *cur_w = b.load(i32, w_ptr, 4);
                auto *need_mark = b.icmp(32 /*EQ*/, b.binop(airbc::And, cur_w, bit), m.constInt(i32, 0));
                b.condBr(need_mark, mark_bb, cont_bb);
                b.setInsertBlock(mark_bb);
                auto *fn_atomic_or = get_or_declare_intrinsic(
                    m, "air.atomic.global.or.u.i32", i32,
                    {m.ptrTy(i32, 1), i32, i32, i32, m.intTy(1)},
                    false, false, true, &intrinsic_cache);
                b.call(fn_atomic_or, {w_ptr, bit, m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(m.intTy(1), 1)});
                b.br(cont_bb);
                cur_bb = cont_bb;
                if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
                b.setInsertBlock(cont_bb);
              }
              auto *idx64 = b.cast(airbc::ZExt, clamped, m.intTy(64));
              if (pm.is_buffer_pool) {
                auto *bias_ptr = b.gep(pm.struct_ty, arr_ptr, {m.constInt(i32, 0), m.constInt(i32, 1)}, true);
                auto *bias_off = b.load(i32, bias_ptr, 4);
                auto *base_i8 = b.cast(airbc::BitCast, arr_ptr, m.ptrTy(m.intTy(8), 2));
                auto *off_i64 = b.cast(airbc::ZExt, bias_off, m.intTy(64));
                auto *tab_i8 = b.gep(m.intTy(8), base_i8, {off_i64}, true);
                auto *tab_u32 = b.cast(airbc::BitCast, tab_i8, m.ptrTy(i32, 2));
                auto *b_ptr = b.gep(i32, tab_u32, {idx64}, true);
                res_array_buf_bias[res_id] = b.load(i32, b_ptr, 4);
              }
              auto *gt = b.gep(pm.struct_ty, arr_ptr, {m.constInt(i32, 0), m.constInt(i32, e_fi), m.constInt(i32, 0), idx64, m.constInt(i32, 0)}, true);
              if (et.kind == SpvType::SampledImage) {
                airbc::Value *gs = nullptr;
                if (!argbuf_buffer_no_smp.count(rv->id)) {
                  auto *smp_pool_ptr = res_smp_ptrs[base_id];
                  auto *ns_ptr = b.gep(pm.smp_struct_ty, smp_pool_ptr, {m.constInt(i32, 0), m.constInt(i32, 0)}, true);
                  auto *ns_val = b.load(i32, ns_ptr, 4);
                  auto *clamped_s = b.select(b.icmp(36 /*ULT*/, idx_u32, ns_val), idx_u32, ns_val);
                  auto *idx64_s = b.cast(airbc::ZExt, clamped_s, m.intTy(64));
                  gs = b.gep(pm.smp_struct_ty, smp_pool_ptr, {m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(i32, 0), idx64_s, m.constInt(i32, 0)}, true);
                }
                res_array_sampled_elems[res_id] = {gt, gs, et.elem_id};
                values[res_id] = gt;
              } else {
                res_array_elem_ptrs[res_id] = gt;
                ptr_spv_elem_tid[res_id] = arr_pt.elem_id;
                values[res_id] = gt;
              }
            } else if (et.kind == SpvType::SampledImage) {
              auto smp_it = res_smp_ptrs.find(base_id);
              auto *smp_arr_ptr = smp_it == res_smp_ptrs.end() ? nullptr : smp_it->second;
              auto *gt = b.gep(arr_ptr->type->elem, arr_ptr, {m.constInt(i32, 0), idx, m.constInt(i32, 0)}, true);
              auto *gs = smp_arr_ptr ? b.gep(smp_arr_ptr->type->elem, smp_arr_ptr, {m.constInt(i32, 0), idx, m.constInt(i32, 0)}, true) : nullptr;
              res_array_sampled_elems[res_id] = {gt, gs, et.elem_id};
              values[res_id] = gt;
            } else if (et.kind == SpvType::Image || et.kind == SpvType::Sampler) {
              auto *gep = b.gep(arr_ptr->type->elem, arr_ptr, {m.constInt(i32, 0), idx, m.constInt(i32, 0)}, true);
              res_array_elem_ptrs[res_id] = gep;
              ptr_spv_elem_tid[res_id] = arr_pt.elem_id;
              values[res_id] = gep;
            } else {
              auto *gep = b.gep(arr_ptr->type->elem, arr_ptr, {m.constInt(i32, 0), idx}, true);
              if (iv.wc == 5) {
                res_array_elem_ptrs[res_id] = gep;
                values[res_id] = gep;
              } else {
                unsigned as = res_as(rv);
                auto *loaded = b.load(m.ptrTy(et.air_ty, as), gep, 8);
                uint32_t cur_tid = arr_pt.elem_id;
                std::vector<airbc::Value *> sub_idxs = {m.constInt(i32, 0)};
                for (uint16_t j = 5; j < iv.wc; ++j) {
                  auto *iv_val = get_val(b, iv.w[j]);
                  if (!iv_val) { set_err(err_buf, err_cap, "OpAccessChain missing index"); return 3; }
                  bool step_stride = false;
                  if (cur_tid && types.count(cur_tid)) {
                    const auto &st = types[cur_tid];
                    if (st.kind == SpvType::Struct) {
                      uint32_t mi = consts.count(iv.w[j]) ? static_cast<uint32_t>(consts[iv.w[j]].raw) : UINT32_MAX;
                      if (mi >= st.members.size()) { set_err(err_buf, err_cap, "OpAccessChain struct index OOB"); return 3; }
                      if (!st.member_air_idx.empty()) iv_val = m.constInt(i32, st.member_air_idx[mi]);
                      cur_tid = st.members[mi];
                    } else if (st.kind == SpvType::Array) {
                      step_stride = st.stride_wrapped;
                      cur_tid = st.elem_id;
                    } else if (st.kind == SpvType::Matrix || st.kind == SpvType::Vector) {
                      cur_tid = st.elem_id;
                    } else {
                      cur_tid = 0;
                    }
                  }
                  sub_idxs.push_back(iv_val);
                  if (step_stride) sub_idxs.push_back(m.constInt(i32, 0));
                }
                values[res_id] = b.gep(loaded->type->elem, loaded, sub_idxs, true);
                if (types.count(iv.w[1])) ptr_spv_elem_tid[res_id] = types[iv.w[1]].elem_id;
              }
            }
            break;
          }
          if (rm_col_ptrs.count(base_id)) {
            const auto &rcp = rm_col_ptrs[base_id];
            if (iv.wc == 4) {
              rm_col_ptrs[res_id] = rcp;
              values[res_id] = rcp.mat_ptr;
            } else if (iv.wc == 5) {
              auto *row_idx = get_val(b, iv.w[4]);
              if (!row_idx) { set_err(err_buf, err_cap, "OpAccessChain missing index"); return 3; }
              std::vector<airbc::Value *> gidxs = {m.constInt(i32, 0), row_idx};
              if (rcp.layout.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
              gidxs.push_back(rcp.col_idx);
              values[res_id] = b.gep(rcp.layout.mem_mat_ty, rcp.mat_ptr, gidxs, iv.op == OpInBoundsAccessChain);
              if (types.count(iv.w[1])) ptr_spv_elem_tid[res_id] = types[iv.w[1]].elem_id;
            } else {
              set_err(err_buf, err_cap, "OpAccessChain too many indices on RowMajor column");
              return 3;
            }
            break;
          }
          auto finish_mat_access = [&](airbc::Value *bptr, airbc::Type *belem_ty, std::vector<airbc::Value *> &gidxs,
                                       const SpvType::MatMemberLayout &ml, uint32_t arr_consumed, uint16_t j_start) -> int {
            bool inb = (iv.op == OpInBoundsAccessChain);
            uint16_t j = j_start;
            while (j < iv.wc && arr_consumed < ml.arr_level_wrapped.size()) {
              auto *aidx = get_val(b, iv.w[j]);
              if (!aidx) { set_err(err_buf, err_cap, "OpAccessChain missing index"); return 3; }
              gidxs.push_back(aidx);
              if (ml.arr_level_wrapped[arr_consumed]) gidxs.push_back(m.constInt(i32, 0));
              ++arr_consumed;
              ++j;
            }
            uint16_t rem = iv.wc - j;
            if (rem == 0) {
              airbc::Value *gp = (gidxs.size() == 1) ? bptr : static_cast<airbc::Value *>(b.gep(belem_ty, bptr, gidxs, inb));
              values[res_id] = gp;
              mat_layout_ptrs[res_id] = {gp, ml, arr_consumed};
            } else if (rem == 1) {
              auto *col_idx = get_val(b, iv.w[j]);
              if (!col_idx) { set_err(err_buf, err_cap, "OpAccessChain missing index"); return 3; }
              if (!ml.row_major) {
                gidxs.push_back(col_idx);
                if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
                values[res_id] = b.gep(belem_ty, bptr, gidxs, inb);
              } else {
                airbc::Value *mp = (gidxs.size() == 1) ? bptr : static_cast<airbc::Value *>(b.gep(belem_ty, bptr, gidxs, inb));
                values[res_id] = mp;
                rm_col_ptrs[res_id] = {mp, ml, col_idx};
              }
            } else if (rem == 2) {
              auto *col_idx = get_val(b, iv.w[j]);
              auto *row_idx = get_val(b, iv.w[j + 1]);
              if (!col_idx || !row_idx) { set_err(err_buf, err_cap, "OpAccessChain missing index"); return 3; }
              if (!ml.row_major) {
                gidxs.push_back(col_idx);
                if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
                gidxs.push_back(row_idx);
              } else {
                gidxs.push_back(row_idx);
                if (ml.stride_wrapped) gidxs.push_back(m.constInt(i32, 0));
                gidxs.push_back(col_idx);
              }
              values[res_id] = b.gep(belem_ty, bptr, gidxs, inb);
            } else {
              set_err(err_buf, err_cap, "OpAccessChain too many indices on matrix");
              return 3;
            }
            if (types.count(iv.w[1])) ptr_spv_elem_tid[res_id] = types[iv.w[1]].elem_id;
            return 0;
          };
          if (mat_layout_ptrs.count(base_id)) {
            const auto &mp = mat_layout_ptrs[base_id];
            std::vector<airbc::Value *> gidxs = {m.constInt(i32, 0)};
            int mrc = finish_mat_access(mp.ptr, mp.ptr->type->elem, gidxs, mp.layout, mp.arr_consumed, 4);
            if (mrc != 0) return mrc;
            break;
          }
          airbc::Value *base = in_allocas.count(base_id) ? in_allocas[base_id]
                             : out_allocas.count(base_id) ? out_allocas[base_id]
                             : get_val(b, base_id);
          if (!base || base->type->kind != airbc::Type::Pointer) {
            set_err(err_buf, err_cap, "OpAccessChain non-pointer base");
            return 3;
          }
          uint32_t cur_tid = 0;
          if (ptr_spv_elem_tid.count(base_id)) cur_tid = ptr_spv_elem_tid[base_id];
          else if (global_vars.count(base_id)) cur_tid = global_vars[base_id].pointee_type_id;
          std::vector<airbc::Value *> idxs = {m.constInt(i32, 0)};
          bool handled_custom_mat = false;
          for (uint16_t j = 4; j < iv.wc; ++j) {
            auto *iv_val = get_val(b, iv.w[j]);
            if (!iv_val) { set_err(err_buf, err_cap, "OpAccessChain missing index"); return 3; }
            bool step_stride = false;
            if (cur_tid && types.count(cur_tid)) {
              const auto &st = types[cur_tid];
              if (st.kind == SpvType::Struct) {
                uint32_t mi = consts.count(iv.w[j]) ? static_cast<uint32_t>(consts[iv.w[j]].raw) : UINT32_MAX;
                if (mi >= st.members.size()) { set_err(err_buf, err_cap, "OpAccessChain struct index OOB"); return 3; }
                if (!st.member_air_idx.empty()) {
                  iv_val = m.constInt(i32, st.member_air_idx[mi]);
                }
                auto ml_it = st.member_mat_layouts.find(mi);
                if (ml_it != st.member_mat_layouts.end()) {
                  idxs.push_back(iv_val);
                  int mrc = finish_mat_access(base, base->type->elem, idxs, ml_it->second, 0, j + 1);
                  if (mrc != 0) return mrc;
                  handled_custom_mat = true;
                  break;
                }
                cur_tid = st.members[mi];
              } else if (st.kind == SpvType::Array) {
                step_stride = st.stride_wrapped;
                cur_tid = st.elem_id;
              } else if (st.kind == SpvType::Matrix || st.kind == SpvType::Vector) {
                cur_tid = st.elem_id;
              } else {
                cur_tid = 0;
              }
            }
            idxs.push_back(iv_val);
            if (step_stride) idxs.push_back(m.constInt(i32, 0));
          }
          if (handled_custom_mat) break;
          values[res_id] = b.gep(base->type->elem, base, idxs, iv.op == OpInBoundsAccessChain);
          if (types.count(iv.w[1])) ptr_spv_elem_tid[res_id] = types[iv.w[1]].elem_id;
          if (synth_bi_arg_idx >= 0 && vp_c0_var_id != 0) {
            auto is_c_u32 = [&](uint32_t id, uint32_t want) -> bool {
              auto it = consts.find(id);
              return it != consts.end() && !it->second.is_spec && static_cast<uint32_t>(it->second.raw) == want;
            };
            if (base_id == vp_c0_var_id && iv.wc >= 6 && is_c_u32(iv.w[4], 0) && is_c_u32(iv.w[5], 100)) {
              if (iv.wc == 6) vp_bi_vec4_ptrs.insert(res_id);
              else if (iv.wc == 7 && is_c_u32(iv.w[6], 1)) vp_bi_scalar_ptrs.insert(res_id);
            } else if (vp_bi_vec4_ptrs.count(base_id) && iv.wc == 5 && is_c_u32(iv.w[4], 1)) {
              vp_bi_scalar_ptrs.insert(res_id);
            }
          }
          break;
        }
      case OpIAdd: case OpISub: case OpIMul: case OpUDiv: case OpSDiv: case OpUMod: case OpSRem: case OpSMod:
      case OpShiftLeftLogical: case OpShiftRightLogical: case OpShiftRightArithmetic:
      case OpBitwiseAnd: case OpBitwiseOr: case OpBitwiseXor:
      case OpLogicalAnd: case OpLogicalOr:
      case OpFAdd: case OpFSub: case OpFMul: case OpFDiv: case OpFRem: case OpFMod: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t res_id = iv.w[2];
        auto *a = get_val(b, iv.w[3]);
        auto *c = get_val(b, iv.w[4]);
        if (!a || !c) { set_err(err_buf, err_cap, "binop missing operand"); return 3; }
        if (iv.op == OpShiftLeftLogical || iv.op == OpShiftRightLogical || iv.op == OpShiftRightArithmetic) {
          // SPIR-V lets Shift have a different integer width than Base (same component count); LLVM shifts need one type.
          // Shift is read as unsigned, so widen with zext. Shifting by >= the bit width stays undefined, as in SPIR-V.
          if (int rc = require_ty(a->type, ElemCat::Int, kAnyLanes, kWAll, kWAll, "shift Base")) return rc;
          if (int rc = require_ty(c->type, ElemCat::Int, ty_lanes(a->type), kWAll, kWAll, "shift Shift")) return rc;
          if (int rc = require_result(iv.w[1], a->type, "shift", "the Base type")) return rc;
          c = resize_int(b, c, ty_elem(a->type), /*is_signed=*/false);
        } else {
          const std::string on = "binary opcode " + std::to_string(iv.op);
          if (a->type != c->type) { set_err(err_buf, err_cap, on + " operand types differ (malformed SPIR-V)"); return 3; }
          if (int rc = require_result(iv.w[1], a->type, on, "the operand type")) return rc;
        }
        auto const_scalar_i = [&](uint32_t spv_id, airbc::Value *v, uint64_t &out) -> bool {
          if (!v || !v->type || v->type->kind != airbc::Type::Int) return false;
          auto cit = consts.find(spv_id);
          if (cit == consts.end() || cit->second.is_spec || cit->second.is_composite) return false;
          out = cit->second.is_null ? 0 : cit->second.raw;
          return true;
        };
        uint64_t ci_a = 0, ci_c = 0;
        bool has_ca = const_scalar_i(iv.w[3], a, ci_a), has_cc = const_scalar_i(iv.w[4], c, ci_c);
        if (iv.op == OpIAdd) {
          if (has_cc && ci_c == 0) { values[res_id] = a; break; }
          if (has_ca && ci_a == 0) { values[res_id] = c; break; }
        } else if (iv.op == OpISub) {
          if (has_cc && ci_c == 0) { values[res_id] = a; break; }
        } else if (iv.op == OpIMul) {
          if (has_cc && ci_c == 1) { values[res_id] = a; break; }
          if (has_ca && ci_a == 1) { values[res_id] = c; break; }
          if ((has_cc && ci_c == 0) || (has_ca && ci_a == 0)) { values[res_id] = m.constNull(a->type); break; }
        } else if (iv.op == OpBitwiseOr || iv.op == OpBitwiseXor) {
          if (has_cc && ci_c == 0) { values[res_id] = a; break; }
          if (has_ca && ci_a == 0) { values[res_id] = c; break; }
        } else if (iv.op == OpShiftLeftLogical || iv.op == OpShiftRightLogical || iv.op == OpShiftRightArithmetic) {
          if (has_cc && ci_c == 0) { values[res_id] = a; break; }
        }
        if (iv.op == OpShiftRightLogical || iv.op == OpShiftRightArithmetic) {
          values[res_id] = shift_right(b, iv.op == OpShiftRightArithmetic, a, c);
          break;
        }
        if (iv.op == OpUDiv || iv.op == OpUMod) {
          values[res_id] = udiv_urem(b, iv.op == OpUMod, a, c);
          break;
        }
        if (iv.op == OpSMod) {
          auto *rem = b.binop(airbc::SRem, a, c);
          auto *z = m.constNull(a->type);
          auto *rem_nz = b.icmp(33 /*NE*/, rem, z);
          auto *diff_sign = b.icmp(40 /*SLT*/, b.binop(airbc::Xor, rem, c), z);
          auto *adj = b.binop(airbc::And, rem_nz, diff_sign);
          values[res_id] = b.select(adj, b.binop(airbc::Add, rem, c), rem);
          break;
        }
        auto round_fp = [&](airbc::Value *q, const char *fn) -> airbc::Value * {
          if (q->type->kind != airbc::Type::Vector) {
            auto *fn_fl = get_or_declare_intrinsic(m, air_math_intrinsic_name(fn, q->type), q->type, {q->type}, false, false, false, &intrinsic_cache);
            return b.call(fn_fl, {q}, nullptr, "", kFmfRelaxed);
          }
          airbc::Value *vec = m.constUndef(q->type);
          auto *fn_fl = get_or_declare_intrinsic(m, air_math_intrinsic_name(fn, q->type->elem), q->type->elem, {q->type->elem}, false, false, false, &intrinsic_cache);
          for (unsigned l = 0; l < q->type->n; ++l) {
            auto *sl = b.call(fn_fl, {b.extractElement(q, m.constInt(i32, l))}, nullptr, "", kFmfRelaxed);
            vec = b.insertElement(vec, sl, m.constInt(i32, l));
          }
          return vec;
        };
        if ((iv.op == OpFRem || iv.op == OpFMod) && ty_elem(a->type)->kind == airbc::Type::Half) {
          // Half x - y * trunc(x / y) (floor for FMod) loses the quotient's fraction past 2^11 and overflows y * q
          // near 65504 (Metal returns 0 or -inf where the remainder is 0.0094 or -29664; found by the differential
          // fuzzer): compute in float, where the half quotient is exact enough, and round once. The quotient is
          // divided exactly (see OpFMod below).
          auto *fty = a->type->kind == airbc::Type::Vector ? m.vecTy(m.floatTy(), a->type->n) : m.floatTy();
          auto *fa = b.cast(airbc::FPExt, a, fty), *fc = b.cast(airbc::FPExt, c, fty);
          // x - y * trunc(q) (FRem) or floor(q) (FMod), q = x / y divided exactly: for half operands and |q| < 2^13
          // every step is exact in float (Metal's own float frem multiplies by a reciprocal and is not).
          auto *q = b.binop(airbc::FDiv, fa, fc, airbc::FMF_Strict);
          // the precise names: rounding is exact either way, and a half shader keeps no air.fast_ call (f16 has none)
          auto *qi = round_fp(q, iv.op == OpFRem ? "air.trunc" : "air.floor");
          auto *r = b.binop(airbc::FSub, fa, b.binop(airbc::FMul, fc, qi, kFmfRelaxed), kFmfRelaxed);
          values[res_id] = b.cast(airbc::FPTrunc, r, a->type);
          break;
        }
        if (iv.op == OpFMod) {
          // The quotient is divided exactly, as OpFDiv is: with a reciprocal, x / x comes out just below 1 and
          // FMod(x, x) returns x instead of 0 (found by the differential fuzzer).
          auto *q = b.binop(airbc::FDiv, a, c, airbc::FMF_Strict);
          values[res_id] = b.binop(airbc::FSub, a, b.binop(airbc::FMul, c, round_fp(q, "air.fast_floor"), kFmfRelaxed), kFmfRelaxed);
          break;
        }
        airbc::BinOpc opc = airbc::Add;
        uint8_t flags = 0;
        switch (iv.op) {
          case OpIAdd: opc = airbc::Add; break;
          case OpISub: opc = airbc::Sub; break;
          case OpIMul: opc = airbc::Mul; break;
          case OpSDiv: opc = airbc::SDiv; break;
          case OpSRem: opc = airbc::SRem; break;
          case OpShiftLeftLogical: opc = airbc::Shl; break;
          case OpBitwiseAnd: case OpLogicalAnd: opc = airbc::And; break;
          case OpBitwiseOr: case OpLogicalOr: opc = airbc::Or; break;
          case OpBitwiseXor: opc = airbc::Xor; break;
          case OpFAdd: opc = airbc::FAdd; flags = kFmfRelaxed; break;
          case OpFSub: opc = airbc::FSub; flags = kFmfRelaxed; break;
          case OpFMul: opc = airbc::FMul; flags = kFmfRelaxed; break;
          case OpFDiv: opc = airbc::FDiv; flags = kFmfRelaxed; break;  // as the .metal: x / y may be x * (1 / y)
          case OpFRem: opc = airbc::FRem; flags = airbc::FMF_Strict; break;  // exact quotient, as OpFMod
          default: break;
        }
        values[res_id] = b.binop(opc, a, c, flags);
        break;
      }
      case OpMatrixTimesScalar: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *mat = get_val(b, iv.w[3]);
        auto *sc = get_val(b, iv.w[4]);
        auto *rty = types[ty_id].air_ty;
        if (!mat || !sc || !rty || rty != mat->type ||
            mat->type->kind != airbc::Type::Array || mat->type->n == 0 ||
            !mat->type->elem || mat->type->elem->kind != airbc::Type::Vector ||
            mat->type->elem->elem != sc->type) { set_err(err_buf, err_cap, "OpMatrixTimesScalar invalid operand"); return 3; }
        airbc::Value *out = m.constUndef(rty);
        for (uint32_t ci = 0; ci < mat->type->n; ++ci) {
          auto *col = b.extractValue(mat, {ci});
          airbc::Value *splat = m.constUndef(col->type);
          for (unsigned r = 0; r < col->type->n; ++r) splat = b.insertElement(splat, sc, m.constInt(i32, r));
          out = b.insertValue(out, b.binop(airbc::FMul, col, splat, kFmfRelaxed), {ci});
        }
        values[res_id] = out;
        break;
      }
      case OpVectorTimesMatrix: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *vec = get_val(b, iv.w[3]);
        auto *mat = get_val(b, iv.w[4]);
        auto *rty = types[ty_id].air_ty;
        if (!vec || !mat || !rty || rty->kind != airbc::Type::Vector ||
            vec->type->kind != airbc::Type::Vector || mat->type->kind != airbc::Type::Array ||
            mat->type->n == 0 || !mat->type->elem || mat->type->elem->kind != airbc::Type::Vector ||
            mat->type->elem->n != vec->type->n || mat->type->elem->elem != vec->type->elem ||
            rty->n != mat->type->n || rty->elem != vec->type->elem) { set_err(err_buf, err_cap, "OpVectorTimesMatrix invalid operand"); return 3; }
        airbc::Value *out = m.constUndef(rty);
        for (uint32_t ci = 0; ci < mat->type->n; ++ci) {
          auto *col = b.extractValue(mat, {ci});
          auto *prod = b.binop(airbc::FMul, vec, col, kFmfRelaxed);
          airbc::Value *acc = b.extractElement(prod, m.constInt(i32, 0));
          for (unsigned r = 1; r < col->type->n; ++r) {
            acc = b.binop(airbc::FAdd, acc, b.extractElement(prod, m.constInt(i32, r)), kFmfRelaxed);
          }
          out = b.insertElement(out, acc, m.constInt(i32, ci));
        }
        values[res_id] = out;
        break;
      }
      case OpOuterProduct: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *u = get_val(b, iv.w[3]);
        auto *v = get_val(b, iv.w[4]);
        auto *rty = types[ty_id].air_ty;
        if (!u || !v || !rty || rty->kind != airbc::Type::Array ||
            u->type->kind != airbc::Type::Vector || v->type->kind != airbc::Type::Vector ||
            u->type->n == 0 || v->type->n == 0 || rty->n != v->type->n || u->type->elem != v->type->elem ||
            !rty->elem || rty->elem->kind != airbc::Type::Vector ||
            rty->elem->n != u->type->n || rty->elem->elem != u->type->elem) {
          set_err(err_buf, err_cap, "OpOuterProduct invalid operand");
          return 3;
        }
        airbc::Value *out = m.constUndef(rty);
        for (uint32_t ci = 0; ci < v->type->n; ++ci) {
          auto *sc = b.extractElement(v, m.constInt(i32, ci));
          airbc::Value *splat = m.constUndef(u->type);
          for (unsigned r = 0; r < u->type->n; ++r) splat = b.insertElement(splat, sc, m.constInt(i32, r));
          out = b.insertValue(out, b.binop(airbc::FMul, u, splat, kFmfRelaxed), {ci});
        }
        values[res_id] = out;
        break;
      }
      case OpIAddCarry:
      case OpISubBorrow: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *va = need_val(b, iv.w[3]);
        auto *vb = need_val(b, iv.w[4]);
        auto *rty = types[ty_id].air_ty;
        auto is_non_i1_int_or_vec = [](const airbc::Type *t) {
          if (!t) return false;
          if (t->kind == airbc::Type::Int) return t->n > 1;
          return t->kind == airbc::Type::Vector && t->elem && t->elem->kind == airbc::Type::Int && t->elem->n > 1;
        };
        if (va->type != vb->type || !is_non_i1_int_or_vec(va->type)) {
          set_err(err_buf, err_cap, "OpIAddCarry/OpISubBorrow invalid operand");
          return 3;
        }
        if (int rc = require_result_pair(ty_id, va->type, iv.op == OpIAddCarry ? "OpIAddCarry" : "OpISubBorrow")) return rc;
        auto *main_res = b.binop(iv.op == OpIAddCarry ? airbc::Add : airbc::Sub, va, vb);
        auto *cmp = (iv.op == OpIAddCarry) ? b.icmp(36 /*ULT*/, main_res, va) : b.icmp(36 /*ULT*/, va, vb);
        auto *carry = b.cast(airbc::ZExt, cmp, va->type);
        airbc::Value *out = m.constUndef(rty);
        out = b.insertValue(out, main_res, {0});
        out = b.insertValue(out, carry, {1});
        values[res_id] = out;
        break;
      }
      case OpMatrixTimesVector: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *mat = get_val(b, iv.w[3]);
        auto *vec = get_val(b, iv.w[4]);
        auto *rty = types[ty_id].air_ty;
        if (!mat || !vec || !rty || rty->kind != airbc::Type::Vector ||
            mat->type->kind != airbc::Type::Array || vec->type->kind != airbc::Type::Vector ||
            mat->type->n == 0 || mat->type->n != vec->type->n ||
            !mat->type->elem || mat->type->elem->kind != airbc::Type::Vector ||
            mat->type->elem->elem != vec->type->elem ||
            rty->n != mat->type->elem->n || rty->elem != mat->type->elem->elem) { set_err(err_buf, err_cap, "OpMatrixTimesVector invalid operand"); return 3; }
        uint32_t cols = mat->type->n;
        airbc::Value *acc = m.constNull(rty);
        for (uint32_t ci = 0; ci < cols; ++ci) {
          auto *col = b.extractValue(mat, {ci});
          auto *sc = b.extractElement(vec, m.constInt(i32, ci));
          airbc::Value *splat = m.constUndef(col->type);
          for (unsigned r = 0; r < col->type->n; ++r) splat = b.insertElement(splat, sc, m.constInt(i32, r));
          acc = b.binop(airbc::FAdd, acc, b.binop(airbc::FMul, col, splat, kFmfRelaxed), kFmfRelaxed);
        }
        values[res_id] = acc;
        break;
      }
      case OpMatrixTimesMatrix: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *ma = get_val(b, iv.w[3]);
        auto *mb = get_val(b, iv.w[4]);
        auto *rty = types[ty_id].air_ty;
        if (!ma || !mb || !rty ||
            ma->type->kind != airbc::Type::Array || mb->type->kind != airbc::Type::Array || rty->kind != airbc::Type::Array ||
            ma->type->n == 0 || mb->type->n == 0 ||
            !ma->type->elem || ma->type->elem->kind != airbc::Type::Vector ||
            !mb->type->elem || mb->type->elem->kind != airbc::Type::Vector ||
            !rty->elem || rty->elem->kind != airbc::Type::Vector ||
            mb->type->elem->n != ma->type->n ||
            rty->n != mb->type->n || rty->elem->n != ma->type->elem->n ||
            ma->type->elem->elem != mb->type->elem->elem ||
            rty->elem->elem != ma->type->elem->elem) { set_err(err_buf, err_cap, "OpMatrixTimesMatrix invalid operand"); return 3; }
        uint32_t bcols = mb->type->n, acols = ma->type->n;
        airbc::Value *out = m.constUndef(rty);
        for (uint32_t cj = 0; cj < bcols; ++cj) {
          auto *vb = b.extractValue(mb, {cj});
          auto *col0 = b.extractValue(ma, {0});
          airbc::Value *acc = m.constNull(col0->type);
          for (uint32_t ci = 0; ci < acols; ++ci) {
            auto *col = (ci == 0) ? col0 : b.extractValue(ma, {ci});
            auto *sc = b.extractElement(vb, m.constInt(i32, ci));
            airbc::Value *splat = m.constUndef(col->type);
            for (unsigned r = 0; r < col->type->n; ++r) splat = b.insertElement(splat, sc, m.constInt(i32, r));
            acc = b.binop(airbc::FAdd, acc, b.binop(airbc::FMul, col, splat, kFmfRelaxed), kFmfRelaxed);
          }
          out = b.insertValue(out, acc, {cj});
        }
        values[res_id] = out;
        break;
      }
      case OpTranspose: {
        if (!need_wc(iv, 4)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *mat = get_val(b, iv.w[3]);
        auto *rty = types[ty_id].air_ty;
        if (!mat || !rty ||
            mat->type->kind != airbc::Type::Array || rty->kind != airbc::Type::Array ||
            mat->type->n == 0 || rty->n == 0 ||
            !mat->type->elem || mat->type->elem->kind != airbc::Type::Vector ||
            !rty->elem || rty->elem->kind != airbc::Type::Vector ||
            mat->type->n != rty->elem->n || mat->type->elem->n != rty->n ||
            mat->type->elem->elem != rty->elem->elem) {
          set_err(err_buf, err_cap, "OpTranspose invalid operand");
          return 3;
        }
        uint32_t in_cols = mat->type->n, in_rows = mat->type->elem->n;
        std::vector<airbc::Value *> cols(in_cols);
        for (uint32_t c = 0; c < in_cols; ++c) cols[c] = b.extractValue(mat, {c});
        airbc::Value *out = m.constUndef(rty);
        for (uint32_t r = 0; r < in_rows; ++r) {
          airbc::Value *row_vec = m.constUndef(rty->elem);
          for (uint32_t c = 0; c < in_cols; ++c) {
            auto *el = b.extractElement(cols[c], m.constInt(i32, r));
            row_vec = b.insertElement(row_vec, el, m.constInt(i32, c));
          }
          out = b.insertValue(out, row_vec, {r});
        }
        values[res_id] = out;
        break;
      }
      case OpUMulExtended:
      case OpSMulExtended: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *va = need_val(b, iv.w[3]);
        auto *vb = need_val(b, iv.w[4]);
        const std::string on = (iv.op == OpSMulExtended) ? "OpSMulExtended" : "OpUMulExtended";
        if (va->type != vb->type) { set_err(err_buf, err_cap, on + " operand types differ (malformed SPIR-V)"); return 3; }
        if (int rc = require_ty(va->type, ElemCat::Int, kAnyLanes, kW8 | kW16 | kW32, kWAll, on + " operand")) return rc;
        if (int rc = require_result_pair(ty_id, va->type, on)) return rc;
        // The full product of two W-bit values fits 2W bits: compute it at 64 bits for W = 32 and at 32 bits for 8 and
        // 16 (so no narrow shift reaches the backend: see shift_right), then split it into its low and high halves.
        auto *ew = ty_elem(va->type);
        auto *wide = ew->n == 32 ? m.intTy(64) : i32;
        airbc::CastOpc ext_op = (iv.op == OpSMulExtended) ? airbc::SExt : airbc::ZExt;
        auto mul1 = [&](airbc::Value *sa, airbc::Value *sb) -> std::pair<airbc::Value *, airbc::Value *> {
          auto *p = b.binop(airbc::Mul, b.cast(ext_op, sa, wide), b.cast(ext_op, sb, wide));
          auto *lo = b.cast(airbc::Trunc, p, ew);
          auto *hi = b.cast(airbc::Trunc, b.binop(airbc::LShr, p, m.constInt(wide, static_cast<int64_t>(ew->n))), ew);
          return {lo, hi};
        };
        airbc::Value *agg = m.constUndef(types[ty_id].air_ty);
        if (va->type->kind == airbc::Type::Vector) {
          airbc::Value *vlo = m.constUndef(va->type), *vhi = m.constUndef(va->type);
          for (unsigned l = 0; l < va->type->n; ++l) {
            auto [lo, hi] = mul1(b.extractElement(va, m.constInt(i32, l)), b.extractElement(vb, m.constInt(i32, l)));
            vlo = b.insertElement(vlo, lo, m.constInt(i32, l));
            vhi = b.insertElement(vhi, hi, m.constInt(i32, l));
          }
          agg = b.insertValue(agg, vlo, {0});
          agg = b.insertValue(agg, vhi, {1});
        } else {
          auto [lo, hi] = mul1(va, vb);
          agg = b.insertValue(agg, lo, {0});
          agg = b.insertValue(agg, hi, {1});
        }
        values[res_id] = agg;
        break;
      }
      case OpVectorTimesScalar: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t ty_id = iv.w[1], res_id = iv.w[2];
        auto *vec = get_val(b, iv.w[3]);
        auto *sc = get_val(b, iv.w[4]);
        auto *vty = types[ty_id].air_ty;
        if (!vec || !sc || !vty) { set_err(err_buf, err_cap, "OpVectorTimesScalar missing operand or result type"); return 3; }
        if (int rc = require_ty(vty, ElemCat::Fp, kAnyLanes, kWFp, kWAll, "OpVectorTimesScalar Result")) return rc;
        if (vty->kind != airbc::Type::Vector || vec->type != vty || sc->type != vty->elem) {
          set_err(err_buf, err_cap, "OpVectorTimesScalar needs Vector == Result and Scalar == its component type (malformed SPIR-V)");
          return 3;
        }
        airbc::Value *splat = m.constUndef(vty);
        for (unsigned c = 0; c < vty->n; ++c) splat = b.insertElement(splat, sc, m.constInt(i32, c));
        values[res_id] = b.binop(airbc::FMul, vec, splat, kFmfRelaxed);
        break;
      }
      case OpDot: {
        if (!need_wc(iv, 5)) return 1;
        uint32_t res_id = iv.w[2];
        auto *va = get_val(b, iv.w[3]);
        auto *vb = get_val(b, iv.w[4]);
        if (!va || !vb) { set_err(err_buf, err_cap, "OpDot missing operand"); return 3; }
        if (int rc = require_ty(va->type, ElemCat::Fp, kAnyLanes, kWFp, kWAll, "OpDot operand")) return rc;
        if (va->type->kind != airbc::Type::Vector || va->type != vb->type) {
          set_err(err_buf, err_cap, "OpDot operands must be float vectors of the same type (malformed SPIR-V)");
          return 3;
        }
        if (int rc = require_result(iv.w[1], va->type->elem, "OpDot", "the operands' component type")) return rc;
        auto *prod = b.binop(airbc::FMul, va, vb, kFmfRelaxed);
        airbc::Value *acc = b.extractElement(prod, m.constInt(i32, 0));
        for (unsigned c = 1; c < va->type->n; ++c) {
          acc = b.binop(airbc::FAdd, acc, b.extractElement(prod, m.constInt(i32, c)), kFmfRelaxed);
        }
        values[res_id] = acc;
        break;
      }
      case OpFNegate: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = get_val(b, iv.w[3]);
        if (!v) { set_err(err_buf, err_cap, "OpFNegate missing operand"); return 3; }
        if (int rc = require_result(iv.w[1], v->type, "OpFNegate", "the operand type")) return rc;
        values[iv.w[2]] = b.fneg(v, kFmfRelaxed);
        break;
      }
      case OpSNegate: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = get_val(b, iv.w[3]);
        if (!v) { set_err(err_buf, err_cap, "OpSNegate missing operand"); return 3; }
        if (int rc = require_result(iv.w[1], v->type, "OpSNegate", "the operand type")) return rc;
        values[iv.w[2]] = b.binop(airbc::Sub, m.constNull(v->type), v);
        break;
      }
      case OpNot:
      case OpLogicalNot: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = get_val(b, iv.w[3]);
        if (!v) { set_err(err_buf, err_cap, "OpNot missing operand"); return 3; }
        if (int rc = require_result(iv.w[1], v->type, iv.op == OpNot ? "OpNot" : "OpLogicalNot", "the operand type")) return rc;
        values[iv.w[2]] = b.binop(airbc::Xor, v, splat_int(b, v->type, -1));
        break;
      }
      case OpIEqual: case OpINotEqual: case OpLogicalEqual: case OpLogicalNotEqual:
      case OpUGreaterThan: case OpUGreaterThanEqual: case OpULessThan: case OpULessThanEqual:
      case OpSGreaterThan: case OpSGreaterThanEqual: case OpSLessThan: case OpSLessThanEqual: {
        if (!need_wc(iv, 5)) return 1;
        auto *lhs = get_val(b, iv.w[3]), *rhs = get_val(b, iv.w[4]);
        if (!lhs || !rhs) { set_err(err_buf, err_cap, "icmp missing operand"); return 3; }
        if (int rc = require_cmp(iv, lhs, rhs)) return rc;
        values[iv.w[2]] = b.icmp(static_cast<uint8_t>(llvm_icmp_pred(iv.op)), lhs, rhs);
        if (sb_fits && parsed.sb_length_tests.count(iv.w[2])) values[iv.w[2]] = b.binop(airbc::Or, sb_fits, values[iv.w[2]]);
        break;
      }
      case OpFOrdEqual: case OpFUnordEqual:
      case OpFOrdNotEqual: case OpFUnordNotEqual:
      case OpFOrdLessThan: case OpFUnordLessThan:
      case OpFOrdLessThanEqual: case OpFUnordLessThanEqual:
      case OpFOrdGreaterThan: case OpFUnordGreaterThan:
      case OpFOrdGreaterThanEqual: case OpFUnordGreaterThanEqual:
      case OpLessOrGreater: case OpOrdered: case OpUnordered: {
        if (!need_wc(iv, 5)) return 1;
        auto *lhs = get_val(b, iv.w[3]), *rhs = get_val(b, iv.w[4]);
        if (!lhs || !rhs) { set_err(err_buf, err_cap, "fcmp missing operand"); return 3; }
        if (int rc = require_cmp(iv, lhs, rhs)) return rc;
        values[iv.w[2]] = b.fcmp(static_cast<uint8_t>(llvm_fcmp_pred(iv.op)), lhs, rhs, airbc::FMF_Strict);
        break;
      }
      case OpSignBitSet: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = get_val(b, iv.w[3]);
        if (!v) { set_err(err_buf, err_cap, "OpSignBitSet missing operand"); return 3; }
        if (int rc = require_ty(v->type, ElemCat::Fp, kAnyLanes, kWFp, kWAll, "OpSignBitSet operand")) return rc;
        if (int rc = require_result(iv.w[1], bool_like(v->type), "OpSignBitSet", "bool with the operand's component count")) return rc;
        airbc::Type *selem = ty_elem(v->type);
        airbc::Type *ielem = m.intTy(selem->kind == airbc::Type::Half ? 16 : 32);
        airbc::Type *ity = (v->type->kind == airbc::Type::Vector) ? m.vecTy(ielem, v->type->n) : ielem;
        auto *bits = b.cast(airbc::BitCast, v, ity);
        values[iv.w[2]] = b.icmp(40 /*SLT*/, bits, m.constNull(ity));
        break;
      }
      case OpIsNan: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = get_val(b, iv.w[3]);
        if (!v) { set_err(err_buf, err_cap, "OpIsNan missing operand"); return 3; }
        if (int rc = require_ty(v->type, ElemCat::Fp, kAnyLanes, kWFp, kWAll, "OpIsNan operand")) return rc;
        if (int rc = require_result(iv.w[1], bool_like(v->type), "OpIsNan", "bool with the operand's component count")) return rc;
        values[iv.w[2]] = emit_fp_classify_bits(b, v, /*check_inf=*/false);
        break;
      }
      case OpIsInf: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = get_val(b, iv.w[3]);
        if (!v) { set_err(err_buf, err_cap, "OpIsInf missing operand"); return 3; }
        if (int rc = require_ty(v->type, ElemCat::Fp, kAnyLanes, kWFp, kWAll, "OpIsInf operand")) return rc;
        if (int rc = require_result(iv.w[1], bool_like(v->type), "OpIsInf", "bool with the operand's component count")) return rc;
        values[iv.w[2]] = emit_fp_classify_bits(b, v, /*check_inf=*/true);
        break;
      }
      case OpAny:
      case OpAll: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = get_val(b, iv.w[3]);
        if (!v || v->type->kind != airbc::Type::Vector || v->type->n == 0) { set_err(err_buf, err_cap, "OpAny/OpAll invalid operand"); return 3; }
        if (int rc = require_result(iv.w[1], m.intTy(1), iv.op == OpAny ? "OpAny" : "OpAll", "a bool scalar")) return rc;
        airbc::Value *acc = b.extractElement(v, m.constInt(i32, 0));
        for (unsigned l = 1; l < v->type->n; ++l) {
          acc = b.binop(iv.op == OpAny ? airbc::Or : airbc::And, acc, b.extractElement(v, m.constInt(i32, l)));
        }
        values[iv.w[2]] = acc;
        break;
      }
      case OpCopyObject:
        if (!need_wc(iv, 4)) return 1;
        values[iv.w[2]] = get_val(b, iv.w[3]);
        if (mat_layout_ptrs.count(iv.w[3])) mat_layout_ptrs[iv.w[2]] = mat_layout_ptrs[iv.w[3]];
        if (rm_col_ptrs.count(iv.w[3])) rm_col_ptrs[iv.w[2]] = rm_col_ptrs[iv.w[3]];
        // a copied pointer keeps its pointee's SPIR-V type: an access chain through it remaps struct members past AIR's padding fields
        // as it does through the original (without it the chain indexed the padding and read the wrong member)
        if (ptr_spv_elem_tid.count(iv.w[3])) ptr_spv_elem_tid[iv.w[2]] = ptr_spv_elem_tid[iv.w[3]];
        else if (global_vars.count(iv.w[3])) ptr_spv_elem_tid[iv.w[2]] = global_vars[iv.w[3]].pointee_type_id;
        else if (types.count(iv.w[1]) && types[iv.w[1]].kind == SpvType::Pointer) ptr_spv_elem_tid[iv.w[2]] = types[iv.w[1]].elem_id;
        if (vp_bi_scalar_ptrs.count(iv.w[3])) vp_bi_scalar_ptrs.insert(iv.w[2]);
        if (vp_bi_vec4_ptrs.count(iv.w[3])) vp_bi_vec4_ptrs.insert(iv.w[2]);
        if (sampled_images.count(iv.w[3])) sampled_images[iv.w[2]] = sampled_images[iv.w[3]];
        if (sampled_var_pairs.count(iv.w[3])) sampled_var_pairs[iv.w[2]] = sampled_var_pairs[iv.w[3]];
        if (sampled_val_pairs.count(iv.w[3])) sampled_val_pairs[iv.w[2]] = sampled_val_pairs[iv.w[3]];
        if (res_array_elem_ptrs.count(iv.w[3])) res_array_elem_ptrs[iv.w[2]] = res_array_elem_ptrs[iv.w[3]];
        if (res_array_sampled_elems.count(iv.w[3])) res_array_sampled_elems[iv.w[2]] = res_array_sampled_elems[iv.w[3]];
        if (image_texel_ptrs.count(iv.w[3])) image_texel_ptrs[iv.w[2]] = image_texel_ptrs[iv.w[3]];
        if (composite_elems.count(iv.w[3])) composite_elems[iv.w[2]] = composite_elems[iv.w[3]];
        if (res_ptrs.count(iv.w[3])) res_ptrs[iv.w[2]] = res_ptrs[iv.w[3]];
        if (res_smp_ptrs.count(iv.w[3])) res_smp_ptrs[iv.w[2]] = res_smp_ptrs[iv.w[3]];
        if (res_array_vars.count(iv.w[3])) res_array_vars[iv.w[2]] = res_array_vars[iv.w[3]];
        if (border_smp_w_ptrs.count(iv.w[3])) border_smp_w_ptrs[iv.w[2]] = border_smp_w_ptrs[iv.w[3]];
        if (res_array_buf_bias.count(iv.w[3])) res_array_buf_bias[iv.w[2]] = res_array_buf_bias[iv.w[3]];
        break;
      case OpArrayLength:
        // Refused on purpose, in both binding modes. Metal has no in-shader buffer length: SPIRV-Cross's MSL reads it from
        // `spvBufferSizeConstants`, a uint per buffer that the API side fills (an argument-buffer member [[id(n)]] plus a
        // discrete [[buffer(25)]]). The engine binds no such table: the .metal reflection gives that member kind "?"
        // (ibuilder-shader finish/reflect.rs), which nvn_refl.m refuses ("B binding kind ? not implemented"), and build.rs
        // keeps `[[buffer(25)]]` MSL off AIR. Game shaders never hold this opcode (Ryujinx's SPIR-V backend reads storage
        // sizes from the c0 table instead). A size read from an unbound buffer would be garbage, so the shader stays
        // refused until the engine binds a size table; the message is the corpus census bucket.
        set_err(err_buf, err_cap, "OpArrayLength not supported");
        return 2;
      case OpBitFieldUExtract:
      case OpBitFieldSExtract:
      case OpBitFieldInsert: {
        const bool is_insert = (iv.op == OpBitFieldInsert);
        const std::string on = is_insert ? "OpBitFieldInsert"
                             : (iv.op == OpBitFieldSExtract) ? "OpBitFieldSExtract" : "OpBitFieldUExtract";
        if (!need_wc(iv, is_insert ? 7 : 6)) return 1;
        auto *base = need_val(b, iv.w[3]);
        auto *ins = is_insert ? need_val(b, iv.w[4]) : nullptr;
        auto *off = need_val(b, iv.w[is_insert ? 5 : 4]);
        auto *cnt = need_val(b, iv.w[is_insert ? 6 : 5]);
        auto *ty = base->type;
        if (int rc = require_ty(ty, ElemCat::Int, kAnyLanes, kWAll, kWAll, on + " Base")) return rc;
        // Offset and Count: integer scalars of any width (read as unsigned), independent of Base's width.
        if (int rc = require_ty(off->type, ElemCat::Int, 1, kWAll, kWAll, on + " Offset")) return rc;
        if (int rc = require_ty(cnt->type, ElemCat::Int, 1, kWAll, kWAll, on + " Count")) return rc;
        if (ins && ins->type != ty) { set_err(err_buf, err_cap, on + " Insert type must match Base (malformed SPIR-V)"); return 3; }
        if (int rc = require_result(iv.w[1], ty, on, "the Base type")) return rc;
        auto *elem_ty = ty_elem(ty);
        auto splat_if = [&](airbc::Value *s) {
          if (ty->kind != airbc::Type::Vector || s->type == ty) return s;
          airbc::Value *v = m.constUndef(ty);
          for (unsigned l = 0; l < ty->n; ++l) v = b.insertElement(v, s, m.constInt(i32, l));
          return v;
        };
        auto *voff = splat_if(resize_int(b, off, elem_ty, /*is_signed=*/false));
        auto *vcnt = splat_if(resize_int(b, cnt, elem_ty, /*is_signed=*/false));
        auto *cw = splat_if(m.constInt(elem_ty, static_cast<int64_t>(elem_ty->n)));
        if (!is_insert) {
          // (Base << (W - Offset - Count)) >> (W - Count), arithmetic for SExtract; Count == 0 -> 0.
          auto *sh_l = b.binop(airbc::Sub, cw, b.binop(airbc::Add, voff, vcnt));
          auto *sh_r = b.binop(airbc::Sub, cw, vcnt);
          auto *left = b.binop(airbc::Shl, base, sh_l);
          auto *ext = shift_right(b, iv.op == OpBitFieldSExtract, left, sh_r);
          values[iv.w[2]] = guard_count_zero(b, vcnt, m.constNull(ty), ext);
        } else {
          // (Base & ~mask) | ((Insert << Offset) & mask), mask = ((1 << Count) - 1) << Offset; Count == 0 -> Base
          // (Offset may then equal W, so the shifts by Offset are poison without the guard).
          auto *one = splat_if(m.constInt(elem_ty, 1));
          auto *all1 = splat_if(m.constInt(elem_ty, -1));
          auto *mask_lo = b.select(b.icmp(35 /*UGE*/, vcnt, cw), all1, b.binop(airbc::Sub, b.binop(airbc::Shl, one, vcnt), one));
          auto *mask = b.binop(airbc::Shl, mask_lo, voff);
          auto *cleared = b.binop(airbc::And, base, b.binop(airbc::Xor, mask, all1));
          auto *placed = b.binop(airbc::And, b.binop(airbc::Shl, ins, voff), mask);
          values[iv.w[2]] = guard_count_zero(b, vcnt, base, b.binop(airbc::Or, cleared, placed));
        }
        break;
      }
      case OpBitReverse:
      case OpBitCount: {
        if (!need_wc(iv, 4)) return 1;
        auto *v = need_val(b, iv.w[3]);
        auto *rty = types[iv.w[1]].air_ty;
        const std::string on = (iv.op == OpBitReverse) ? "OpBitReverse" : "OpBitCount";
        if (int rc = require_ty(v->type, ElemCat::Int, kAnyLanes, kWAll, kWAll, on + " Base")) return rc;
        if (int rc = require_ty(rty, ElemCat::Int, ty_lanes(v->type), kWAll, kWAll, on + " Result")) return rc;
        if (iv.op == OpBitReverse) {
          if (int rc = require_result(iv.w[1], v->type, on, "the Base type")) return rc;
        }
        auto *velem = ty_elem(v->type);
        auto *relem = ty_elem(rty);
        const char *iname = (iv.op == OpBitReverse) ? "air.reverse_bits." : "air.popcount.";
        auto *fn_i = get_or_declare_intrinsic(m, std::string(iname) + air_type_suffix(v->type), v->type, {v->type}, false, false, false, &intrinsic_cache);
        airbc::Value *out = b.call(fn_i, {v});
        if (iv.op == OpBitCount && v->type != rty) {
          if (relem->n < velem->n) out = b.cast(airbc::Trunc, out, rty);
          else if (relem->n > velem->n) out = b.cast(airbc::ZExt, out, rty);
        }
        values[iv.w[2]] = out;
        break;
      }
      case OpSelect: {
        if (!need_wc(iv, 6)) return 1;
        auto *cond = need_val(b, iv.w[3]);
        auto *tv = need_val(b, iv.w[4]);
        auto *fv = need_val(b, iv.w[5]);
        if (tv->type != fv->type) { set_err(err_buf, err_cap, "OpSelect object types differ (malformed SPIR-V)"); return 3; }
        if (cond->type != m.intTy(1) && cond->type != bool_like(tv->type)) {
          set_err(err_buf, err_cap, "OpSelect Condition must be a bool or a bool vector matching the Result (malformed SPIR-V)");
          return 3;
        }
        if (int rc = require_result(iv.w[1], tv->type, "OpSelect", "the object type")) return rc;
        auto cit = consts.find(iv.w[3]);
        if (cond && cond->type && cond->type->kind == airbc::Type::Int &&
            cit != consts.end() && !cit->second.is_spec && !cit->second.is_composite) {
          uint64_t cv = cit->second.is_null ? 0 : cit->second.raw;
          values[iv.w[2]] = (cv != 0) ? tv : fv;
        } else {
          values[iv.w[2]] = b.select(cond, tv, fv, "", airbc::FMF_Strict);
        }
        break;
      }
      case OpBitcast: case OpConvertFToU: case OpConvertFToS:
      case OpConvertSToF: case OpConvertUToF:
      case OpUConvert: case OpSConvert: case OpFConvert:
      case OpConvertPtrToU: case OpConvertUToPtr: case OpQuantizeToF16: {
        if (!need_wc(iv, 4)) return 1;
        airbc::Type *dst = types[iv.w[1]].air_ty;
        auto *src = get_val(b, iv.w[3]);
        if (!dst || !src) { set_err(err_buf, err_cap, "cast missing source or result type"); return 3; }
        if (iv.op == OpQuantizeToF16) {
          if (int rc = require_ty(dst, ElemCat::Fp, kAnyLanes, kW32, kW32, "OpQuantizeToF16 Result")) return rc;
          if (src->type != dst) {
            set_err(err_buf, err_cap, "OpQuantizeToF16 Value type must match Result (malformed SPIR-V)");
            return 3;
          }
          const bool vec = (dst->kind == airbc::Type::Vector);
          auto *h = b.cast(airbc::FPTrunc, src, vec ? m.vecTy(m.halfTy(), dst->n) : m.halfTy());
          auto *q = b.cast(airbc::FPExt, h, dst);
          // SPIR-V: a Value whose magnitude is too small for a *normalized* f16 (|Value| < 2^-14) becomes a zero of the
          // same sign. The test is on the source, before rounding (as Mesa's fquantize2f16): inputs just below 2^-14
          // would otherwise round up to it. The GPU's fptrunc keeps f16 denormals, so flush here (integer compare: no
          // FP flags; NaN bit patterns exceed 2^-14 and pass through).
          auto *ity = vec ? m.vecTy(i32, dst->n) : i32;
          auto *sbits = b.cast(airbc::BitCast, src, ity);
          auto *mag = b.binop(airbc::And, sbits, splat_int(b, ity, 0x7fffffff));
          auto *tiny = b.icmp(36 /*ULT*/, mag, splat_int(b, ity, 0x38800000));  // 2^-14 as f32 bits
          auto *signed_zero = b.cast(airbc::BitCast, b.binop(airbc::And, sbits, splat_int(b, ity, -0x80000000LL)), dst);
          values[iv.w[2]] = b.select(tiny, signed_zero, q);
          break;
        }
        {
          // Numeric conversions: element category and lane count are fixed by the spec (3 when violated).
          const char *cn = nullptr;
          ElemCat from = ElemCat::Fp, to = ElemCat::Fp;
          switch (iv.op) {
            case OpConvertFToU: cn = "OpConvertFToU"; from = ElemCat::Fp; to = ElemCat::Int; break;
            case OpConvertFToS: cn = "OpConvertFToS"; from = ElemCat::Fp; to = ElemCat::Int; break;
            case OpConvertSToF: cn = "OpConvertSToF"; from = ElemCat::Int; to = ElemCat::Fp; break;
            case OpConvertUToF: cn = "OpConvertUToF"; from = ElemCat::Int; to = ElemCat::Fp; break;
            case OpUConvert: cn = "OpUConvert"; from = ElemCat::Int; to = ElemCat::Int; break;
            case OpSConvert: cn = "OpSConvert"; from = ElemCat::Int; to = ElemCat::Int; break;
            case OpFConvert: cn = "OpFConvert"; from = ElemCat::Fp; to = ElemCat::Fp; break;
            default: break;
          }
          if (cn) {
            const std::string on(cn);
            if (int rc = require_ty(dst, to, kAnyLanes, kWAll, kWAll, on + " Result")) return rc;
            if (int rc = require_ty(src->type, from, ty_lanes(dst), kWAll, kWAll, on + " operand")) return rc;
          }
        }
        if (src->type == dst) { values[iv.w[2]] = src; break; }
        if (iv.op == OpBitcast) {
          // OpBitcast between a pointer (PhysicalStorageBuffer, a buffer reference) and integers (a u64, or GLSL's uvec2
          // form) is no LLVM bitcast ("Invalid cast": Metal refused the library with "Failed to materializeAll"): it is
          // inttoptr / ptrtoint through an i64, as `xcrun metal` does for a device pointer cast to and from ulong.
          const bool dst_ptr = dst->kind == airbc::Type::Pointer, src_ptr = src->type->kind == airbc::Type::Pointer;
          if (dst_ptr != src_ptr) {
            auto *i64 = m.intTy(64);
            if (dst_ptr) {
              airbc::Value *bits = src;
              if (src->type != i64) bits = b.cast(airbc::BitCast, src, i64);
              values[iv.w[2]] = b.cast(airbc::IntToPtr, bits, dst);
            } else {
              airbc::Value *bits = b.cast(airbc::PtrToInt, src, i64);
              values[iv.w[2]] = (dst == i64) ? bits : b.cast(airbc::BitCast, bits, dst);
            }
            break;
          }
          if (dst_ptr && src_ptr && dst->n != src->type->n) {
            values[iv.w[2]] = b.cast(airbc::AddrSpaceCast, src, dst);
            break;
          }
        }
        airbc::CastOpc cop = airbc::BitCast;
        if (iv.op == OpConvertFToU) cop = airbc::FPToUI;
        else if (iv.op == OpConvertFToS) cop = airbc::FPToSI;
        else if (iv.op == OpConvertSToF) cop = airbc::SIToFP;
        else if (iv.op == OpConvertUToF) cop = airbc::UIToFP;
        else if (iv.op == OpConvertPtrToU) cop = airbc::PtrToInt;
        else if (iv.op == OpConvertUToPtr) cop = airbc::IntToPtr;
        else if (iv.op == OpFConvert) cop = (dst->kind == airbc::Type::Half || (dst->kind == airbc::Type::Vector && dst->elem && dst->elem->kind == airbc::Type::Half)) ? airbc::FPTrunc : airbc::FPExt;
        else if (iv.op == OpUConvert || iv.op == OpSConvert) {
          unsigned sw = (src->type->kind == airbc::Type::Vector && src->type->elem) ? src->type->elem->n : src->type->n;
          unsigned dw = (dst->kind == airbc::Type::Vector && dst->elem) ? dst->elem->n : dst->n;
          cop = (dw < sw) ? airbc::Trunc : (iv.op == OpSConvert ? airbc::SExt : airbc::ZExt);
        }
        values[iv.w[2]] = b.cast(cop, src, dst);
        break;
      }
      case OpCompositeConstruct: {
        airbc::Type *ty = types[iv.w[1]].air_ty;
        if (!ty || (ty->kind != airbc::Type::Vector && ty->kind != airbc::Type::Struct && ty->kind != airbc::Type::Array)) {
          set_err(err_buf, err_cap, "OpCompositeConstruct of a non-composite type");
          return 3;
        }
        // explicit-offset structs have padding fields between members, stride-wrapped arrays a wrapper around each element
        const SpvType &cty = types[iv.w[1]];
        const std::vector<uint32_t> *cmap = (ty->kind == airbc::Type::Struct && !cty.member_air_idx.empty()) ? &cty.member_air_idx : nullptr;
        const bool cwrapped = ty->kind == airbc::Type::Array && cty.stride_wrapped;
        if (ty->kind != airbc::Type::Vector && static_cast<size_t>(iv.wc - 3) != (cmap ? cmap->size() : ty->kind == airbc::Type::Struct ? ty->elems.size() : size_t(ty->n))) {
          set_err(err_buf, err_cap, "OpCompositeConstruct with the wrong number of constituents");
          return 3;
        }
        std::vector<airbc::Value *> elems;
        if (ty->kind == airbc::Type::Vector) {
          airbc::Value *vec = m.constUndef(ty);
          unsigned dst_lane = 0;
          for (uint16_t j = 3; j < iv.wc; ++j) {
            auto *opv = need_val(b, iv.w[j]);
            if (opv->type->kind == airbc::Type::Vector) {
              for (unsigned l = 0; l < opv->type->n && dst_lane < ty->n; ++l) {
                auto *ex = b.extractElement(opv, m.constInt(i32, l));
                elems.push_back(ex);
                vec = b.insertElement(vec, ex, m.constInt(i32, dst_lane++));
              }
            } else if (dst_lane < ty->n) {
              elems.push_back(opv);
              vec = b.insertElement(vec, opv, m.constInt(i32, dst_lane++));
            }
          }
          values[iv.w[2]] = vec;
        } else {
          airbc::Value *agg = m.constUndef(ty);
          for (uint16_t j = 3; j < iv.wc; ++j) {
            auto *opv = need_val(b, iv.w[j]);
            elems.push_back(opv);
            uint32_t k = static_cast<uint32_t>(j - 3);
            airbc::Value *slot = opv;
            if (cwrapped) slot = b.insertValue(m.constUndef(ty->elem), opv, {0u});
            agg = b.insertValue(agg, slot, {cmap ? (*cmap)[k] : k});
          }
          values[iv.w[2]] = agg;
        }
        composite_elems[iv.w[2]] = std::move(elems);
        break;
      }
      case OpCompositeExtract: {
        if (!need_wc(iv, 4)) return 1;
        if (iv.wc == 5) {
          auto ce_it = composite_elems.find(iv.w[3]);
          if (ce_it != composite_elems.end()) {
            uint32_t idx = iv.w[4];
            airbc::Type *rty = types[iv.w[1]].air_ty;
            if (idx < ce_it->second.size() && ce_it->second[idx] && ce_it->second[idx]->type == rty) {
              values[iv.w[2]] = ce_it->second[idx];
              break;
            }
          }
        }
        airbc::Value *cur = get_val(b, iv.w[3]);
        if (!cur) { set_err(err_buf, err_cap, "OpCompositeExtract missing composite"); return 3; }
        for (uint16_t j = 4; j < iv.wc; ++j) {
          uint32_t idx = iv.w[j];
          if (cur->type->kind == airbc::Type::Vector) {
            if (idx >= 4) { set_err(err_buf, err_cap, "OpCompositeExtract vector OOB"); return 3; }
            uint32_t clamped_idx = (idx < cur->type->n) ? idx : 0u;
            cur = b.extractElement(cur, m.constInt(i32, clamped_idx));
          } else if (cur->type->kind == airbc::Type::Struct) {
            uint32_t air_idx = idx;
            if (auto st_it = air_ty_to_spv_id.find(cur->type); st_it != air_ty_to_spv_id.end()) {
              const auto &st = types[st_it->second];
              if (!st.member_air_idx.empty()) {
                if (idx >= st.member_air_idx.size()) { set_err(err_buf, err_cap, "OpCompositeExtract struct OOB"); return 3; }
                air_idx = st.member_air_idx[idx];
              }
            }
            if (air_idx >= cur->type->elems.size()) { set_err(err_buf, err_cap, "OpCompositeExtract struct OOB"); return 3; }
            cur = b.extractValue(cur, {air_idx});
          } else if (cur->type->kind == airbc::Type::Array) {
            if (auto st_it = air_ty_to_spv_id.find(cur->type); st_it != air_ty_to_spv_id.end() && types[st_it->second].stride_wrapped) {
              set_err(err_buf, err_cap, "OpCompositeExtract on stride-wrapped array not supported");
              return 2;
            }
            if (cur->type->n > 0 && idx >= cur->type->n) { set_err(err_buf, err_cap, "OpCompositeExtract array OOB"); return 3; }
            cur = b.extractValue(cur, {idx});
          } else {
            set_err(err_buf, err_cap, "OpCompositeExtract non-composite");
            return 3;
          }
        }
        if (depth == 0) {
          auto *snapped = apply_zsnap(b, iv.w[2], cur);
          if (!snapped) return 3;
          cur = snapped;
        }
        values[iv.w[2]] = cur;
        break;
      }
      case OpCompositeInsert: {
        if (!need_wc(iv, 5)) return 1;
        auto *val = get_val(b, iv.w[3]);
        auto *agg = get_val(b, iv.w[4]);
        if (!val || !agg) { set_err(err_buf, err_cap, "OpCompositeInsert missing operand"); return 3; }
        if (iv.wc == 6 && agg->type->kind == airbc::Type::Vector) {
          if (iv.w[5] >= agg->type->n) { set_err(err_buf, err_cap, "OpCompositeInsert vector OOB"); return 3; }
          values[iv.w[2]] = b.insertElement(agg, val, m.constInt(i32, iv.w[5]));
        } else {
          // Walk down nested aggregates; if the final index hits a Vector inside Struct/Array, extract+insertElement+insertValue
          std::vector<uint32_t> path;
          airbc::Type *cur_ty = agg->type;
          for (uint16_t j = 5; j < iv.wc; ++j) {
            uint32_t idx = iv.w[j];
            if (cur_ty->kind == airbc::Type::Struct) {
              uint32_t air_idx = idx;
              if (auto st_it = air_ty_to_spv_id.find(cur_ty); st_it != air_ty_to_spv_id.end()) {
                const auto &st = types[st_it->second];
                if (!st.member_air_idx.empty()) {
                  if (idx >= st.member_air_idx.size()) { set_err(err_buf, err_cap, "OpCompositeInsert struct OOB"); return 3; }
                  air_idx = st.member_air_idx[idx];
                }
              }
              if (air_idx >= cur_ty->elems.size()) { set_err(err_buf, err_cap, "OpCompositeInsert struct OOB"); return 3; }
              path.push_back(air_idx);
              cur_ty = cur_ty->elems[air_idx];
            } else if (cur_ty->kind == airbc::Type::Array) {
              if (auto st_it = air_ty_to_spv_id.find(cur_ty); st_it != air_ty_to_spv_id.end() && types[st_it->second].stride_wrapped) {
                set_err(err_buf, err_cap, "OpCompositeInsert on stride-wrapped array not supported");
                return 2;
              }
              if (cur_ty->n > 0 && idx >= cur_ty->n) { set_err(err_buf, err_cap, "OpCompositeInsert array OOB"); return 3; }
              path.push_back(idx);
              cur_ty = cur_ty->elem;
            } else if (cur_ty->kind == airbc::Type::Vector && j + 1 == iv.wc) {
              if (idx >= cur_ty->n) { set_err(err_buf, err_cap, "OpCompositeInsert nested vector OOB"); return 3; }
              auto *vec = b.extractValue(agg, path);
              auto *new_vec = b.insertElement(vec, val, m.constInt(i32, idx));
              values[iv.w[2]] = b.insertValue(agg, new_vec, path);
              path.clear();
              break;
            } else {
              set_err(err_buf, err_cap, "OpCompositeInsert invalid path");
              return 3;
            }
          }
          if (!path.empty()) {
            values[iv.w[2]] = b.insertValue(agg, val, path);
          } else if (iv.wc == 5) {
            values[iv.w[2]] = val;
          }
        }
        break;
      }
      case OpVectorShuffle: {
        auto *va = need_val(b, iv.w[3]);
        auto *vb = need_val(b, iv.w[4]);
        auto *rty = types[iv.w[1]].air_ty;
        if (!rty || rty->kind != airbc::Type::Vector ||
            va->type->kind != airbc::Type::Vector || vb->type->kind != airbc::Type::Vector ||
            va->type->elem != vb->type->elem || va->type->elem != rty->elem ||
            iv.wc <= 5 || static_cast<unsigned>(iv.wc - 5) != rty->n) {
          set_err(err_buf, err_cap, "OpVectorShuffle invalid operand or result type");
          return 3;
        }
        unsigned na = va->type->n;
        unsigned nb = vb->type->n;
        unsigned max_n = std::max(na, nb);
        auto widen_vec = [&](airbc::Value *v) -> airbc::Value * {
          if (v->type->n == max_n) return v;
          std::vector<airbc::Constant *> wmask;
          wmask.reserve(max_n);
          for (unsigned l = 0; l < max_n; ++l) {
            wmask.push_back(l < v->type->n ? m.constInt(i32, l) : m.constUndef(i32));
          }
          return b.shuffleVector(v, m.constUndef(v->type), m.constAggregate(m.vecTy(i32, max_n), std::move(wmask)));
        };
        airbc::Value *wa = widen_vec(va);
        airbc::Value *wb = widen_vec(vb);
        std::vector<airbc::Constant *> mask;
        mask.reserve(iv.wc - 5);
        for (uint16_t j = 5; j < iv.wc; ++j) {
          uint32_t idx = iv.w[j];
          if (idx != 0xFFFFFFFFu && idx >= na + nb) {
            set_err(err_buf, err_cap, "OpVectorShuffle component out of range");
            return 3;
          }
          if (idx == 0xFFFFFFFFu) {
            mask.push_back(m.constUndef(i32));
          } else {
            uint32_t mapped = (idx >= na) ? (idx - na + max_n) : idx;
            mask.push_back(m.constInt(i32, mapped));
          }
        }
        values[iv.w[2]] = b.shuffleVector(wa, wb, m.constAggregate(m.vecTy(i32, static_cast<unsigned>(mask.size())), mask));
        break;
      }
      case OpVectorExtractDynamic:
        values[iv.w[2]] = b.extractElement(need_val(b, iv.w[3]), need_val(b, iv.w[4]));
        break;
      case OpVectorInsertDynamic:
        values[iv.w[2]] = b.insertElement(need_val(b, iv.w[3]), need_val(b, iv.w[4]), need_val(b, iv.w[5]));
        break;
      case OpSampledImage:
        sampled_images[iv.w[2]] = {iv.w[3], iv.w[4]};
        if (res_array_buf_bias.count(iv.w[3])) res_array_buf_bias[iv.w[2]] = res_array_buf_bias[iv.w[3]];
        break;
      case OpImage:
        values[iv.w[2]] = sampled_images.count(iv.w[3]) ? get_val(b, sampled_images[iv.w[3]].first) : get_val(b, iv.w[3]);
        if (res_array_buf_bias.count(iv.w[3])) res_array_buf_bias[iv.w[2]] = res_array_buf_bias[iv.w[3]];
        break;
        case OpImageSampleImplicitLod:
        case OpImageSampleExplicitLod:
        case OpImageSampleDrefImplicitLod:
        case OpImageSampleDrefExplicitLod:
        case OpImageSampleProjImplicitLod:
        case OpImageSampleProjExplicitLod:
        case OpImageSampleProjDrefImplicitLod:
        case OpImageSampleProjDrefExplicitLod: {
          if (!need_wc(iv, 5)) return 1;
          uint32_t res_tid = iv.w[1], res_id = iv.w[2], si_id = iv.w[3], coord_id = iv.w[4];
          // Guard: only float32 result element type supported
          const auto &rty_spv = types[res_tid];
          const auto &relem_spv = (rty_spv.kind == SpvType::Vector && types.count(rty_spv.elem_id)) ? types[rty_spv.elem_id] : rty_spv;
          if (relem_spv.kind != SpvType::Float || relem_spv.width != 32) {
            set_err(err_buf, err_cap, "OpImageSample non-float32 result type not supported");
            return 2;
          }
          bool is_proj = (iv.op == OpImageSampleProjImplicitLod || iv.op == OpImageSampleProjExplicitLod ||
                          iv.op == OpImageSampleProjDrefImplicitLod || iv.op == OpImageSampleProjDrefExplicitLod);
          bool is_dref = (iv.op == OpImageSampleDrefImplicitLod || iv.op == OpImageSampleDrefExplicitLod ||
                          iv.op == OpImageSampleProjDrefImplicitLod || iv.op == OpImageSampleProjDrefExplicitLod);
          airbc::Value *tex = nullptr, *smp = nullptr;
          if (sampled_images.count(si_id)) {
            tex = need_val(b, sampled_images[si_id].first);
            smp = need_val(b, sampled_images[si_id].second);
          } else if (sampled_val_pairs.count(si_id)) {
            tex = sampled_val_pairs[si_id].first;
            smp = sampled_val_pairs[si_id].second;
          }
          if (!tex || !smp) { set_err(err_buf, err_cap, "OpImageSample missing texture/sampler"); return 3; }
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          if (!is_valid_metal_image_type(itype) ||
              (itype.image_dim != Dim_1D && itype.image_dim != Dim_2D && itype.image_dim != Dim_3D && itype.image_dim != Dim_Cube) ||
              itype.image_ms ||
              (itype.image_dim == Dim_1D && (itype.image_arrayed || itype.image_depth == 1)) ||
              (is_proj && (itype.image_arrayed || itype.image_dim == Dim_Cube)) ||
              (is_dref && itype.image_depth != 1) ||
              (is_dref && itype.image_dim != Dim_2D && itype.image_dim != Dim_Cube)) {
            set_err(err_buf, err_cap, "OpImageSample unsupported image dimension, ms, or depth mismatch");
            return 2;
          }
          // the float result above is the image's texel only for a float image (an integer or half texture samples as its own type)
          if (image_texel_kind(itype, types) != TexelKind::F32) {
            set_err(err_buf, err_cap, "OpImageSample of a non-float32 image not supported");
            return 2;
          }
          auto *coord = need_val(b, coord_id);
          auto *f32 = m.floatTy();
          auto *f4 = m.vecTy(f32, 4);
          auto *i1 = m.intTy(1);
          auto *i2 = m.vecTy(i32, 2);
          auto *i3 = m.vecTy(i32, 3);
          uint32_t op_word_idx = is_dref ? 6 : 5;
          bool has_lod = false, has_bias = false, has_grad = false, has_min_lod = false;
          airbc::Value *lod_v = m.constFloat(0.0f);
          airbc::Value *min_lod_v = m.constFloat(0.0f);
          airbc::Value *grad_dx = nullptr, *grad_dy = nullptr;
          airbc::Value *const_off_v = nullptr;
          {
            ImageOperands io;
            if (int rc = parse_image_operands(iv, op_word_idx, "OpImageSample", io, err_buf, err_cap)) return rc;
            // The grammar makes the mask of the *ExplicitLod forms mandatory but cannot say that it must carry Lod or
            // Grad (the spec's rule), so that is checked here, for all four explicit forms.
            const bool is_explicit = (iv.op == OpImageSampleExplicitLod || iv.op == OpImageSampleDrefExplicitLod ||
                                      iv.op == OpImageSampleProjExplicitLod || iv.op == OpImageSampleProjDrefExplicitLod);
            if (is_explicit && !io.has(ImgOp_Lod) && !io.has(ImgOp_Grad)) {
              set_err(err_buf, err_cap, "OpImageSample*ExplicitLod image operands carry neither Lod nor Grad (malformed SPIR-V)");
              return 3;
            }
            constexpr uint32_t kSampleOps = ImgOp_Bias | ImgOp_Lod | ImgOp_Grad | ImgOp_ConstOffset | ImgOp_Offset |
                                            ImgOp_ConstOffsets | ImgOp_Sample | ImgOp_MinLod;
            if (io.mask & ~kSampleOps) {
              set_err(err_buf, err_cap, "OpImageSample unsupported image operand mask");
              return 2;
            }
            if (io.has(ImgOp_Bias)) { has_bias = true; lod_v = need_val(b, io.id(iv, ImgOp_Bias)); }
            if (io.has(ImgOp_Lod)) { has_lod = true; lod_v = need_val(b, io.id(iv, ImgOp_Lod)); }
            if (io.has(ImgOp_Grad)) {
              has_grad = true;
              grad_dx = need_val(b, io.id(iv, ImgOp_Grad, 0));
              grad_dy = need_val(b, io.id(iv, ImgOp_Grad, 1));
            }
            if (io.has(ImgOp_ConstOffset)) const_off_v = need_val(b, io.id(iv, ImgOp_ConstOffset));
            if (io.has(ImgOp_Offset)) const_off_v = need_val(b, io.id(iv, ImgOp_Offset));
            if (io.has(ImgOp_ConstOffsets)) { set_err(err_buf, err_cap, "OpImageSample ConstOffsets not supported"); return 2; }
            if (io.has(ImgOp_MinLod)) { has_min_lod = true; min_lod_v = need_val(b, io.id(iv, ImgOp_MinLod)); }
            (void)has_bias;
          }
          if (has_grad && (is_dref || itype.image_depth == 1 || itype.image_dim == Dim_1D)) {
            set_err(err_buf, err_cap, "OpImageSample Dref/Depth/1D+Grad not supported");
            return 2;
          }
          if (has_grad && (!grad_dx || !grad_dy)) { set_err(err_buf, err_cap, "OpImageSample Grad missing operand"); return 3; }
          if (has_min_lod && !min_lod_v) { set_err(err_buf, err_cap, "OpImageSample MinLod missing operand"); return 3; }
          if (has_grad) {
            unsigned want_n = (itype.image_dim == Dim_3D || itype.image_dim == Dim_Cube) ? 3u : 2u;
            auto grad_ok = [&](airbc::Value *g) {
              return g && g->type && g->type->kind == airbc::Type::Vector && g->type->elem == f32 && g->type->n == want_n;
            };
            if (!grad_ok(grad_dx) || !grad_ok(grad_dy)) {
              set_err(err_buf, err_cap, "OpImageSample Grad vector dimension mismatch");
              return 3;
            }
          }
          if (const_off_v) {
            if (itype.image_dim == Dim_Cube || itype.image_dim == Dim_1D) {
              set_err(err_buf, err_cap, "OpImageSample Offset not supported for 1D/Cube");
              return 2;
            }
            unsigned want_off_lanes = (itype.image_dim == Dim_3D) ? 3u : 2u;
            if (!coord_matches(const_off_v, want_off_lanes, i32)) {
              set_err(err_buf, err_cap, "OpImageSample Offset type or dimension mismatch");
              return 2;
            }
          }
          airbc::Value *off2 = (const_off_v && itype.image_dim != Dim_3D) ? trim_coord(b, const_off_v, 2, i32) : m.constNull(i2);
          airbc::Value *off3 = (const_off_v && itype.image_dim == Dim_3D) ? trim_coord(b, const_off_v, 3, i32) : m.constNull(i3);
          bool returns_scalar_f32 = (is_dref || itype.image_depth == 1);
          auto *ret_pair = m.literalStructTy({returns_scalar_f32 ? f32 : f4, m.intTy(8)});
          auto *dref = is_dref ? need_val(b, iv.w[5]) : nullptr;
          unsigned want_coord_lanes = (itype.image_dim == Dim_1D ? 1u : (itype.image_dim == Dim_Cube || itype.image_dim == Dim_3D) ? 3u : 2u) + (itype.image_arrayed ? 1u : 0u);
          if (is_proj) {
            unsigned want_proj_lanes = want_coord_lanes + 1u;
            if (!coord_matches(coord, want_proj_lanes, f32)) {
              set_err(err_buf, err_cap, "OpImageSampleProj coordinate type or dimension mismatch");
              return 2;
            }
            auto *q = b.extractElement(coord, m.constInt(i32, want_coord_lanes));
            if (want_coord_lanes == 1u) {
              coord = b.binop(airbc::FDiv, b.extractElement(coord, m.constInt(i32, 0)), q, kFmfRelaxed);
            } else {
              auto *div_ty = m.vecTy(f32, want_coord_lanes);
              airbc::Value *nc = m.constUndef(div_ty);
              for (unsigned l = 0; l < want_coord_lanes; ++l) {
                auto *c_l = b.extractElement(coord, m.constInt(i32, l));
                nc = b.insertElement(nc, b.binop(airbc::FDiv, c_l, q, kFmfRelaxed), m.constInt(i32, l));
              }
              coord = nc;
            }
            if (is_dref && dref) {
              if (dref->type != f32) {
                set_err(err_buf, err_cap, "OpImageSample Dref must be float32");
                return 2;
              }
              dref = b.binop(airbc::FDiv, dref, q, kFmfRelaxed);
            }
          } else if (!coord_matches(coord, want_coord_lanes, f32)) {
            set_err(err_buf, err_cap, "OpImageSample coordinate type or dimension mismatch");
            return 2;
          }
          if ((has_lod || has_bias) && (!lod_v || lod_v->type != f32)) {
            set_err(err_buf, err_cap, "OpImageSample Lod/Bias must be float32");
            return 2;
          }
          if (has_min_lod && (!min_lod_v || min_lod_v->type != f32)) {
            set_err(err_buf, err_cap, "OpImageSample MinLod must be float32");
            return 2;
          }
          if (is_dref && (!dref || dref->type != f32)) {
            set_err(err_buf, err_cap, "OpImageSample Dref must be float32");
            return 2;
          }

          auto round_layer = [&](airbc::Builder &sb, airbc::Value *layer_f) -> airbc::Value * {
            auto *fn_rint = get_or_declare_intrinsic(m, "air.rint.f32", f32, {f32}, false, false, false, &intrinsic_cache);
            auto *rl = sb.call(fn_rint, {layer_f});
            return sb.cast(airbc::FPToSI, rl, i32);
          };
          auto emit_sample = [&](airbc::Builder &sb, airbc::Value *use_smp) -> airbc::Value * {
            if (has_grad) {
              auto *v2f = m.vecTy(f32, 2);
              auto *v3f = m.vecTy(f32, 3);
              if (itype.image_dim == Dim_Cube) { // Cube / CubeArray grad
                auto *c3 = trim_coord(sb, coord, 3, f32);
                if (itype.image_arrayed) {
                  auto *ai = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 3)));
                  auto *fn_samp = get_or_declare_intrinsic(
                      m, "air.sample_texture_cube_array_grad.v4f32", ret_pair,
                      {tex->type, samp_ptr_ty, v3f, i32, v3f, v3f, f32, i32}, false, true, false, &intrinsic_cache);
                  return sb.extractValue(sb.call(fn_samp, {tex, use_smp, c3, ai, grad_dx, grad_dy, min_lod_v, m.constInt(i32, 0)}), {0});
                }
                auto *fn_samp = get_or_declare_intrinsic(
                    m, "air.sample_texture_cube_grad.v4f32", ret_pair,
                    {tex->type, samp_ptr_ty, v3f, v3f, v3f, f32, i32}, false, true, false, &intrinsic_cache);
                return sb.extractValue(sb.call(fn_samp, {tex, use_smp, c3, grad_dx, grad_dy, min_lod_v, m.constInt(i32, 0)}), {0});
              }
              if (itype.image_dim == Dim_3D) { // 3D grad
                auto *c3 = trim_coord(sb, coord, 3, f32);
                auto *fn_samp = get_or_declare_intrinsic(
                    m, "air.sample_texture_3d_grad.v4f32", ret_pair,
                    {tex->type, samp_ptr_ty, v3f, v3f, v3f, f32, i1, i3, i32}, false, true, false, &intrinsic_cache);
                return sb.extractValue(sb.call(fn_samp, {tex, use_smp, c3, grad_dx, grad_dy, min_lod_v, m.constInt(i1, 1), off3, m.constInt(i32, 0)}), {0});
              }
              auto *uv = trim_coord(sb, coord, 2, f32);
              if (itype.image_arrayed) { // 2DArray grad
                auto *ai = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 2)));
                auto *fn_samp = get_or_declare_intrinsic(
                    m, "air.sample_texture_2d_array_grad.v4f32", ret_pair,
                    {tex->type, samp_ptr_ty, v2f, i32, v2f, v2f, f32, i1, i2, i32}, false, true, false, &intrinsic_cache);
                return sb.extractValue(sb.call(fn_samp, {tex, use_smp, uv, ai, grad_dx, grad_dy, min_lod_v, m.constInt(i1, 1), off2, m.constInt(i32, 0)}), {0});
              }
              auto *fn_samp = get_or_declare_intrinsic(
                  m, "air.sample_texture_2d_grad.v4f32", ret_pair,
                  {tex->type, samp_ptr_ty, v2f, v2f, v2f, f32, i1, i2, i32}, false, true, false, &intrinsic_cache);
              return sb.extractValue(sb.call(fn_samp, {tex, use_smp, uv, grad_dx, grad_dy, min_lod_v, m.constInt(i1, 1), off2, m.constInt(i32, 0)}), {0});
            }
            if (is_dref) {
              if (itype.image_dim == Dim_Cube) { // depthcube / depthcube_array sample_compare
                auto *c3 = trim_coord(sb, coord, 3, f32);
                if (itype.image_arrayed) {
                  auto *arr_i = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 3)));
                  auto *fn_samp = get_or_declare_intrinsic(
                      m, "air.sample_compare_depth_cube_array.f32", ret_pair,
                      {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 3), i32, f32, i1, f32, f32, i32},
                      false, true, false, &intrinsic_cache);
                  auto *call = sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), c3, arr_i, dref, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)});
                  return sb.extractValue(call, {0});
                }
                auto *fn_samp = get_or_declare_intrinsic(
                    m, "air.sample_compare_depth_cube.f32", ret_pair,
                    {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 3), f32, i1, f32, f32, i32},
                    false, true, false, &intrinsic_cache);
                auto *call = sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), c3, dref, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)});
                return sb.extractValue(call, {0});
              }
              auto *uv = trim_coord(sb, coord, 2, f32);
              if (itype.image_arrayed) {
                auto *arr_i = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 2)));
                auto *fn_samp = get_or_declare_intrinsic(
                    m, "air.sample_compare_depth_2d_array.f32", ret_pair,
                    {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 2), i32, f32, i1, i2, i1, f32, f32, i32},
                    false, true, false, &intrinsic_cache);
                auto *call = sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), uv, arr_i, dref, m.constInt(i1, 1), off2, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)});
                return sb.extractValue(call, {0});
              }
              auto *fn_samp = get_or_declare_intrinsic(
                  m, "air.sample_compare_depth_2d.f32", ret_pair,
                  {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 2), f32, i1, i2, i1, f32, f32, i32},
                  false, true, false, &intrinsic_cache);
              auto *call = sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), uv, dref, m.constInt(i1, 1), off2, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)});
              return sb.extractValue(call, {0});
            }
            if (itype.image_depth == 1) { // non-compare depth sample (depth2d / depth2d_array / depthcube / depthcube_array)
              if (itype.image_dim == Dim_Cube) {
                auto *c3 = trim_coord(sb, coord, 3, f32);
                if (itype.image_arrayed) {
                  auto *arr_i = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 3)));
                  auto *fn_samp = get_or_declare_intrinsic(
                      m, "air.sample_depth_cube_array.f32", ret_pair,
                      {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 3), i32, i1, f32, f32, i32},
                      false, true, false, &intrinsic_cache);
                  return sb.extractValue(sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), c3, arr_i, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
                }
                auto *fn_samp = get_or_declare_intrinsic(
                    m, "air.sample_depth_cube.f32", ret_pair,
                    {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 3), i1, f32, f32, i32},
                    false, true, false, &intrinsic_cache);
                return sb.extractValue(sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), c3, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
              }
              auto *uv = trim_coord(sb, coord, 2, f32);
              if (itype.image_arrayed) {
                auto *arr_i = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 2)));
                auto *fn_samp = get_or_declare_intrinsic(
                    m, "air.sample_depth_2d_array.f32", ret_pair,
                    {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 2), i32, i1, i2, i1, f32, f32, i32},
                    false, true, false, &intrinsic_cache);
                return sb.extractValue(sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), uv, arr_i, m.constInt(i1, 1), off2, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
              }
              auto *fn_samp = get_or_declare_intrinsic(
                  m, "air.sample_depth_2d.f32", ret_pair,
                  {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 2), i1, i2, i1, f32, f32, i32},
                  false, true, false, &intrinsic_cache);
              return sb.extractValue(sb.call(fn_samp, {tex, use_smp, m.constInt(i32, 1), uv, m.constInt(i1, 1), off2, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
            }
            if (itype.image_dim == Dim_1D) { // 1D
              auto *c1 = trim_coord(sb, coord, 1, f32);
              auto *fn_samp = get_or_declare_intrinsic(
                  m, "air.sample_texture_1d.v4f32", ret_pair,
                  {tex->type, samp_ptr_ty, f32, i1, i32, i1, f32, f32, i32}, false, true, false, &intrinsic_cache);
              return sb.extractValue(sb.call(fn_samp, {tex, use_smp, c1, m.constInt(i1, 0), m.constInt(i32, 0), m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
            }
            if (itype.image_dim == Dim_Cube) { // Cube
              auto *c3 = trim_coord(sb, coord, 3, f32);
              auto *fn_samp = get_or_declare_intrinsic(
                  m, itype.image_arrayed ? "air.sample_texture_cube_array.v4f32" : "air.sample_texture_cube.v4f32", ret_pair,
                  itype.image_arrayed
                      ? std::vector<airbc::Type *>{tex->type, samp_ptr_ty, m.vecTy(f32, 3), i32, i1, f32, f32, i32}
                      : std::vector<airbc::Type *>{tex->type, samp_ptr_ty, m.vecTy(f32, 3), i1, f32, f32, i32},
                  false, true, false, &intrinsic_cache);
              if (itype.image_arrayed) {
                auto *ai = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 3)));
                return sb.extractValue(sb.call(fn_samp, {tex, use_smp, c3, ai, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
              }
              return sb.extractValue(sb.call(fn_samp, {tex, use_smp, c3, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
            }
            if (itype.image_dim == Dim_3D) { // 3D
              auto *c3 = trim_coord(sb, coord, 3, f32);
              auto *fn_samp = get_or_declare_intrinsic(
                  m, "air.sample_texture_3d.v4f32", ret_pair,
                  {tex->type, samp_ptr_ty, m.vecTy(f32, 3), i1, i3, i1, f32, f32, i32}, false, true, false, &intrinsic_cache);
              return sb.extractValue(sb.call(fn_samp, {tex, use_smp, c3, m.constInt(i1, 1), off3, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
            }
            auto *uv = trim_coord(sb, coord, 2, f32);
            if (itype.image_arrayed) { // 2DArray
              auto *ai = round_layer(sb, sb.extractElement(coord, m.constInt(i32, 2)));
              auto *fn_samp = get_or_declare_intrinsic(
                  m, "air.sample_texture_2d_array.v4f32", ret_pair,
                  {tex->type, samp_ptr_ty, m.vecTy(f32, 2), i32, i1, i2, i1, f32, f32, i32}, false, true, false, &intrinsic_cache);
              return sb.extractValue(sb.call(fn_samp, {tex, use_smp, uv, ai, m.constInt(i1, 1), off2, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
            }
            auto *fn_samp = get_or_declare_intrinsic(
                m, "air.sample_texture_2d.v4f32", ret_pair,
                {tex->type, samp_ptr_ty, m.vecTy(f32, 2), i1, i2, i1, f32, f32, i32}, false, true, false, &intrinsic_cache);
            return sb.extractValue(sb.call(fn_samp, {tex, use_smp, uv, m.constInt(i1, 1), off2, m.constInt(i1, has_lod ? 1 : 0), lod_v, min_lod_v, m.constInt(i32, 0)}), {0});
          };

          auto emit_sample_with_border = [&]() -> airbc::Value * {
            auto *s_res = emit_sample(b, smp);
            // Apply border_emu (dm_bs) on non-Dref float texture/depth samples when enabled (matches border.rs & templates.rs:5)
            if (!is_dref && border_buf_ptr && fc_border_off && val_to_smp_var.count(smp) &&
                itype.image_dim != Dim_Buffer && !itype.image_ms) {
              uint32_t svid = val_to_smp_var[smp];
              auto bit_it = border_smp_bit.find(svid);
              if (bit_it != border_smp_bit.end() && border_smp_w_ptrs.count(svid)) {
                uint32_t bit = bit_it->second;
                airbc::Value *smp_w = border_smp_w_ptrs[svid];
                auto *orig_bb = cur_bb;
                auto *bd_chk = m.addBlock(cur_fn);
                auto *bd_mix = m.addBlock(cur_fn);
                auto *bd_done = m.addBlock(cur_fn);

                auto *fn_isdef = get_or_declare_intrinsic(
                    m, "air.is_function_constant_defined", i1, {m.ptrTy(m.intTy(8), 2)}, false, false, false, &intrinsic_cache);
                auto *is_def = b.call(fn_isdef, {fc_border_off});
                auto *fc_val = b.load(m.intTy(8), fc_border_off, 1);
                auto *fc_false = b.icmp(32 /*EQ*/, fc_val, m.constInt(m.intTy(8), 0));
                auto *border_live = b.select(is_def, fc_false, m.constInt(i1, 1));
                b.condBr(border_live, bd_chk, bd_done);

                b.setInsertBlock(bd_chk);
                auto *gep_mask = b.gep(dm_border_ty, border_buf_ptr, {m.constInt(i32, 0), m.constInt(i32, 0)}, true);
                auto *mask_v = b.load(i32, gep_mask, 16);
                auto *shifted = (bit == 0) ? mask_v : b.binop(airbc::LShr, mask_v, m.constInt(i32, bit));
                auto *bit_on = b.icmp(33 /*NE*/, b.binop(airbc::And, shifted, m.constInt(i32, 1)), m.constInt(i32, 0));
                b.condBr(bit_on, bd_mix, bd_done);

                b.setInsertBlock(bd_mix);
                auto *w_res = emit_sample(b, smp_w);
                auto *gep_k = b.gep(dm_border_ty, border_buf_ptr, {m.constInt(i32, 0), m.constInt(i32, 1), m.constInt(i32, bit)}, true);
                auto *k_val = b.load(f4, gep_k, 16);
                airbc::Value *k_use = (s_res->type == f32) ? b.extractElement(k_val, m.constInt(i32, 0)) : k_val;
                auto *mixed = b.binop(airbc::FAdd, s_res,
                                      b.binop(airbc::FMul, b.binop(airbc::FSub, w_res, s_res, kFmfRelaxed), k_use, kFmfRelaxed),
                                      kFmfRelaxed);
                b.br(bd_done);

                cur_bb = bd_done;
                if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
                b.setInsertBlock(bd_done);
                auto *phi = b.phi(s_res->type, {});
                phi->ops.push_back(s_res); phi->bbs.push_back(orig_bb);
                phi->ops.push_back(s_res); phi->bbs.push_back(bd_chk);
                phi->ops.push_back(mixed); phi->bbs.push_back(bd_mix);
                s_res = phi;
              }
            }
            return s_res;
          };

          // Apply SideMode::Fetch (main0_f) FX_i tile-fetch branch BEFORE emit_sample + dm_border
          bool fetch_did_match = false;
          if (side.mode == SideMode::Fetch && depth == 0 && side.fetch_call_count > 0 &&
              iv.op == OpImageSampleImplicitLod && !is_dref && !has_lod && !has_bias && !has_grad && !has_min_lod && !const_off_v &&
              itype.image_dim == Dim_2D && !itype.image_depth && !itype.image_arrayed && !itype.image_ms &&
              itype.image_sampled == 1 && val_to_tex_name.count(tex) && val_to_smp_name.count(smp) &&
              val_to_smp_name[smp] == val_to_tex_name[tex] + "Smplr") {
            auto tex_name_matches = [&](const std::string &got, const char *allowed) -> bool {
              if (!allowed || !*allowed) return false;
              std::string s(allowed);
              size_t pos = 0;
              while (pos <= s.size()) {
                size_t comma = s.find(',', pos);
                std::string tok = (comma == std::string::npos) ? s.substr(pos) : s.substr(pos, comma - pos);
                if (tok == got) return true;
                if (comma == std::string::npos) break;
                pos = comma + 1;
              }
              return false;
            };
            const std::string &got_tex = val_to_tex_name[tex];
            size_t matched_fi = SIZE_MAX;
            if (spv_coord_info.count(coord_id)) {
              const auto &ci = spv_coord_info[coord_id];
              for (size_t fi = 0; fi < side.fetch_call_count; ++fi) {
                const auto &fc_req = side.fetch_calls[fi];
                if (fc_req.fc >= fx_vals.size() || fc_req.kind == 3) continue;
                bool match = (tex_name_matches(got_tex, fc_req.tex_name) && ci.kind == fc_req.kind);
                if (match && (ci.kind == 0 || ci.kind == 1)) match = (ci.varying_locn == fc_req.varying_locn);
                else if (match && ci.kind == 2) {
                  for (int p = 0; p < 6; ++p) if (ci.frag_pos[p] != fc_req.frag_pos[p]) match = false;
                }
                if (match) { matched_fi = fi; break; }
              }
            }
            if (matched_fi == SIZE_MAX) {
              for (size_t fi = 0; fi < side.fetch_call_count; ++fi) {
                const auto &fc_req = side.fetch_calls[fi];
                if (fc_req.fc >= fx_vals.size() || fc_req.kind != 3) continue;
                if (tex_name_matches(got_tex, fc_req.tex_name)) {
                  if (spv_screen_uv.count(coord_id)) {
                    matched_fi = fi;
                    break;
                  }
                  bool fc_has_screen_uv = false;
                  for (const auto &tn : tex_has_screen_uv_sample) {
                    if (tex_name_matches(tn, fc_req.tex_name)) { fc_has_screen_uv = true; break; }
                  }
                  if (fc_has_screen_uv) {
                    // Mixed-use texture: another site on this texture uses screen_uv; leave this
                    // non-screen-UV sample as a normal texture sample (matching finish/fetch.rs).
                    break;
                  }
                  if (tiled_ambiguous_tex_names.count(got_tex)) {
                    set_err(err_buf, err_cap, "tiled fetch mixed-use texture ambiguous");
                    return 2;
                  }
                  matched_fi = fi;
                  break;
                }
              }
            }
            if (matched_fi != SIZE_MAX) {
              const auto &fc_req = side.fetch_calls[matched_fi];
              fetch_did_match = true;
              fetch_matched[matched_fi] = true;
              airbc::Value *fxv = fx_vals[fc_req.fc];
              auto *is_tile = b.icmp(36 /*ULT*/, fxv, m.constInt(i32, 8));
              auto *tile_bb = m.addBlock(cur_fn);
              auto *samp_bb = m.addBlock(cur_fn);
              auto *done_bb = m.addBlock(cur_fn);
              b.condBr(is_tile, tile_bb, samp_bb);

              b.setInsertBlock(tile_bb);
              airbc::Value *tile_val = fb_vals[0];
              for (int k = 1; k < 8; ++k) {
                auto *eqk = b.icmp(32 /*EQ*/, fxv, m.constInt(i32, k));
                tile_val = b.select(eqk, fb_vals[k], tile_val);
              }
              b.br(done_bb);

              cur_bb = samp_bb;
              b.setInsertBlock(samp_bb);
              auto *samp_val = emit_sample_with_border();
              auto *samp_end_bb = cur_bb;
              b.br(done_bb);

              cur_bb = done_bb;
              if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
              b.setInsertBlock(done_bb);
              auto *phi = b.phi(samp_val->type, {});
              phi->ops.push_back(tile_val); phi->bbs.push_back(tile_bb);
              phi->ops.push_back(samp_val); phi->bbs.push_back(samp_end_bb);
              values[res_id] = phi;
            }
          }
          if (!fetch_did_match) {
            airbc::Value *sv = emit_sample_with_border();
            airbc::Type *want_ty = types.count(iv.w[1]) ? types[iv.w[1]].air_ty : nullptr;
            if (sv && sv->type == f32 && want_ty == f4) {
              airbc::Value *packed = m.constAggregate(f4, {m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(1.0f)});
              sv = b.insertElement(packed, sv, m.constInt(i32, 0));
            }
            values[res_id] = sv;
          }
          break;
        }
        case OpImageFetch:
        case OpImageRead: {
          if (!need_wc(iv, 5)) return 1;
          uint32_t res_tid = iv.w[1], res_id = iv.w[2], img_id = iv.w[3], coord_id = iv.w[4];
          const auto &rty_spv = types[res_tid];
          const auto &relem_spv = (rty_spv.kind == SpvType::Vector && types.count(rty_spv.elem_id)) ? types[rty_spv.elem_id] : rty_spv;
          auto *tex = sampled_images.count(img_id) ? get_val(b, sampled_images[img_id].first) : get_val(b, img_id);
          auto *coord = get_val(b, coord_id);
          if (!tex || !coord) { set_err(err_buf, err_cap, "OpImageFetch/Read missing operand"); return 3; }
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          if (!is_valid_metal_image_type(itype) ||
              (itype.image_depth == 1 && itype.image_dim != Dim_2D) ||
              (itype.image_dim == Dim_Cube && (itype.image_ms || itype.image_depth == 1)) ||
              (itype.image_dim == Dim_1D && itype.image_arrayed)) {
            set_err(err_buf, err_cap, "OpImageFetch/Read unsupported image dimension, ms, or depth");
            return 2;
          }
          // The read returns the image's own texel (float, half, int or uint: MSL texture<T>::read), and the result's
          // component type must be that texel (the spec's rule; a float read of an integer texture is not a conversion).
          const TexelKind tkind = image_texel_kind(itype, types);
          if (tkind == TexelKind::None || (itype.image_depth == 1 && tkind != TexelKind::F32)) {
            set_err(err_buf, err_cap, "OpImageFetch/Read unsupported image Sampled Type");
            return 2;
          }
          if ((rty_spv.kind != SpvType::Vector && rty_spv.kind != SpvType::Float && rty_spv.kind != SpvType::Int) ||
              (rty_spv.kind == SpvType::Vector && rty_spv.count > 4) || !texel_matches_scalar(tkind, relem_spv)) {
            set_err(err_buf, err_cap, "OpImageFetch/Read result type does not match the image's Sampled Type (malformed SPIR-V)");
            return 3;
          }
          airbc::Type *texel_ty = (tkind == TexelKind::F16) ? m.halfTy() : (tkind == TexelKind::F32) ? m.floatTy() : i32;
          const std::string rsfx = texel_air_suffix(tkind);
          auto *f4 = m.vecTy(texel_ty, 4);
          auto *ret_pair = m.literalStructTy({(itype.image_depth == 1) ? m.floatTy() : f4, m.intTy(8)});
          airbc::Value *lod = m.constInt(i32, 0);
          airbc::Value *sample_idx = m.constInt(i32, 0);
          airbc::Value *fetch_off = nullptr;
          {
            ImageOperands io;
            if (int rc = parse_image_operands(iv, 5, "OpImageFetch/Read", io, err_buf, err_cap)) return rc;
            if (io.mask & ~(ImgOp_Lod | ImgOp_ConstOffset | ImgOp_Offset | ImgOp_Sample)) {
              set_err(err_buf, err_cap, "OpImageFetch/Read unsupported image operand");
              return 2;
            }
            if (io.has(ImgOp_Lod)) lod = need_val(b, io.id(iv, ImgOp_Lod));
            if (io.has(ImgOp_ConstOffset)) fetch_off = need_val(b, io.id(iv, ImgOp_ConstOffset));
            if (io.has(ImgOp_Offset)) fetch_off = need_val(b, io.id(iv, ImgOp_Offset));
            if (io.has(ImgOp_Sample)) sample_idx = need_val(b, io.id(iv, ImgOp_Sample));
          }
          int access_flag = (itype.image_sampled == 2) ? 3 : (itype.image_ms || itype.image_dim == Dim_Buffer) ? 1 : 0;
          unsigned want_coord_lanes = (itype.image_dim == Dim_Buffer || itype.image_dim == Dim_1D) ? 1u
                                    : (itype.image_dim == Dim_3D || itype.image_dim == Dim_Cube) ? 3u
                                    : (itype.image_arrayed ? 3u : 2u);
          if (!coord_matches(coord, want_coord_lanes, i32) || !lod || lod->type != i32 || !sample_idx || sample_idx->type != i32) {
            set_err(err_buf, err_cap, "OpImageFetch/Read coordinate, lod, or sample index type mismatch");
            return 2;
          }
          auto add_fetch_offset = [&](airbc::Value *cval, unsigned spatial_lanes) -> airbc::Value * {
            if (!fetch_off) return cval;
            airbc::Value *off_v = trim_coord(b, fetch_off, spatial_lanes, i32);
            return b.binop(airbc::Add, cval, off_v);
          };
          if (fetch_off) {
            unsigned spatial = (itype.image_dim == Dim_Buffer || itype.image_dim == Dim_1D) ? 1u : (itype.image_dim == Dim_3D) ? 3u : 2u;
            if (!coord_matches(fetch_off, spatial, i32)) {
              set_err(err_buf, err_cap, "OpImageFetch/Read offset type mismatch");
              return 2;
            }
          }
          // A thread does not see its own earlier write of a `read_write` texture without a texture fence between (MSL: texture::fence); SPIRV-Cross writes one before
          // every read of such a texture, so does this for the images the shader writes. A cache of the texture's own, not a memory barrier: the other threads are not concerned.
          if (itype.image_sampled == 2 && itype.image_depth != 1 && !itype.image_ms && image_may_be_written(img_id)) {
            const char *form = (itype.image_dim == Dim_Buffer) ? "buffer_1d" : (itype.image_dim == Dim_1D) ? "1d" : (itype.image_dim == Dim_3D) ? "3d"
                             : (itype.image_dim == Dim_Cube) ? (itype.image_arrayed ? "cube_array" : "cube") : (itype.image_arrayed ? "2d_array" : "2d");
            auto *fn_f = get_or_declare_intrinsic(m, std::string("air.fence_texture_") + form, m.voidTy(), {tex->type}, false, false, true, &intrinsic_cache);
            b.call(fn_f, {tex});
          }
          airbc::Value *raw_v4 = nullptr;
          if (itype.image_depth == 1) { // depth2d / depth2d_array / depth2d_ms / depth2d_ms_array
            auto *xy = add_fetch_offset(trim_coord(b, coord, 2, i32), 2);
            airbc::Value *d_val = nullptr;
            if (itype.image_ms && itype.image_arrayed) {
              auto *ai = b.extractElement(coord, m.constInt(i32, 2));
              auto *fn_r = get_or_declare_intrinsic(m, "air.read_depth_2d_ms_array.f32", ret_pair, {tex->type, i32, m.vecTy(i32, 2), i32, i32, i32}, false, true, false, &intrinsic_cache);
              d_val = b.extractValue(b.call(fn_r, {tex, m.constInt(i32, 1), xy, ai, sample_idx, m.constInt(i32, 1)}), {0});
            } else if (itype.image_ms) {
              auto *fn_r = get_or_declare_intrinsic(m, "air.read_depth_2d_ms.f32", ret_pair, {tex->type, i32, m.vecTy(i32, 2), i32, i32}, false, true, false, &intrinsic_cache);
              d_val = b.extractValue(b.call(fn_r, {tex, m.constInt(i32, 1), xy, sample_idx, m.constInt(i32, 1)}), {0});
            } else if (itype.image_arrayed) {
              auto *ai = b.extractElement(coord, m.constInt(i32, 2));
              auto *fn_r = get_or_declare_intrinsic(m, "air.read_depth_2d_array.f32", ret_pair, {tex->type, i32, m.vecTy(i32, 2), i32, i32, i32}, false, true, false, &intrinsic_cache);
              d_val = b.extractValue(b.call(fn_r, {tex, m.constInt(i32, 1), xy, ai, lod, m.constInt(i32, access_flag)}), {0});
            } else {
              auto *fn_r = get_or_declare_intrinsic(m, "air.read_depth_2d.f32", ret_pair, {tex->type, i32, m.vecTy(i32, 2), i32, i32}, false, true, false, &intrinsic_cache);
              d_val = b.extractValue(b.call(fn_r, {tex, m.constInt(i32, 1), xy, lod, m.constInt(i32, access_flag)}), {0});
            }
            raw_v4 = m.constAggregate(f4, {m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(1.0f)});
            raw_v4 = b.insertElement(raw_v4, d_val, m.constInt(i32, 0));
          } else if (itype.image_dim == Dim_Cube) { // cube / cube_array
            auto *xy = add_fetch_offset(trim_coord(b, coord, 2, i32), 2);
            auto *z = b.extractElement(coord, m.constInt(i32, 2));
            if (itype.image_arrayed) {
              auto *face = b.binop(airbc::URem, z, m.constInt(i32, 6));
              auto *slice = b.binop(airbc::UDiv, z, m.constInt(i32, 6));
              auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_cube_array." + rsfx, ret_pair, {tex->type, m.vecTy(i32, 2), i32, i32, i32, i32}, false, true, false, &intrinsic_cache);
              raw_v4 = b.extractValue(b.call(fn_r, {tex, xy, face, slice, lod, m.constInt(i32, access_flag)}), {0});
            } else {
              auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_cube." + rsfx, ret_pair, {tex->type, m.vecTy(i32, 2), i32, i32, i32}, false, true, false, &intrinsic_cache);
              raw_v4 = b.extractValue(b.call(fn_r, {tex, xy, z, lod, m.constInt(i32, access_flag)}), {0});
            }
          } else if (itype.image_dim == Dim_Buffer) { // texture_buffer_1d
            auto *c1 = apply_buf_bias(b, tex, add_fetch_offset(trim_coord(b, coord, 1, i32), 1));
            auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_buffer_1d." + rsfx, ret_pair, {tex->type, i32, i32}, false, true, false, &intrinsic_cache);
            raw_v4 = b.extractValue(b.call(fn_r, {tex, c1, m.constInt(i32, access_flag)}), {0});
          } else if (itype.image_ms && itype.image_arrayed) {
            auto *xy = add_fetch_offset(trim_coord(b, coord, 2, i32), 2);
            auto *ai = b.extractElement(coord, m.constInt(i32, 2));
            auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_2d_ms_array." + rsfx, ret_pair, {tex->type, m.vecTy(i32, 2), i32, i32, i32}, false, true, false, &intrinsic_cache);
            raw_v4 = b.extractValue(b.call(fn_r, {tex, xy, ai, sample_idx, m.constInt(i32, access_flag)}), {0});
          } else if (itype.image_ms) {
            auto *xy = add_fetch_offset(trim_coord(b, coord, 2, i32), 2);
            auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_2d_ms." + rsfx, ret_pair, {tex->type, m.vecTy(i32, 2), i32, i32}, false, true, false, &intrinsic_cache);
            raw_v4 = b.extractValue(b.call(fn_r, {tex, xy, sample_idx, m.constInt(i32, access_flag)}), {0});
          } else if (itype.image_dim == Dim_1D) { // 1D
            auto *c1 = add_fetch_offset(trim_coord(b, coord, 1, i32), 1);
            auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_1d." + rsfx, ret_pair, {tex->type, i32, i32, i32}, false, true, false, &intrinsic_cache);
            raw_v4 = b.extractValue(b.call(fn_r, {tex, c1, lod, m.constInt(i32, access_flag)}), {0});
          } else if (itype.image_dim == Dim_3D) { // 3D
            auto *c3 = add_fetch_offset(trim_coord(b, coord, 3, i32), 3);
            auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_3d." + rsfx, ret_pair, {tex->type, m.vecTy(i32, 3), i32, i32}, false, true, false, &intrinsic_cache);
            raw_v4 = b.extractValue(b.call(fn_r, {tex, c3, lod, m.constInt(i32, access_flag)}), {0});
          } else if (itype.image_arrayed) {
            auto *xy = add_fetch_offset(trim_coord(b, coord, 2, i32), 2);
            auto *ai = b.extractElement(coord, m.constInt(i32, 2));
            auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_2d_array." + rsfx, ret_pair, {tex->type, m.vecTy(i32, 2), i32, i32, i32}, false, true, false, &intrinsic_cache);
            raw_v4 = b.extractValue(b.call(fn_r, {tex, xy, ai, lod, m.constInt(i32, access_flag)}), {0});
          } else {
            auto *xy = add_fetch_offset(trim_coord(b, coord, 2, i32), 2);
            auto *fn_r = get_or_declare_intrinsic(m, "air.read_texture_2d." + rsfx, ret_pair, {tex->type, m.vecTy(i32, 2), i32, i32}, false, true, false, &intrinsic_cache);
            raw_v4 = b.extractValue(b.call(fn_r, {tex, xy, lod, m.constInt(i32, access_flag)}), {0});
          }
          if (rty_spv.kind != SpvType::Vector) {
            values[res_id] = b.extractElement(raw_v4, m.constInt(i32, 0));
          } else if (rty_spv.count < 4) {
            std::vector<airbc::Constant *> idxs;
            for (unsigned k = 0; k < rty_spv.count; ++k) idxs.push_back(m.constInt(i32, k));
            values[res_id] = b.shuffleVector(raw_v4, raw_v4, m.constAggregate(m.vecTy(i32, rty_spv.count), std::move(idxs)));
          } else {
            values[res_id] = raw_v4;
          }
          break;
        }
        case OpImageGather:
        case OpImageDrefGather: {
          if (!need_wc(iv, 6)) return 1;
          uint32_t res_tid = iv.w[1], res_id = iv.w[2], si_id = iv.w[3], coord_id = iv.w[4];
          const auto &rty_spv = types[res_tid];
          const auto &relem_spv = (rty_spv.kind == SpvType::Vector && types.count(rty_spv.elem_id)) ? types[rty_spv.elem_id] : rty_spv;
          if (relem_spv.kind != SpvType::Float || relem_spv.width != 32) {
            set_err(err_buf, err_cap, "OpImageGather non-float32 result type not supported");
            return 2;
          }
          airbc::Value *tex = nullptr, *smp = nullptr;
          if (sampled_images.count(si_id)) {
            tex = need_val(b, sampled_images[si_id].first);
            smp = need_val(b, sampled_images[si_id].second);
          } else if (sampled_val_pairs.count(si_id)) {
            tex = sampled_val_pairs[si_id].first;
            smp = sampled_val_pairs[si_id].second;
          }
          if (!tex || !smp) { set_err(err_buf, err_cap, "OpImageGather missing texture/sampler"); return 3; }
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          auto *coord = need_val(b, coord_id);
          auto *f32 = m.floatTy();
          auto *f4 = m.vecTy(f32, 4);
          auto *i1 = m.intTy(1);
          auto *i2 = m.vecTy(i32, 2);
          auto *ret_pair = m.literalStructTy({f4, m.intTy(8)});
          airbc::Value *const_off_v = nullptr;
          bool has_const_offsets = false;
          std::array<std::pair<int32_t, int32_t>, 4> const_offs{};
          if (iv.wc >= 7) {
            ImageOperands io;
            if (int rc = parse_image_operands(iv, 6, "OpImageGather", io, err_buf, err_cap)) return rc;
            if (io.mask & ~(ImgOp_Bias | ImgOp_Lod | ImgOp_Grad | ImgOp_ConstOffset | ImgOp_Offset | ImgOp_ConstOffsets |
                            ImgOp_Sample | ImgOp_MinLod)) {
              set_err(err_buf, err_cap, "OpImageGather unsupported image operand mask");
              return 2;
            }
            if (io.has(ImgOp_ConstOffset)) const_off_v = need_val(b, io.id(iv, ImgOp_ConstOffset));
            if (io.has(ImgOp_Offset)) const_off_v = need_val(b, io.id(iv, ImgOp_Offset));
            if (const_off_v) {
              if (itype.image_dim == Dim_Cube) {
                set_err(err_buf, err_cap, "OpImageGather Offset not supported for Cube");
                return 2;
              }
              if (!coord_matches(const_off_v, 2, i32)) {
                set_err(err_buf, err_cap, "OpImageGather Offset type or dimension mismatch");
                return 2;
              }
            }
            if (io.has(ImgOp_ConstOffsets)) {
              uint32_t coff_id = io.id(iv, ImgOp_ConstOffsets);
              auto cit = consts.find(coff_id);
              if (cit == consts.end() || cit->second.is_spec) {
                set_err(err_buf, err_cap, "OpImageGather ConstOffsets must be 4-element constant array");
                return 2;
              }
              if (cit->second.is_null) {
                const auto &cty = types[cit->second.type_id];
                if (cty.kind != SpvType::Array || !types.count(cty.elem_id) ||
                    types[cty.elem_id].kind != SpvType::Vector || types[cty.elem_id].count != 2 ||
                    !types.count(types[cty.elem_id].elem_id) || types[types[cty.elem_id].elem_id].kind != SpvType::Int) {
                  set_err(err_buf, err_cap, "OpImageGather ConstOffsets must be 4-element ivec2 constant array");
                  return 2;
                }
                for (size_t k = 0; k < 4; ++k) const_offs[k] = {0, 0};
              } else {
                if (!cit->second.is_composite || cit->second.elems.size() != 4) {
                  set_err(err_buf, err_cap, "OpImageGather ConstOffsets must be 4-element constant array");
                  return 2;
                }
                for (size_t k = 0; k < 4; ++k) {
                  auto eit = consts.find(cit->second.elems[k]);
                  if (eit == consts.end() || eit->second.is_spec) {
                    set_err(err_buf, err_cap, "OpImageGather ConstOffsets element must be ivec2 constant");
                    return 2;
                  }
                  if (eit->second.is_null) {
                    const auto &ety = types[eit->second.type_id];
                    if (ety.kind != SpvType::Vector || ety.count != 2 ||
                        !types.count(ety.elem_id) || types[ety.elem_id].kind != SpvType::Int) {
                      set_err(err_buf, err_cap, "OpImageGather ConstOffsets element must be ivec2 constant");
                      return 2;
                    }
                    const_offs[k] = {0, 0};
                    continue;
                  }
                  if (!eit->second.is_composite || eit->second.elems.size() != 2) {
                    set_err(err_buf, err_cap, "OpImageGather ConstOffsets element must be ivec2 constant");
                    return 2;
                  }
                  auto xit = consts.find(eit->second.elems[0]);
                  auto yit = consts.find(eit->second.elems[1]);
                  if (xit == consts.end() || yit == consts.end() || xit->second.is_spec || yit->second.is_spec ||
                      !types.count(xit->second.type_id) || types[xit->second.type_id].kind != SpvType::Int ||
                      !types.count(yit->second.type_id) || types[yit->second.type_id].kind != SpvType::Int) {
                    set_err(err_buf, err_cap, "OpImageGather ConstOffsets scalar must be integer constant");
                    return 2;
                  }
                  const_offs[k] = {static_cast<int32_t>(xit->second.raw), static_cast<int32_t>(yit->second.raw)};
                }
              }
              has_const_offsets = true;
            }
          }
          bool is_dref_g = (iv.op == OpImageDrefGather);
          if (!is_valid_metal_image_type(itype) || itype.image_ms || (is_dref_g != (itype.image_depth == 1)) ||
              (itype.image_dim != Dim_2D && itype.image_dim != Dim_Cube)) {
            set_err(err_buf, err_cap, "OpImageGather unsupported image dimension, ms, or depth mismatch");
            return 2;
          }
          if (image_texel_kind(itype, types) != TexelKind::F32) {
            set_err(err_buf, err_cap, "OpImageGather of a non-float32 image not supported");
            return 2;
          }
          if (has_const_offsets && itype.image_dim == Dim_Cube) {
            set_err(err_buf, err_cap, "OpImageGather ConstOffsets Cube not supported");
            return 2;
          }
          unsigned want_coord_lanes = (itype.image_dim == Dim_Cube ? 3u : 2u) + (itype.image_arrayed ? 1u : 0u);
          if (!coord_matches(coord, want_coord_lanes, f32)) {
            set_err(err_buf, err_cap, "OpImageGather coordinate type or dimension mismatch");
            return 2;
          }
          airbc::Value *dref = nullptr;
          uint32_t comp = 0;
          if (iv.op == OpImageDrefGather) {
            if (!need_wc(iv, 6)) return 1;
            dref = get_val(b, iv.w[5]);
            if (!dref) { set_err(err_buf, err_cap, "OpImageDrefGather missing dref"); return 3; }
            if (dref->type != f32) { set_err(err_buf, err_cap, "OpImageDrefGather dref must be float32"); return 2; }
            if (itype.image_dim == Dim_Cube) {
              set_err(err_buf, err_cap, "OpImageDrefGather Cube not supported");
              return 2;
            }
          } else {
            if (!need_wc(iv, 6)) return 1;
            if (!consts.count(iv.w[5]) || consts[iv.w[5]].is_spec) {
              set_err(err_buf, err_cap, "OpImageGather requires constant Component");
              return 2;
            }
            comp = static_cast<uint32_t>(consts[iv.w[5]].raw & 3u);
            if (itype.image_dim == Dim_Cube && itype.image_arrayed) {
              set_err(err_buf, err_cap, "OpImageGather CubeArray not supported");
              return 2;
            }
          }
          auto emit_gather_one = [&](airbc::Value *off2_v) -> airbc::Value * {
            if (iv.op == OpImageDrefGather) {
              auto *uv = trim_coord(b, coord, 2, f32);
              if (itype.image_arrayed) {
                auto *fn_rint = get_or_declare_intrinsic(m, "air.rint.f32", f32, {f32}, false, false, false, &intrinsic_cache);
                auto *ai = b.cast(airbc::FPToSI, b.call(fn_rint, {b.extractElement(coord, m.constInt(i32, 2))}), i32);
                auto *fn_g = get_or_declare_intrinsic(m, "air.gather_compare_depth_2d_array.f32", ret_pair, {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 2), i32, f32, i1, i2, i32}, false, true, false, &intrinsic_cache);
                return b.extractValue(b.call(fn_g, {tex, smp, m.constInt(i32, 1), uv, ai, dref, m.constInt(i1, 1), off2_v, m.constInt(i32, 0)}), {0});
              }
              auto *fn_g = get_or_declare_intrinsic(m, "air.gather_compare_depth_2d.f32", ret_pair, {tex->type, samp_ptr_ty, i32, m.vecTy(f32, 2), f32, i1, i2, i32}, false, true, false, &intrinsic_cache);
              return b.extractValue(b.call(fn_g, {tex, smp, m.constInt(i32, 1), uv, dref, m.constInt(i1, 1), off2_v, m.constInt(i32, 0)}), {0});
            }
            if (itype.image_dim == Dim_Cube) {
              auto *c3 = trim_coord(b, coord, 3, f32);
              auto *fn_g = get_or_declare_intrinsic(m, "air.gather_texture_cube.v4f32", ret_pair, {tex->type, samp_ptr_ty, m.vecTy(f32, 3), i32, i32}, false, true, false, &intrinsic_cache);
              return b.extractValue(b.call(fn_g, {tex, smp, c3, m.constInt(i32, comp), m.constInt(i32, 0)}), {0});
            }
            auto *uv = trim_coord(b, coord, 2, f32);
            if (itype.image_arrayed) {
              auto *fn_rint = get_or_declare_intrinsic(m, "air.rint.f32", f32, {f32}, false, false, false, &intrinsic_cache);
              auto *ai = b.cast(airbc::FPToSI, b.call(fn_rint, {b.extractElement(coord, m.constInt(i32, 2))}), i32);
              auto *fn_g = get_or_declare_intrinsic(m, "air.gather_texture_2d_array.v4f32", ret_pair, {tex->type, samp_ptr_ty, m.vecTy(f32, 2), i32, i1, i2, i32, i32}, false, true, false, &intrinsic_cache);
              return b.extractValue(b.call(fn_g, {tex, smp, uv, ai, m.constInt(i1, 1), off2_v, m.constInt(i32, comp), m.constInt(i32, 0)}), {0});
            }
            auto *fn_g = get_or_declare_intrinsic(m, "air.gather_texture_2d.v4f32", ret_pair, {tex->type, samp_ptr_ty, m.vecTy(f32, 2), i1, i2, i32, i32}, false, true, false, &intrinsic_cache);
            return b.extractValue(b.call(fn_g, {tex, smp, uv, m.constInt(i1, 1), off2_v, m.constInt(i32, comp), m.constInt(i32, 0)}), {0});
          };
          if (has_const_offsets) {
            int32_t bx = std::min({const_offs[0].first, const_offs[1].first, const_offs[2].first, const_offs[3].first});
            int32_t by = std::min({const_offs[0].second, const_offs[1].second, const_offs[2].second, const_offs[3].second});
            uint32_t seen_quad = 0;
            uint32_t swiz[4] = {0, 0, 0, 0};
            bool is_quad = true;
            for (size_t k = 0; k < 4; ++k) {
              int64_t dx = static_cast<int64_t>(const_offs[k].first) - bx;
              int64_t dy = static_cast<int64_t>(const_offs[k].second) - by;
              if ((dx != 0 && dx != 1) || (dy != 0 && dy != 1)) { is_quad = false; break; }
              uint32_t bit = static_cast<uint32_t>(dx * 2 + dy);
              if (seen_quad & (1u << bit)) { is_quad = false; break; }
              seen_quad |= (1u << bit);
              // Metal gather component mapping relative to (bx, by): (0,1)->0(x), (1,1)->1(y), (1,0)->2(z), (0,0)->3(w)
              swiz[k] = (dx == 0 && dy == 1) ? 0u : (dx == 1 && dy == 1) ? 1u : (dx == 1 && dy == 0) ? 2u : 3u;
            }
            if (is_quad && seen_quad == 0xFu) {
              auto *qoff = m.constAggregate(i2, {m.constInt(i32, bx), m.constInt(i32, by)});
              auto *raw = emit_gather_one(qoff);
              std::vector<airbc::Constant *> mask;
              for (size_t k = 0; k < 4; ++k) mask.push_back(m.constInt(i32, swiz[k]));
              values[res_id] = b.shuffleVector(raw, raw, m.constAggregate(m.vecTy(i32, 4), std::move(mask)));
            } else {
              airbc::Value *vec = m.constUndef(f4);
              for (size_t k = 0; k < 4; ++k) {
                auto *koff = m.constAggregate(i2, {m.constInt(i32, const_offs[k].first), m.constInt(i32, const_offs[k].second)});
                auto *raw = emit_gather_one(koff);
                auto *wlane = b.extractElement(raw, m.constInt(i32, 3));
                vec = b.insertElement(vec, wlane, m.constInt(i32, static_cast<uint32_t>(k)));
              }
              values[res_id] = vec;
            }
          } else {
            airbc::Value *off2 = const_off_v ? trim_coord(b, const_off_v, 2, i32) : m.constNull(i2);
            values[res_id] = emit_gather_one(off2);
          }
          break;
        }
        case OpImageQuerySizeLod:
        case OpImageQuerySize: {
          if (!need_wc(iv, 4)) return 1;
          if (iv.op == OpImageQuerySizeLod && !need_wc(iv, 5)) return 1;
          uint32_t ty_id = iv.w[1], res_id = iv.w[2], img_id = iv.w[3];
          auto *tex = get_val(b, img_id);
          if (!tex) { set_err(err_buf, err_cap, "OpImageQuerySize missing texture"); return 3; }
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          if (!is_valid_metal_image_type(itype)) {
            set_err(err_buf, err_cap, "OpImageQuerySize unsupported image type");
            return 2;
          }
          airbc::Value *lod = (iv.op == OpImageQuerySizeLod) ? need_val(b, iv.w[4]) : m.constInt(i32, 0);
          if (!lod || lod->type != i32) {
            set_err(err_buf, err_cap, "OpImageQuerySize lod must be i32");
            return 2;
          }
          const auto &rty_q = types[ty_id];
          airbc::Type *rty_elem = (rty_q.kind == SpvType::Vector && rty_q.air_ty && rty_q.air_ty->kind == airbc::Type::Vector)
                                ? rty_q.air_ty->elem : rty_q.air_ty;
          if (rty_elem != i32) {
            set_err(err_buf, err_cap, "OpImageQuerySize non-32-bit integer result type not supported");
            return 2;
          }
          std::string sfx = image_air_suffix(itype);
          bool no_lod = (itype.image_dim == Dim_Buffer || itype.image_ms);
          if (itype.image_dim == Dim_1D) lod = m.constInt(i32, 0);
          airbc::Value *w = nullptr;
          if (no_lod) {
            auto *fw = get_or_declare_intrinsic(m, "air.get_width_" + sfx, i32, {tex->type}, false, true, false, &intrinsic_cache);
            w = b.call(fw, {tex});
            if (itype.image_dim == Dim_Buffer) {
              auto bit = tex_val_buf_bias.find(tex);
              if (bit != tex_val_buf_bias.end() && bit->second) {
                w = b.binop(airbc::Sub, w, bit->second);
              }
            }
          } else {
            auto *fw = get_or_declare_intrinsic(m, "air.get_width_" + sfx, i32, {tex->type, i32}, false, true, false, &intrinsic_cache);
            w = b.call(fw, {tex, lod});
          }
          if (types[ty_id].kind == SpvType::Vector) {
            airbc::Value *h = nullptr;
            if (itype.image_dim == Dim_1D && itype.image_arrayed) {
              auto *fa = get_or_declare_intrinsic(m, "air.get_array_size_" + sfx, i32, {tex->type}, false, true, false, &intrinsic_cache);
              h = b.call(fa, {tex});
            } else if (no_lod) {
              auto *fh = get_or_declare_intrinsic(m, "air.get_height_" + sfx, i32, {tex->type}, false, true, false, &intrinsic_cache);
              h = b.call(fh, {tex});
            } else {
              auto *fh = get_or_declare_intrinsic(m, "air.get_height_" + sfx, i32, {tex->type, i32}, false, true, false, &intrinsic_cache);
              h = b.call(fh, {tex, lod});
            }
            airbc::Value *vec = m.constUndef(types[ty_id].air_ty);
            vec = b.insertElement(vec, w, m.constInt(i32, 0));
            vec = b.insertElement(vec, h, m.constInt(i32, 1));
            if (types[ty_id].count >= 3) {
              airbc::Value *c2 = nullptr;
              if (itype.image_dim == Dim_3D) {
                auto *fd = get_or_declare_intrinsic(m, "air.get_depth_" + sfx, i32, {tex->type, i32}, false, true, false, &intrinsic_cache);
                c2 = b.call(fd, {tex, lod});
              } else if (itype.image_arrayed) {
                auto *fa = get_or_declare_intrinsic(m, "air.get_array_size_" + sfx, i32, {tex->type}, false, true, false, &intrinsic_cache);
                c2 = b.call(fa, {tex});
              } else {
                c2 = m.constInt(i32, 1);
              }
              vec = b.insertElement(vec, c2, m.constInt(i32, 2));
            }
            values[res_id] = vec;
          } else {
            values[res_id] = w;
          }
          break;
        }
        case OpImageQueryLod: {
          if (!need_wc(iv, 5)) return 1;
          uint32_t res_id = iv.w[2], img_id = iv.w[3], coord_id = iv.w[4];
          airbc::Value *tex = nullptr, *smp = nullptr;
          if (sampled_images.count(img_id)) {
            auto [t_id, s_id] = sampled_images[img_id];
            tex = need_val(b, t_id);
            smp = need_val(b, s_id);
          } else if (sampled_val_pairs.count(img_id)) {
            tex = sampled_val_pairs[img_id].first;
            smp = sampled_val_pairs[img_id].second;
          }
          auto *coord = get_val(b, coord_id);
          if (!tex || !smp || !coord) { set_err(err_buf, err_cap, "OpImageQueryLod missing operand"); return 3; }
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          if (!is_valid_metal_image_type(itype) || exec_model != EM_Fragment || itype.image_ms ||
              (itype.image_dim != Dim_2D && itype.image_dim != Dim_3D && itype.image_dim != Dim_Cube) ||
              (itype.image_dim == Dim_Cube && itype.image_arrayed)) {
            set_err(err_buf, err_cap, "OpImageQueryLod requires fragment shader and non-MS 2D/3D/Cube texture");
            return 2;
          }
          auto *f32 = m.floatTy();
          if (!types.count(iv.w[1]) || types[iv.w[1]].air_ty != m.vecTy(f32, 2)) {
            set_err(err_buf, err_cap, "OpImageQueryLod requires vec2<float32> result type");
            return 2;
          }
          unsigned want_lod_lanes = (itype.image_dim == Dim_2D) ? 2u : 3u;
          if (!coord_matches(coord, want_lod_lanes, f32)) {
            set_err(err_buf, err_cap, "OpImageQueryLod coordinate type or dimension mismatch");
            return 2;
          }
          coord = trim_coord(b, coord, want_lod_lanes, f32);
          std::string sfx = image_air_suffix(itype);
          auto *f_clamped = get_or_declare_intrinsic(
              m, "air.calculate_clamped_lod_" + sfx, f32, {tex->type, samp_ptr_ty, coord->type, i32}, false, true, false, &intrinsic_cache);
          auto *f_unclamped = get_or_declare_intrinsic(
              m, "air.calculate_unclamped_lod_" + sfx, f32, {tex->type, samp_ptr_ty, coord->type, i32}, false, true, false, &intrinsic_cache);
          auto *c_val = b.call(f_clamped, {tex, smp, coord, m.constInt(i32, 0)});
          auto *u_val = b.call(f_unclamped, {tex, smp, coord, m.constInt(i32, 0)});
          auto *f2 = m.vecTy(f32, 2);
          airbc::Value *vec = m.constUndef(f2);
          vec = b.insertElement(vec, c_val, m.constInt(i32, 0));
          vec = b.insertElement(vec, u_val, m.constInt(i32, 1));
          values[res_id] = vec;
          break;
        }
        case OpImageQueryLevels: {
          if (!need_wc(iv, 4)) return 1;
          uint32_t res_id = iv.w[2], img_id = iv.w[3];
          auto *tex = need_val(b, img_id);
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          if (!is_valid_metal_image_type(itype) || itype.image_ms || itype.image_dim == Dim_Buffer) {
            set_err(err_buf, err_cap, "OpImageQueryLevels unsupported image type");
            return 2;
          }
          if (!types.count(iv.w[1]) || types[iv.w[1]].air_ty != i32) {
            set_err(err_buf, err_cap, "OpImageQueryLevels requires 32-bit integer result type");
            return 2;
          }
          auto *fl = get_or_declare_intrinsic(m, "air.get_num_mip_levels_" + image_air_suffix(itype), i32, {tex->type}, false, true, false, &intrinsic_cache);
          values[res_id] = b.call(fl, {tex});
          break;
        }
        case OpImageQuerySamples: {
          if (!need_wc(iv, 4)) return 1;
          uint32_t res_id = iv.w[2], img_id = iv.w[3];
          auto *tex = need_val(b, img_id);
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          if (!is_valid_metal_image_type(itype) || !itype.image_ms || itype.image_dim != Dim_2D) {
            set_err(err_buf, err_cap, "OpImageQuerySamples requires 2D multisampled image");
            return 2;
          }
          if (!types.count(iv.w[1]) || types[iv.w[1]].air_ty != i32) {
            set_err(err_buf, err_cap, "OpImageQuerySamples requires 32-bit integer result type");
            return 2;
          }
          auto *fs = get_or_declare_intrinsic(m, "air.get_num_samples_" + image_air_suffix(itype), i32, {tex->type}, false, true, false, &intrinsic_cache);
          values[res_id] = b.call(fs, {tex});
          break;
        }
      case OpDPdx:
      case OpDPdy:
      case OpFwidth:
      case OpDPdxFine:
      case OpDPdyFine:
      case OpDPdxCoarse:
      case OpDPdyCoarse:
      case OpFwidthFine:
      case OpFwidthCoarse: {
        if (!need_wc(iv, 4)) return 1;
        if (exec_model != EM_Fragment) {
          set_err(err_buf, err_cap, "OpDPd/OpFwidth only supported in Fragment shader");
          return 2;
        }
        auto *v = get_val(b, iv.w[3]);
        if (!v) { set_err(err_buf, err_cap, "OpDPd/OpFwidth missing operand"); return 3; }
        airbc::Type *velem = (v->type->kind == airbc::Type::Vector) ? v->type->elem : v->type;
        if (velem->kind != airbc::Type::Float && velem->kind != airbc::Type::Half) {
          set_err(err_buf, err_cap, "OpDPd/OpFwidth requires float or half operand");
          return 2;
        }
        const char *pfx = (iv.op == OpDPdx || iv.op == OpDPdxFine || iv.op == OpDPdxCoarse) ? "air.dfdx."
                        : (iv.op == OpDPdy || iv.op == OpDPdyFine || iv.op == OpDPdyCoarse) ? "air.dfdy."
                                                                                             : "air.fwidth.";
        std::string iname = std::string(pfx) + air_type_suffix(v->type);
        auto *df = get_or_declare_intrinsic(m, iname, v->type, {v->type}, false, false, true, &intrinsic_cache);
        values[iv.w[2]] = b.call(df, {v}, nullptr, "", kFmfRelaxed);
        break;
      }
        case OpImageWrite: {
          if (!need_wc(iv, 4)) return 1;
          uint32_t img_id = iv.w[1], coord_id = iv.w[2], texel_id = iv.w[3];
          auto *tex = get_val(b, img_id);
          auto *coord = get_val(b, coord_id);
          auto *texel = get_val(b, texel_id);
          if (!tex || !coord || !texel) { set_err(err_buf, err_cap, "OpImageWrite missing operand"); return 3; }
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          if (!is_valid_metal_image_type(itype) || itype.image_sampled != 2 || itype.image_depth == 1 ||
              itype.image_ms || (itype.image_dim == Dim_1D && itype.image_arrayed) ||
              (itype.image_dim != Dim_1D && itype.image_dim != Dim_2D && itype.image_dim != Dim_3D && itype.image_dim != Dim_Cube && itype.image_dim != Dim_Buffer)) {
            set_err(err_buf, err_cap, "OpImageWrite unsupported image type");
            return 2;
          }
          // the same texel table as OpImageRead / OpImageFetch (image_texel_kind / texel_air_suffix)
          const TexelKind wkind = image_texel_kind(itype, types);
          airbc::Type *texel_elem = (texel->type->kind == airbc::Type::Vector) ? texel->type->elem : texel->type;
          std::string tsfx;
          if ((wkind == TexelKind::F32 && texel_elem && texel_elem->kind == airbc::Type::Float) ||
              (wkind == TexelKind::F16 && texel_elem && texel_elem->kind == airbc::Type::Half) ||
              ((wkind == TexelKind::U32 || wkind == TexelKind::S32) && texel_elem == i32)) {
            tsfx = texel_air_suffix(wkind);
          } else {
            set_err(err_buf, err_cap, "OpImageWrite unsupported element type");
            return 2;
          }
          if (texel->type->kind != airbc::Type::Vector || texel->type->n != 4) {
            auto *v4 = m.vecTy(texel_elem, 4);
            airbc::Value *padded = m.constNull(v4);
            if (texel->type->kind == airbc::Type::Vector) {
              for (unsigned l = 0; l < std::min(4u, texel->type->n); ++l) {
                padded = b.insertElement(padded, b.extractElement(texel, m.constInt(i32, l)), m.constInt(i32, l));
              }
            } else {
              padded = b.insertElement(padded, texel, m.constInt(i32, 0));
            }
            texel = padded;
          }
          airbc::Value *lod = m.constInt(i32, 0);
          {
            ImageOperands io;
            if (int rc = parse_image_operands(iv, 4, "OpImageWrite", io, err_buf, err_cap)) return rc;
            if (io.mask & ~ImgOp_Lod) {
              set_err(err_buf, err_cap, "OpImageWrite unsupported image operand");
              return 2;
            }
            if (io.has(ImgOp_Lod)) lod = need_val(b, io.id(iv, ImgOp_Lod));
          }
          unsigned want_wlanes = (itype.image_dim == Dim_1D || itype.image_dim == Dim_Buffer) ? 1u
                               : (itype.image_dim == Dim_3D || itype.image_dim == Dim_Cube) ? 3u
                               : (itype.image_arrayed ? 3u : 2u);
          if (!coord_matches(coord, want_wlanes, i32) || !lod || lod->type != i32) {
            set_err(err_buf, err_cap, "OpImageWrite coordinate or lod type mismatch");
            return 2;
          }
          if (itype.image_dim == Dim_Buffer) { // texture_buffer_1d
            auto *c1 = apply_buf_bias(b, tex, trim_coord(b, coord, 1, i32));
            auto *fn_w = get_or_declare_intrinsic(m, "air.write_texture_buffer_1d." + tsfx, m.voidTy(), {tex->type, i32, texel->type, i32}, false, false, true, &intrinsic_cache);
            b.call(fn_w, {tex, c1, texel, m.constInt(i32, 3)});
          } else if (itype.image_dim == Dim_1D) { // 1D
            auto *c1 = trim_coord(b, coord, 1, i32);
            auto *fn_w = get_or_declare_intrinsic(m, "air.write_texture_1d." + tsfx, m.voidTy(), {tex->type, i32, texel->type, i32, i32}, false, false, true, &intrinsic_cache);
            b.call(fn_w, {tex, c1, texel, lod, m.constInt(i32, 3)});
          } else if (itype.image_dim == Dim_Cube) { // Cube / CubeArray
            auto *xy = trim_coord(b, coord, 2, i32);
            auto *z = b.extractElement(coord, m.constInt(i32, 2));
            if (itype.image_arrayed) {
              auto *face = b.binop(airbc::URem, z, m.constInt(i32, 6));
              auto *slice = b.binop(airbc::UDiv, z, m.constInt(i32, 6));
              auto *fn_w = get_or_declare_intrinsic(m, "air.write_texture_cube_array." + tsfx, m.voidTy(), {tex->type, m.vecTy(i32, 2), i32, i32, texel->type, i32, i32}, false, false, true, &intrinsic_cache);
              b.call(fn_w, {tex, xy, face, slice, texel, lod, m.constInt(i32, 3)});
            } else {
              auto *fn_w = get_or_declare_intrinsic(m, "air.write_texture_cube." + tsfx, m.voidTy(), {tex->type, m.vecTy(i32, 2), i32, texel->type, i32, i32}, false, false, true, &intrinsic_cache);
              b.call(fn_w, {tex, xy, z, texel, lod, m.constInt(i32, 3)});
            }
          } else if (itype.image_dim == Dim_3D) { // 3D
            auto *c3 = trim_coord(b, coord, 3, i32);
            auto *fn_w = get_or_declare_intrinsic(m, "air.write_texture_3d." + tsfx, m.voidTy(), {tex->type, m.vecTy(i32, 3), texel->type, i32, i32}, false, false, true, &intrinsic_cache);
            b.call(fn_w, {tex, c3, texel, lod, m.constInt(i32, 3)});
          } else if (itype.image_arrayed) {
            auto *xy = trim_coord(b, coord, 2, i32);
            auto *ai = b.extractElement(coord, m.constInt(i32, 2));
            auto *fn_w = get_or_declare_intrinsic(m, "air.write_texture_2d_array." + tsfx, m.voidTy(), {tex->type, m.vecTy(i32, 2), i32, texel->type, i32, i32}, false, false, true, &intrinsic_cache);
            b.call(fn_w, {tex, xy, ai, texel, lod, m.constInt(i32, 3)});
          } else {
            auto *xy = trim_coord(b, coord, 2, i32);
            auto *fn_w = get_or_declare_intrinsic(m, "air.write_texture_2d." + tsfx, m.voidTy(), {tex->type, m.vecTy(i32, 2), texel->type, i32, i32}, false, false, true, &intrinsic_cache);
            b.call(fn_w, {tex, xy, texel, lod, m.constInt(i32, 3)});
          }
          break;
        }
        case OpControlBarrier: {
          if (!need_wc(iv, 4)) return 1;
          if (!consts.count(iv.w[1]) || consts[iv.w[1]].is_spec ||
              !consts.count(iv.w[2]) || consts[iv.w[2]].is_spec ||
              !consts.count(iv.w[3]) || consts[iv.w[3]].is_spec) {
            set_err(err_buf, err_cap, "OpControlBarrier requires constant scopes and semantics");
            return 2;
          }
          uint32_t exec_scope = static_cast<uint32_t>(consts[iv.w[1]].raw);
          uint32_t mem_scope = static_cast<uint32_t>(consts[iv.w[2]].raw);
          uint32_t sem = static_cast<uint32_t>(consts[iv.w[3]].raw);
          if (mem_scope == Scope_CrossDevice || !((exec_model == EM_GLCompute && exec_scope == Scope_Workgroup) ||
                                    ((exec_model == EM_GLCompute || exec_model == EM_Fragment) && exec_scope == Scope_Subgroup))) {
            set_err(err_buf, err_cap, "OpControlBarrier only Workgroup (Compute) or Subgroup barrier is supported");
            return 2;
          }
          uint32_t flags = 3u | ((sem & MemSem_ImageMemory) ? 4u : 0u);
          if (exec_scope == Scope_Subgroup) {
            auto *fn_b = get_or_declare_intrinsic(m, "air.simdgroup.barrier", m.voidTy(), {i32, i32}, false, false, true, &intrinsic_cache);
            b.call(fn_b, {m.constInt(i32, flags), m.constInt(i32, 4)});
          } else {
            auto *fn_b = get_or_declare_intrinsic(m, "air.wg.barrier", m.voidTy(), {i32, i32}, false, false, true, &intrinsic_cache);
            b.call(fn_b, {m.constInt(i32, flags), m.constInt(i32, 1)});
          }
          break;
        }
        case OpMemoryBarrier: {
          if (!need_wc(iv, 3)) return 1;
          auto cit_s = consts.find(iv.w[1]);
          auto cit_m = consts.find(iv.w[2]);
          if (cit_s == consts.end() || cit_s->second.is_spec || cit_m == consts.end() || cit_m->second.is_spec) {
            set_err(err_buf, err_cap, "OpMemoryBarrier requires constant scope and semantics");
            return 2;
          }
          uint32_t spv_scope = static_cast<uint32_t>(cit_s->second.raw);
          uint32_t spv_sem = static_cast<uint32_t>(cit_m->second.raw);
          uint32_t air_scope = 0;
          if (spv_scope == Scope_Subgroup) air_scope = 4;
          else if (spv_scope == Scope_Workgroup) air_scope = 1;
          else if (spv_scope == Scope_Device || spv_scope == Scope_CrossDevice) air_scope = 2;
          else {
            set_err(err_buf, err_cap, "OpMemoryBarrier unsupported scope " + std::to_string(spv_scope));
            return 2;
          }
          uint32_t flags = 0;
          if (spv_sem & (MemSem_UniformMemory | MemSem_AtomicCounterMemory | MemSem_OutputMemory)) flags |= 1u; // mem_device
          if (spv_sem & (MemSem_WorkgroupMemory | MemSem_CrossWorkgroupMemory)) flags |= 2u;                      // mem_threadgroup
          if (spv_sem & MemSem_ImageMemory) flags |= 4u;                                                          // mem_texture
          if (flags == 0) flags = 3u;
          if (tg_spilled && (flags & 2u)) flags |= 1u;  // the shared memory is device memory
          // Acquire / Release / AcquireRelease / SequentiallyConsistent -> seq_cst (5), else relaxed (0).
          uint32_t order = (spv_sem & (MemSem_Acquire | MemSem_Release | MemSem_AcquireRelease | MemSem_SequentiallyConsistent))
                               ? 5u : 0u;
          auto *fn_f = get_or_declare_intrinsic(m, "air.atomic.fence", m.voidTy(), {i32, i32, i32}, false, false, true, &intrinsic_cache);
          b.call(fn_f, {m.constInt(i32, flags), m.constInt(i32, order), m.constInt(i32, air_scope)});
          break;
        }
        case OpImageTexelPointer: {
          uint32_t res_id = iv.w[2], img_ptr_id = iv.w[3], coord_id = iv.w[4], samp_id = iv.w[5];
          airbc::Value *tex = nullptr;
          if (res_array_elem_ptrs.count(img_ptr_id)) {
            auto *p = res_array_elem_ptrs[img_ptr_id];
            tex = b.load(p->type->elem, p, 8);
            if (ptr_spv_elem_tid.count(img_ptr_id) && types.count(ptr_spv_elem_tid[img_ptr_id])) {
              image_val_types[tex] = types[ptr_spv_elem_tid[img_ptr_id]];
            }
          } else {
            tex = get_val(b, img_ptr_id);
          }
          auto *coord = get_val(b, coord_id);
          auto *smp = get_val(b, samp_id);
          if (!tex || !coord || !smp) { set_err(err_buf, err_cap, "OpImageTexelPointer missing operand"); return 3; }
          SpvType itype;
          if (image_val_types.count(tex)) itype = image_val_types[tex];
          else if (global_vars.count(img_ptr_id)) {
            uint32_t ptid = global_vars[img_ptr_id].pointee_type_id;
            if (types.count(ptid)) itype = types[ptid];
          }
          if (!is_valid_metal_image_type(itype) || itype.image_sampled != 2 || itype.image_depth == 1 ||
              itype.image_ms || (itype.image_dim == Dim_1D && itype.image_arrayed) ||
              (itype.image_dim != Dim_1D && itype.image_dim != Dim_2D && itype.image_dim != Dim_3D && itype.image_dim != Dim_Buffer)) {
            set_err(err_buf, err_cap, "OpImageTexelPointer unsupported image type");
            return 2;
          }
          if (!types.count(itype.elem_id) || types[itype.elem_id].kind != SpvType::Int || types[itype.elem_id].width != 32) {
            set_err(err_buf, err_cap, "OpImageTexelPointer requires 32-bit integer storage image");
            return 2;
          }
          // Two 32-bit atomics on an RG32 image are one 64-bit atomic (pair_wide_image_atomics). Metal has none of a signed one, and an image of an array is not followed:
          // run as they stand they compare each word alone, so the shader stays as Metal source.
          const bool wide = wide_atomics.images.count(img_ptr_id) > 0;
          if ((itype.image_format == ImgFmt_Rg32ui && !wide) || itype.image_format == ImgFmt_Rg32i || (wide && itype.image_dim != Dim_2D && itype.image_dim != Dim_3D)) {
            set_err(err_buf, err_cap, "64-bit image atomic: not on one unsigned RG32 image");
            return 2;
          }
          unsigned want_lanes = (itype.image_dim == Dim_1D || itype.image_dim == Dim_Buffer) ? 1u : (itype.image_dim == Dim_3D) ? 3u : 2u;
          if (itype.image_arrayed) want_lanes += 1u;
          if (!coord_matches(coord, want_lanes, i32)) {
            set_err(err_buf, err_cap, "OpImageTexelPointer coordinate type or dimension mismatch");
            return 2;
          }
          if (itype.image_dim == Dim_Buffer) {
            if (res_array_buf_bias.count(img_ptr_id)) {
              tex_val_buf_bias[tex] = res_array_buf_bias[img_ptr_id];
            }
            coord = apply_buf_bias(b, tex, trim_coord(b, coord, 1, i32));
          }
          bool is_signed = types[itype.elem_id].is_signed;
          image_texel_ptrs[res_id] = {tex, coord, smp, itype, is_signed, wide};
          break;
        }
        case OpAtomicLoad:
        case OpAtomicStore:
        case OpAtomicCompareExchange:
        case OpAtomicExchange:
        case OpAtomicIAdd:
        case OpAtomicISub:
        case OpAtomicSMin:
        case OpAtomicUMin:
        case OpAtomicSMax:
        case OpAtomicUMax:
        case OpAtomicAnd:
        case OpAtomicOr:
        case OpAtomicXor: {
          if (!need_wc(iv, (iv.op == OpAtomicStore) ? 5 : (iv.op == OpAtomicLoad) ? 6 : (iv.op == OpAtomicCompareExchange) ? 9 : 7)) return 1;
          uint32_t ptr_word = (iv.op == OpAtomicStore) ? iv.w[1] : iv.w[3];
          if (auto tpit = image_texel_ptrs.find(ptr_word); tpit != image_texel_ptrs.end()) {
            const auto &tp = tpit->second;
            if (tp.wide && wide_atomics.lows.count(k)) break;  // written with its high half
            std::string sfx = image_air_suffix(tp.itype);
            char sign_ch = tp.is_signed ? 's' : 'u';
            if (iv.op == OpAtomicSMin || iv.op == OpAtomicSMax) {
              if (!tp.is_signed) {
                set_err(err_buf, err_cap, "signed atomic min/max on unsigned storage image");
                return 2;
              }
              sign_ch = 's';
            } else if (iv.op == OpAtomicUMin || iv.op == OpAtomicUMax) {
              if (tp.is_signed) {
                set_err(err_buf, err_cap, "unsigned atomic min/max on signed storage image");
                return 2;
              }
              sign_ch = 'u';
            }
            std::vector<airbc::Value *> cargs;
            std::vector<airbc::Type *> ctys;
            if (tp.itype.image_dim == Dim_1D || tp.itype.image_dim == Dim_Buffer) {
              auto *c1 = trim_coord(b, tp.coord, 1, i32);
              cargs.push_back(c1); ctys.push_back(i32);
            } else if (tp.itype.image_dim == Dim_3D) {
              auto *c3 = trim_coord(b, tp.coord, 3, i32);
              cargs.push_back(c3); ctys.push_back(m.vecTy(i32, 3));
            } else {
              auto *c2 = trim_coord(b, tp.coord, 2, i32);
              cargs.push_back(c2); ctys.push_back(m.vecTy(i32, 2));
              if (tp.itype.image_arrayed) {
                auto *ai = b.extractElement(tp.coord, m.constInt(i32, 2));
                cargs.push_back(ai); ctys.push_back(i32);
              }
            }
            auto *v4i32 = m.vecTy(i32, 4);
            auto splat4 = [&](airbc::Value *sv) -> airbc::Value * {
              airbc::Value *v = m.constUndef(v4i32);
              for (unsigned l = 0; l < 4; ++l) v = b.insertElement(v, sv, m.constInt(i32, l));
              return v;
            };
            if (tp.wide) {
              auto lit = wide_atomics.low_of.find(k);
              auto *lo = lit == wide_atomics.low_of.end() ? nullptr : get_val(b, insns[lit->second].w[6]);
              auto *hi = get_val(b, iv.w[6]);
              if (!lo || !hi || lo->type != i32 || hi->type != i32) { set_err(err_buf, err_cap, "64-bit image atomic: missing or non-i32 half"); return 2; }
              auto *v2 = m.vecTy(i32, 2), *v4i64 = m.vecTy(m.intTy(64), 4);
              auto *halves = b.insertElement(b.insertElement(m.constUndef(v2), lo, m.constInt(i32, 0)), hi, m.constInt(i32, 1));
              auto *word = b.cast(airbc::BitCast, halves, m.intTy(64));
              airbc::Value *words = m.constUndef(v4i64);
              for (unsigned l = 0; l < 4; ++l) words = b.insertElement(words, word, m.constInt(i32, l));
              std::vector<airbc::Type *> ptys = {tp.tex->type};
              std::vector<airbc::Value *> args = {tp.tex};
              ptys.insert(ptys.end(), ctys.begin(), ctys.end());
              args.insert(args.end(), cargs.begin(), cargs.end());
              ptys.insert(ptys.end(), {v4i64, i32, i32});
              args.insert(args.end(), {words, m.constInt(i32, 0), m.constInt(i32, 3)});
              const std::string iname = std::string("air.atomic_") + (iv.op == OpAtomicUMax ? "max" : "min") + "_explicit_" + sfx + ".u.v4i64";
              b.call(get_or_declare_intrinsic(m, iname, m.voidTy(), ptys, false, false, true, &intrinsic_cache), args);
              break;
            }
            if (iv.op == OpAtomicCompareExchange) {
              // Metal has only the weak exchange, which may fail with the value expected in place: it is tried again then, as SPIRV-Cross writes it. What the texel held
              // comes back in `expected`, the operation's result.
              auto *want = get_val(b, iv.w[7]), *cmp = get_val(b, iv.w[8]);
              if (!want || !cmp || want->type != i32 || cmp->type != i32) { set_err(err_buf, err_cap, "atomic cmpxchg on a texel: missing or non-i32 value"); return 2; }
              airbc::Builder eb(m, entry_bb);
              auto *expected = eb.allocaInst(v4i32, 16);
              entry_bb->insts.pop_back();
              hoisted_allocas.push_back(expected);
              auto *want4 = splat4(want), *cmp4 = splat4(cmp);
              auto *try_bb = m.addBlock(cur_fn, "tex_cas"), *done_bb = m.addBlock(cur_fn, "tex_cas_done");
              b.br(try_bb);
              b.setInsertBlock(try_bb);
              b.store(cmp4, expected, 16);
              std::vector<airbc::Type *> ptys = {tp.tex->type};
              std::vector<airbc::Value *> args = {tp.tex};
              ptys.insert(ptys.end(), ctys.begin(), ctys.end());
              args.insert(args.end(), cargs.begin(), cargs.end());
              ptys.insert(ptys.end(), {expected->type, v4i32, i32, i32, i32});
              args.insert(args.end(), {expected, want4, m.constInt(i32, 0), m.constInt(i32, 0), m.constInt(i32, 3)});
              const std::string iname = "air.atomic_compare_exchange_weak_explicit_" + sfx + "." + sign_ch + ".v4i32";
              auto *ok = b.call(get_or_declare_intrinsic(m, iname, i1, ptys, false, false, true, &intrinsic_cache), args);
              auto *old = b.extractElement(b.load(v4i32, expected, 16), m.constInt(i32, 0));
              auto *again = b.binop(airbc::And, b.binop(airbc::Xor, ok, m.constInt(i1, 1)), b.icmp(32 /*EQ*/, old, cmp));
              if (auto git = texel_cas_guards.find(k); git != texel_cas_guards.end()) {
                auto *guard_bb = m.addBlock(cur_fn, "tex_cas_guard");
                b.condBr(again, guard_bb, done_bb);
                cur_bb = guard_bb;
                b.setInsertBlock(guard_bb);
                auto *go = emit_loop_guard(git->second);
                b.condBr(go, try_bb, done_bb);
              } else {
                b.condBr(again, try_bb, done_bb);
              }
              cur_bb = done_bb;
              if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
              b.setInsertBlock(done_bb);
              values[iv.w[2]] = old;
              break;
            }
            const char *op_name = nullptr;
            airbc::Value *val4 = nullptr;
            if (iv.op == OpAtomicLoad) {
              op_name = "atomic_load_explicit";
            } else if (iv.op == OpAtomicStore) {
              auto *val = get_val(b, iv.w[4]);
              if (!val || val->type != i32) { set_err(err_buf, err_cap, "atomic store missing or non-i32 value"); return 2; }
              op_name = "atomic_store_explicit";
              val4 = splat4(val);
            } else {
              auto *val = get_val(b, iv.w[6]);
              if (!val || val->type != i32) { set_err(err_buf, err_cap, "atomic rmw missing or non-i32 value"); return 2; }
              if (iv.op == OpAtomicISub) {
                val = b.binop(airbc::Sub, m.constNull(i32), val);
                op_name = "atomic_fetch_add_explicit";
              } else {
                switch (iv.op) {
                  case OpAtomicExchange: op_name = "atomic_exchange_explicit"; break;
                  case OpAtomicIAdd: op_name = "atomic_fetch_add_explicit"; break;
                  case OpAtomicSMin: case OpAtomicUMin: op_name = "atomic_fetch_min_explicit"; break;
                  case OpAtomicSMax: case OpAtomicUMax: op_name = "atomic_fetch_max_explicit"; break;
                  case OpAtomicAnd: op_name = "atomic_fetch_and_explicit"; break;
                  case OpAtomicOr: op_name = "atomic_fetch_or_explicit"; break;
                  case OpAtomicXor: op_name = "atomic_fetch_xor_explicit"; break;
                  default: break;
                }
              }
              val4 = splat4(val);
            }
            std::string iname = std::string("air.") + op_name + "_" + sfx + "." + sign_ch + ".v4i32";
            std::vector<airbc::Type *> ptys = {tp.tex->type};
            std::vector<airbc::Value *> args = {tp.tex};
            if (iv.op == OpAtomicStore) {
              ptys.push_back(v4i32);
              args.push_back(val4);
            }
            ptys.insert(ptys.end(), ctys.begin(), ctys.end());
            args.insert(args.end(), cargs.begin(), cargs.end());
            if (iv.op != OpAtomicLoad && iv.op != OpAtomicStore) {
              ptys.push_back(v4i32);
              args.push_back(val4);
            }
            ptys.push_back(i32); ptys.push_back(i32);
            args.push_back(m.constInt(i32, 0)); args.push_back(m.constInt(i32, 3));
            airbc::Type *rty = (iv.op == OpAtomicStore) ? m.voidTy() : v4i32;
            auto *fn_a = get_or_declare_intrinsic(m, iname, rty, ptys, false, false, true, &intrinsic_cache);
            auto *call_v = b.call(fn_a, args);
            if (iv.op != OpAtomicStore) {
              values[iv.w[2]] = b.extractElement(call_v, m.constInt(i32, 0));
            }
            break;
          }
          auto *ptr = get_val(b, ptr_word);
          if (!ptr || ptr->type->kind != airbc::Type::Pointer) {
            set_err(err_buf, err_cap, "atomic non-pointer operand");
            return 3;
          }
          unsigned as = ptr->type->n;
          if (as != 1 && as != 3) {
            set_err(err_buf, err_cap, "unsupported atomic address space " + std::to_string(as));
            return 2;
          }
          auto *elem_ty = ptr->type->elem;
          if (!elem_ty || elem_ty->kind != airbc::Type::Int || elem_ty->n != 32) {
            set_err(err_buf, err_cap, "unsupported atomic element type (only 32-bit int supported)");
            return 2;
          }
          const char *space = (as == 3) ? "local" : "global";
          auto *scope_v = m.constInt(i32, (as == 3) ? 1 : 2);
          auto *vol_v = m.constInt(m.intTy(1), 1);
          if (iv.op == OpAtomicLoad) {
            std::string iname = std::string("air.atomic.") + space + ".load.i32";
            auto *fn_a = get_or_declare_intrinsic(m, iname, i32, {ptr->type, i32, i32, m.intTy(1)}, false, false, true, &intrinsic_cache);
            values[iv.w[2]] = b.call(fn_a, {ptr, m.constInt(i32, 0), scope_v, vol_v});
          } else if (iv.op == OpAtomicStore) {
            auto *val = get_val(b, iv.w[4]);
            if (!val) { set_err(err_buf, err_cap, "atomic store missing value"); return 3; }
            std::string iname = std::string("air.atomic.") + space + ".store.i32";
            auto *fn_a = get_or_declare_intrinsic(m, iname, m.voidTy(), {ptr->type, i32, i32, i32, m.intTy(1)}, false, false, true, &intrinsic_cache);
            b.call(fn_a, {ptr, val, m.constInt(i32, 0), scope_v, vol_v});
          } else if (iv.op == OpAtomicCompareExchange) {
            auto *val = get_val(b, iv.w[7]);
            auto *cmp = get_val(b, iv.w[8]);
            if (!val || !cmp) { set_err(err_buf, err_cap, "atomic cmpxchg missing operand"); return 3; }
            if (side.enable_atomic_fadd && as == 1 && safe_fadd_cas_ids.count(iv.w[2])) {
              auto unwrap_ssa = [&](uint32_t id) -> uint32_t {
                for (int d = 0; d < 8 && fn_insn_of.count(id); ++d) {
                  const auto &di = insns[fn_insn_of[id]];
                  if ((di.op == OpBitcast || di.op == OpCopyObject) && di.wc >= 4) id = di.w[3];
                  else break;
                }
                return id;
              };
              auto unwrap_var_and_ssa = [&](uint32_t id) -> uint32_t {
                uint32_t u = unwrap_ssa(id);
                for (int d = 0; d < 4 && load_var_gen.count(u); ++d) {
                  auto [vid, vgen] = load_var_gen[u];
                  if (!var_last_store.count(vid) || var_last_store[vid].second != vgen || var_last_store[vid].first == 0u) break;
                  u = unwrap_ssa(var_last_store[vid].first);
                }
                return u;
              };
              uint32_t cmp_u = unwrap_var_and_ssa(iv.w[8]);
              bool cmp_has_var = load_var_gen.count(cmp_u) > 0;
              uint32_t cmp_var = cmp_has_var ? load_var_gen[cmp_u].first : 0;
              uint32_t cmp_gen = cmp_has_var ? load_var_gen[cmp_u].second : 0;
              uint32_t val_u = unwrap_var_and_ssa(iv.w[7]);
              auto matches_old = [&](uint32_t x) -> bool {
                x = unwrap_ssa(x);
                if (x == cmp_u) return true;
                if (cmp_has_var && load_var_gen.count(x)) {
                  return load_var_gen[x].first == cmp_var && load_var_gen[x].second == cmp_gen;
                }
                return false;
              };
              if (fn_insn_of.count(val_u) && insns[fn_insn_of[val_u]].op == OpFAdd && insns[fn_insn_of[val_u]].wc >= 5) {
                const auto &fadd_iv = insns[fn_insn_of[val_u]];
                uint32_t delta_id = 0;
                if (matches_old(fadd_iv.w[3])) delta_id = fadd_iv.w[4];
                else if (matches_old(fadd_iv.w[4])) delta_id = fadd_iv.w[3];
                if (delta_id != 0) {
                  auto *dv = get_val(b, delta_id);
                  if (dv && dv->type == m.floatTy()) {
                    if (!dm_atomic_add_f32_fn) {
                      auto *f32 = m.floatTy();
                      auto *fp_dev = m.ptrTy(f32, 1);
                      auto *fn_fa = get_or_declare_intrinsic(
                          m, "air.atomic.global.add.f32", f32,
                          {fp_dev, f32, i32, i32, m.intTy(1)}, false, false, true, &intrinsic_cache);
                      auto *helper_fty = m.fnTy(m.voidTy(), {fp_dev, f32});
                      dm_atomic_add_f32_fn = m.addFunction("dm_atomic_add_f32", helper_fty);
                      dm_atomic_add_f32_fn->linkage = airbc::Link_Internal;
                      dm_atomic_add_f32_fn->attrs = m.attrList(
                          {airbc::Attr::get("noinline"), airbc::Attr::get("nounwind"), airbc::Attr::get("willreturn")},
                          {},
                          {{airbc::Attr::get("nocapture")}, {}});
                      auto *hbb = m.addBlock(dm_atomic_add_f32_fn, "entry");
                      airbc::Builder hb(m, hbb);
                      hb.call(fn_fa, {dm_atomic_add_f32_fn->args[0], dm_atomic_add_f32_fn->args[1],
                                      m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(m.intTy(1), 1)});
                      hb.retVoid();
                    }
                    auto *fptr = b.cast(airbc::BitCast, ptr, m.ptrTy(m.floatTy(), 1));
                    b.call(dm_atomic_add_f32_fn, {fptr, dv});
                    values[iv.w[2]] = cmp;
                    ++atomic_fadd_matched;
                    break;
                  }
                }
              }
            }
            airbc::Builder eb(m, entry_bb);
            auto *exp_alloca = eb.allocaInst(i32, 4);
            entry_bb->insts.pop_back();
            hoisted_allocas.push_back(exp_alloca);
            b.store(cmp, exp_alloca, 4);
            // As `xcrun metal` lowers atomic_compare_exchange_weak_explicit for the AIR versions we emit (2.6-2.8, checked
            // for macOS 14 / 15 / 26 and iOS 17 / 18 / 26): 7 operands (ptr, expected*, desired, success order, failure order,
            // scope, volatile); only AIR 2.9 adds an `i32 0` before the volatile flag, and the 8-operand form crashes the
            // compiler service on 2.6. The i32 it returns is the value the location held (the exchange happened iff it equals
            // the expected value), which is exactly OpAtomicCompareExchange's result: one call is the whole operation. It used
            // to read that return as a 0 = failure flag and retry successful exchanges: wrong results, and a GPU hang when
            // desired == expected (found by difffuzz's atomics suite).
            std::string iname = std::string("air.atomic.") + space + ".cmpxchg.weak.i32";
            auto *fn_a = get_or_declare_intrinsic(m, iname, i32, {ptr->type, exp_alloca->type, i32, i32, i32, i32, m.intTy(1)}, false, false, true, &intrinsic_cache);
            auto *old_val = b.call(fn_a, {ptr, exp_alloca, val, m.constInt(i32, 0), m.constInt(i32, 0), scope_v, vol_v});
            values[iv.w[2]] = old_val;
          } else {
            auto *val = get_val(b, iv.w[6]);
            if (!val) { set_err(err_buf, err_cap, "atomic rmw missing value"); return 3; }
            const char *op_sfx = nullptr;
            switch (iv.op) {
              case OpAtomicExchange: op_sfx = "xchg.i32"; break;
              case OpAtomicIAdd: op_sfx = "add.u.i32"; break;
              case OpAtomicISub: op_sfx = "sub.u.i32"; break;
              case OpAtomicSMin: op_sfx = "min.s.i32"; break;
              case OpAtomicUMin: op_sfx = "min.u.i32"; break;
              case OpAtomicSMax: op_sfx = "max.s.i32"; break;
              case OpAtomicUMax: op_sfx = "max.u.i32"; break;
              case OpAtomicAnd: op_sfx = "and.u.i32"; break;
              case OpAtomicOr: op_sfx = "or.u.i32"; break;
              case OpAtomicXor: op_sfx = "xor.u.i32"; break;
              default: break;
            }
            std::string iname = std::string("air.atomic.") + space + "." + op_sfx;
            auto *fn_a = get_or_declare_intrinsic(m, iname, i32, {ptr->type, i32, i32, i32, m.intTy(1)}, false, false, true, &intrinsic_cache);
            values[iv.w[2]] = b.call(fn_a, {ptr, val, m.constInt(i32, 0), scope_v, vol_v});
          }
          break;
        }
        case OpAtomicFAddEXT: {
          if (!need_wc(iv, 7)) return 1;
          auto *ptr = get_val(b, iv.w[3]);
          auto *val = get_val(b, iv.w[6]);
          if (!ptr || !val) { set_err(err_buf, err_cap, "OpAtomicFAddEXT missing operand"); return 3; }
          if (ptr->type->kind != airbc::Type::Pointer || ptr->type->n != 1 || ptr->type->elem != m.floatTy() || val->type != m.floatTy()) {
            set_err(err_buf, err_cap, "OpAtomicFAddEXT requires device float32 pointer and float32 value");
            return 2;
          }
          uint32_t spv_scope = consts.count(iv.w[4]) ? static_cast<uint32_t>(consts[iv.w[4]].raw) : uint32_t{Scope_Device};
          uint32_t air_scope = (spv_scope == Scope_Workgroup) ? 1u : 2u;
          auto *fn_fa = get_or_declare_intrinsic(
              m, "air.atomic.global.add.f32", m.floatTy(),
              {ptr->type, m.floatTy(), i32, i32, m.intTy(1)}, false, false, true, &intrinsic_cache);
          values[iv.w[2]] = b.call(fn_fa, {ptr, val, m.constInt(i32, 0), m.constInt(i32, air_scope), m.constInt(m.intTy(1), 1)});
          break;
        }
        case OpGroupNonUniformElect: {
          if (!need_wc(iv, 4)) return 1;
          auto *fn_l = get_or_declare_intrinsic(m, "air.simd_is_first", m.intTy(1), {}, false, false, true, &intrinsic_cache);
          values[iv.w[2]] = b.call(fn_l, {});
          break;
        }
        case OpGroupNonUniformAll:
        case OpGroupNonUniformAny: {
          auto *pred = need_val(b, iv.w[4]);
          const char *iname = (iv.op == OpGroupNonUniformAll) ? "air.simd_all" : "air.simd_any";
          auto *fn_s = get_or_declare_intrinsic(m, iname, m.intTy(1), {m.intTy(1)}, false, false, true, &intrinsic_cache);
          values[iv.w[2]] = b.call(fn_s, {pred});
          break;
        }
        case OpGroupNonUniformBallot: {
          auto *pred = need_val(b, iv.w[4]);
          auto *i64 = m.intTy(64);
          auto *v4 = m.vecTy(i32, 4);
          if (fc_mwa3 && synth_lane_arg_idx >= 0) {
            auto *fn_isdef = get_or_declare_intrinsic(
                m, "air.is_function_constant_defined", m.intTy(1), {m.ptrTy(m.intTy(8), 2)}, false, false, false, &intrinsic_cache);
            auto *is_def = b.call(fn_isdef, {fc_mwa3});
            auto *fc_val = b.load(m.intTy(8), fc_mwa3, 1);
            auto *fc_true = b.icmp(33 /*NE*/, fc_val, m.constInt(m.intTy(8), 0));
            auto *use_kk3 = b.select(is_def, fc_true, m.constInt(m.intTy(1), 0));
            auto *kk3_bb = m.addBlock(cur_fn, "kk3_bal");
            auto *bal_bb = m.addBlock(cur_fn, "nat_bal");
            auto *merge_bb = m.addBlock(cur_fn, "mrg_bal");
            b.condBr(use_kk3, kk3_bb, bal_bb);

            b.setInsertBlock(kk3_bb);
            auto *lane_m = b.binop(airbc::And, cur_fn->args[synth_lane_arg_idx], m.constInt(i32, 31));
            auto *bit = b.binop(airbc::Shl, b.cast(airbc::ZExt, pred, i32), lane_m);
            auto *fn_or = get_or_declare_intrinsic(m, "air.simd_or.u.i32", i32, {i32}, false, false, true, &intrinsic_cache);
            auto *lo_k = b.call(fn_or, {bit});
            auto *v4_k = b.insertElement(m.constNull(v4), lo_k, m.constInt(i32, 0));
            b.br(merge_bb);

            b.setInsertBlock(bal_bb);
            auto *fn_s = get_or_declare_intrinsic(m, "air.simd_ballot.i64", i64, {m.intTy(1)}, false, false, true, &intrinsic_cache);
            auto *mask64 = b.call(fn_s, {pred});
            auto *lo_b = b.cast(airbc::Trunc, mask64, i32);
            auto *hi_b = b.cast(airbc::Trunc, b.binop(airbc::LShr, mask64, m.constInt(i64, 32)), i32);
            airbc::Value *v4_b = b.insertElement(m.constNull(v4), lo_b, m.constInt(i32, 0));
            v4_b = b.insertElement(v4_b, hi_b, m.constInt(i32, 1));
            b.br(merge_bb);

            cur_bb = merge_bb;
            if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
            b.setInsertBlock(merge_bb);
            auto *phi = b.phi(v4, {});
            phi->ops.push_back(v4_k);
            phi->bbs.push_back(kk3_bb);
            phi->ops.push_back(v4_b);
            phi->bbs.push_back(bal_bb);
            values[iv.w[2]] = phi;
          } else {
            auto *fn_s = get_or_declare_intrinsic(m, "air.simd_ballot.i64", i64, {m.intTy(1)}, false, false, true, &intrinsic_cache);
            auto *mask64 = b.call(fn_s, {pred});
            auto *lo = b.cast(airbc::Trunc, mask64, i32);
            auto *hi = b.cast(airbc::Trunc, b.binop(airbc::LShr, mask64, m.constInt(i64, 32)), i32);
            airbc::Value *res = m.constNull(v4);
            res = b.insertElement(res, lo, m.constInt(i32, 0));
            res = b.insertElement(res, hi, m.constInt(i32, 1));
            values[iv.w[2]] = res;
          }
          break;
        }
        case OpGroupNonUniformBroadcastFirst:
        case OpGroupNonUniformBroadcast:
        case OpGroupNonUniformShuffle:
        case OpGroupNonUniformShuffleXor:
        case OpGroupNonUniformShuffleUp:
        case OpGroupNonUniformShuffleDown:
        case OpGroupNonUniformQuadBroadcast:
        case OpGroupNonUniformQuadSwap: {
          auto *val = need_val(b, iv.w[4]);
          airbc::Value *arg2 = nullptr;
          if (iv.op != OpGroupNonUniformBroadcastFirst) {
            if (iv.wc < 6) return 1;
            auto *raw_a2 = need_val(b, iv.w[5]);
            if (iv.op == OpGroupNonUniformQuadSwap) {
              if (!consts.count(iv.w[5]) || consts[iv.w[5]].is_spec) {
                set_err(err_buf, err_cap, "OpGroupNonUniformQuadSwap requires constant direction");
                return 2;
              }
              uint32_t dir = static_cast<uint32_t>(consts[iv.w[5]].raw);
              if (dir > 2) {
                set_err(err_buf, err_cap, "OpGroupNonUniformQuadSwap unsupported direction");
                return 2;
              }
              arg2 = m.constInt(m.intTy(16), (dir == 0) ? 1 : (dir == 1) ? 2 : 3);
            } else {
              if (!raw_a2->type || raw_a2->type->kind != airbc::Type::Int || raw_a2->type->n == 1) {
                set_err(err_buf, err_cap, "OpGroupNonUniform lane/id operand must be integer");
                return 2;
              }
              arg2 = (raw_a2->type->n == 16) ? raw_a2
                   : (raw_a2->type->n < 16)  ? static_cast<airbc::Value *>(b.cast(airbc::ZExt, raw_a2, m.intTy(16)))
                                             : static_cast<airbc::Value *>(b.cast(airbc::Trunc, raw_a2, m.intTy(16)));
            }
          }
          auto shuf1 = [&](airbc::Type *st, airbc::Value *sv) -> airbc::Value * {
            if (st->kind == airbc::Type::Int && st->n > 32) {
              set_err(err_buf, err_cap, "OpGroupNonUniform 64-bit integer not supported");
              return nullptr;
            }
            if (st->kind != airbc::Type::Float && st->kind != airbc::Type::Half && st->kind != airbc::Type::Int) {
              set_err(err_buf, err_cap, "OpGroupNonUniform unsupported element type");
              return nullptr;
            }
            bool is_bool = (st == m.intTy(1));
            airbc::Type *wt = is_bool ? i32 : st;
            airbc::Value *wv = is_bool ? b.cast(airbc::ZExt, sv, i32) : sv;
            std::string tsfx = (wt->kind == airbc::Type::Float) ? "f32" : (wt->kind == airbc::Type::Half) ? "f16" : ("u." + air_type_suffix(wt));
            airbc::Value *res_w = nullptr;
            if (iv.op == OpGroupNonUniformBroadcastFirst) {
              auto *fn_s = get_or_declare_intrinsic(m, "air.simd_broadcast_first." + tsfx, wt, {wt}, false, false, true, &intrinsic_cache);
              res_w = b.call(fn_s, {wv});
            } else {
              const char *base = (iv.op == OpGroupNonUniformBroadcast) ? "air.simd_broadcast."
                               : (iv.op == OpGroupNonUniformShuffleXor) ? "air.simd_shuffle_xor."
                               : (iv.op == OpGroupNonUniformShuffleUp) ? "air.simd_shuffle_up."
                               : (iv.op == OpGroupNonUniformShuffleDown) ? "air.simd_shuffle_down."
                               : (iv.op == OpGroupNonUniformQuadBroadcast) ? "air.quad_broadcast."
                               : (iv.op == OpGroupNonUniformQuadSwap) ? "air.quad_shuffle_xor."
                                                                      : "air.simd_shuffle.";
              auto *fn_s = get_or_declare_intrinsic(m, std::string(base) + tsfx, wt, {wt, m.intTy(16)}, false, false, true, &intrinsic_cache);
              res_w = b.call(fn_s, {wv, arg2});
            }
            return is_bool ? b.icmp(33 /*NE*/, res_w, m.constInt(i32, 0)) : res_w;
          };
          if (val->type->kind == airbc::Type::Vector) {
            airbc::Value *vec = m.constUndef(val->type);
            for (unsigned l = 0; l < val->type->n; ++l) {
              auto *el = shuf1(val->type->elem, b.extractElement(val, m.constInt(i32, l)));
              if (!el) return 2;
              vec = b.insertElement(vec, el, m.constInt(i32, l));
            }
            values[iv.w[2]] = vec;
          } else {
            auto *res = shuf1(val->type, val);
            if (!res) return 2;
            values[iv.w[2]] = res;
          }
          break;
        }
        case OpGroupNonUniformAllEqual: {
          if (!need_wc(iv, 5)) return 1;
          auto *val = need_val(b, iv.w[4]);
          auto eq_first1 = [&](airbc::Type *st, airbc::Value *sv) -> airbc::Value * {
            if ((st->kind == airbc::Type::Int && st->n > 32) ||
                (st->kind != airbc::Type::Float && st->kind != airbc::Type::Half && st->kind != airbc::Type::Int)) {
              set_err(err_buf, err_cap, "OpGroupNonUniformAllEqual unsupported element type");
              return nullptr;
            }
            bool is_bool = (st == m.intTy(1));
            airbc::Type *wt = is_bool ? i32 : st;
            airbc::Value *wv = is_bool ? b.cast(airbc::ZExt, sv, i32) : sv;
            std::string tsfx = (wt->kind == airbc::Type::Float) ? "f32" : (wt->kind == airbc::Type::Half) ? "f16" : ("u." + air_type_suffix(wt));
            auto *fn_f = get_or_declare_intrinsic(m, "air.simd_broadcast_first." + tsfx, wt, {wt}, false, false, true, &intrinsic_cache);
            auto *first_w = b.call(fn_f, {wv});
            if (wt->kind == airbc::Type::Float || wt->kind == airbc::Type::Half) {
              return b.fcmp(1 /*OEQ*/, wv, first_w, airbc::FMF_Strict);
            }
            return b.icmp(32 /*EQ*/, wv, first_w);
          };
          airbc::Value *lane_eq = nullptr;
          if (val->type->kind == airbc::Type::Vector) {
            lane_eq = eq_first1(val->type->elem, b.extractElement(val, m.constInt(i32, 0)));
            if (!lane_eq) return 2;
            for (unsigned l = 1; l < val->type->n; ++l) {
              auto *el = eq_first1(val->type->elem, b.extractElement(val, m.constInt(i32, l)));
              if (!el) return 2;
              lane_eq = b.binop(airbc::And, lane_eq, el);
            }
          } else {
            lane_eq = eq_first1(val->type, val);
            if (!lane_eq) return 2;
          }
          auto *fn_all = get_or_declare_intrinsic(m, "air.simd_all", m.intTy(1), {m.intTy(1)}, false, false, true, &intrinsic_cache);
          values[iv.w[2]] = b.call(fn_all, {lane_eq});
          break;
        }
        case OpGroupNonUniformBallotBitExtract: {
          if (!need_wc(iv, 6)) return 1;
          auto *bal = need_val(b, iv.w[4]);
          auto *idx = need_val(b, iv.w[5]);
          if (bal->type->kind != airbc::Type::Vector || bal->type->elem != i32) {
            set_err(err_buf, err_cap, "OpGroupNonUniformBallotBitExtract requires uvec4 ballot");
            return 2;
          }
          if (!idx->type || idx->type->kind != airbc::Type::Int || idx->type->n == 1) {
            set_err(err_buf, err_cap, "OpGroupNonUniformBallotBitExtract index must be integer");
            return 2;
          }
          if (idx->type->n < 32) idx = b.cast(airbc::ZExt, idx, i32);
          else if (idx->type->n > 32) idx = b.cast(airbc::Trunc, idx, i32);
          auto *w0 = b.extractElement(bal, m.constInt(i32, 0));
          auto *bit = b.binop(airbc::And, b.binop(airbc::LShr, w0, b.binop(airbc::And, idx, m.constInt(i32, 31))), m.constInt(i32, 1));
          auto *in_range = b.icmp(36 /*ULT*/, idx, m.constInt(i32, 32));
          values[iv.w[2]] = b.select(in_range, b.icmp(33 /*NE*/, bit, m.constInt(i32, 0)), m.constInt(m.intTy(1), 0));
          break;
        }
        case OpGroupNonUniformBallotBitCount: {
          if (!need_wc(iv, 6)) return 1;
          uint32_t gop = iv.w[4];
          auto *bal = need_val(b, iv.w[5]);
          if (bal->type->kind != airbc::Type::Vector || bal->type->elem != i32) {
            set_err(err_buf, err_cap, "OpGroupNonUniformBallotBitCount requires uvec4 ballot");
            return 2;
          }
          auto *w0 = b.extractElement(bal, m.constInt(i32, 0));
          if (gop == 1 || gop == 2) {
            if (synth_lane_arg_idx < 0) {
              set_err(err_buf, err_cap, "OpGroupNonUniformBallotBitCount scan missing lane arg");
              return 3;
            }
            auto *lane = b.binop(airbc::And, cur_fn->args[static_cast<size_t>(synth_lane_arg_idx)], m.constInt(i32, 31));
            auto *sh = b.binop(airbc::Sub, m.constInt(i32, 31), lane);
            auto *le_mask = b.binop(airbc::LShr, m.constInt(i32, -1), sh);
            auto *mask = (gop == 1) ? le_mask : b.binop(airbc::LShr, le_mask, m.constInt(i32, 1));
            w0 = b.binop(airbc::And, w0, mask);
          } else if (gop != 0) {
            set_err(err_buf, err_cap, "OpGroupNonUniformBallotBitCount unsupported GroupOperation");
            return 2;
          }
          auto *fn_pc = get_or_declare_intrinsic(m, "air.popcount.i32", i32, {i32}, false, false, false, &intrinsic_cache);
          values[iv.w[2]] = b.call(fn_pc, {w0});
          break;
        }
        case OpGroupNonUniformBallotFindLSB:
        case OpGroupNonUniformBallotFindMSB: {
          if (!need_wc(iv, 5)) return 1;
          auto *bal = need_val(b, iv.w[4]);
          if (bal->type->kind != airbc::Type::Vector || bal->type->elem != i32) {
            set_err(err_buf, err_cap, "OpGroupNonUniformBallotFindLSB/MSB requires uvec4 ballot");
            return 2;
          }
          auto *w0 = b.extractElement(bal, m.constInt(i32, 0));
          if (iv.op == OpGroupNonUniformBallotFindLSB) {
            auto *fn_ctz = get_or_declare_intrinsic(m, "air.ctz.i32", i32, {i32, m.intTy(1)}, false, false, false, &intrinsic_cache);
            values[iv.w[2]] = b.call(fn_ctz, {w0, m.constInt(m.intTy(1), 0)});
          } else {
            auto *fn_clz = get_or_declare_intrinsic(m, "air.clz.i32", i32, {i32, m.intTy(1)}, false, false, false, &intrinsic_cache);
            auto *clz = b.call(fn_clz, {w0, m.constInt(m.intTy(1), 0)});
            values[iv.w[2]] = b.binop(airbc::Sub, m.constInt(i32, 31), clz);
          }
          break;
        }
        case OpGroupNonUniformIAdd:
        case OpGroupNonUniformFAdd:
        case OpGroupNonUniformIMul:
        case OpGroupNonUniformFMul:
        case OpGroupNonUniformSMin:
        case OpGroupNonUniformUMin:
        case OpGroupNonUniformFMin:
        case OpGroupNonUniformSMax:
        case OpGroupNonUniformUMax:
        case OpGroupNonUniformFMax:
        case OpGroupNonUniformBitwiseAnd:
        case OpGroupNonUniformBitwiseOr:
        case OpGroupNonUniformBitwiseXor:
        case OpGroupNonUniformLogicalAnd:
        case OpGroupNonUniformLogicalOr:
        case OpGroupNonUniformLogicalXor: {
          if (!need_wc(iv, 6)) return 1;
          uint32_t gop = iv.w[4];
          auto *val = need_val(b, iv.w[5]);
          bool is_scan = (gop == 1 || gop == 2);
          if (gop != 0 && !is_scan) {
            set_err(err_buf, err_cap, "OpGroupNonUniform arithmetic unsupported GroupOperation");
            return 2;
          }
          if (is_scan && iv.op != OpGroupNonUniformIAdd && iv.op != OpGroupNonUniformFAdd &&
              iv.op != OpGroupNonUniformIMul && iv.op != OpGroupNonUniformFMul) {
            set_err(err_buf, err_cap, "OpGroupNonUniform scan only supported for IAdd/FAdd/IMul/FMul");
            return 2;
          }
          auto reduce1 = [&](airbc::Type *st, airbc::Value *sv) -> airbc::Value * {
            if ((st->kind == airbc::Type::Int && st->n > 32) ||
                (st->kind != airbc::Type::Float && st->kind != airbc::Type::Half && st->kind != airbc::Type::Int)) {
              set_err(err_buf, err_cap, "OpGroupNonUniform arithmetic unsupported element type");
              return nullptr;
            }
            if (iv.op == OpGroupNonUniformLogicalAnd || iv.op == OpGroupNonUniformLogicalOr || iv.op == OpGroupNonUniformLogicalXor) {
              if (st != m.intTy(1)) {
                set_err(err_buf, err_cap, "OpGroupNonUniformLogical* requires bool operand");
                return nullptr;
              }
              auto *iv32 = b.cast(airbc::ZExt, sv, i32);
              const char *lname = (iv.op == OpGroupNonUniformLogicalAnd) ? "air.simd_and.u.i32"
                                : (iv.op == OpGroupNonUniformLogicalOr)  ? "air.simd_or.u.i32"
                                                                         : "air.simd_xor.u.i32";
              auto *fn_l = get_or_declare_intrinsic(m, lname, i32, {i32}, false, false, true, &intrinsic_cache);
              return b.icmp(33 /*NE*/, b.call(fn_l, {iv32}), m.constInt(i32, 0));
            }
            if (st == m.intTy(1)) {
              set_err(err_buf, err_cap, "OpGroupNonUniform arithmetic/bitwise does not support i1");
              return nullptr;
            }
            bool is_f = (st->kind == airbc::Type::Float || st->kind == airbc::Type::Half);
            bool is_s = (iv.op == OpGroupNonUniformSMin || iv.op == OpGroupNonUniformSMax);
            std::string tsfx = (st->kind == airbc::Type::Float) ? "f32"
                             : (st->kind == airbc::Type::Half)  ? "f16"
                                                                : (std::string(is_s ? "s." : "u.") + air_type_suffix(st));
            const char *base = nullptr;
            if (gop == 1) {
              base = (iv.op == OpGroupNonUniformIAdd || iv.op == OpGroupNonUniformFAdd)
                         ? "air.simd_prefix_inclusive_sum."
                         : "air.simd_prefix_inclusive_product.";
            } else if (gop == 2) {
              base = (iv.op == OpGroupNonUniformIAdd || iv.op == OpGroupNonUniformFAdd)
                         ? "air.simd_prefix_exclusive_sum."
                         : "air.simd_prefix_exclusive_product.";
            } else {
              switch (iv.op) {
                case OpGroupNonUniformIAdd:
                case OpGroupNonUniformFAdd: base = "air.simd_sum."; break;
                case OpGroupNonUniformIMul:
                case OpGroupNonUniformFMul: base = "air.simd_product."; break;
                case OpGroupNonUniformSMin:
                case OpGroupNonUniformUMin:
                case OpGroupNonUniformFMin: base = "air.simd_min."; break;
                case OpGroupNonUniformSMax:
                case OpGroupNonUniformUMax:
                case OpGroupNonUniformFMax: base = "air.simd_max."; break;
                case OpGroupNonUniformBitwiseAnd: base = "air.simd_and."; break;
                case OpGroupNonUniformBitwiseOr:  base = "air.simd_or."; break;
                case OpGroupNonUniformBitwiseXor: base = "air.simd_xor."; break;
                default: break;
              }
            }
            auto *fn_r = get_or_declare_intrinsic(m, std::string(base) + tsfx, st, {st}, false, false, true, &intrinsic_cache);
            return b.call(fn_r, {sv}, nullptr, "", is_f ? kFmfRelaxed : 0);
          };
          if (val->type->kind == airbc::Type::Vector) {
            airbc::Value *vec = m.constUndef(val->type);
            for (unsigned l = 0; l < val->type->n; ++l) {
              auto *el = reduce1(val->type->elem, b.extractElement(val, m.constInt(i32, l)));
              if (!el) return 2;
              vec = b.insertElement(vec, el, m.constInt(i32, l));
            }
            values[iv.w[2]] = vec;
          } else {
            auto *res = reduce1(val->type, val);
            if (!res) return 2;
            values[iv.w[2]] = res;
          }
          break;
        }
      case OpKill: {
        if (parsed.kill_ends && depth == 0) {
          b.call(get_or_declare_intrinsic(m, "air.discard_fragment", m.voidTy(), {}, /*is_noreturn=*/false, /*is_sample=*/false,
                                          /*is_side_effect_willreturn=*/true, &intrinsic_cache), {});
          if (ret_ty->kind == airbc::Type::Void) b.retVoid();
          else b.ret(m.constNull(ret_ty));
          break;
        }
        b.unreachable();  // lower_kill_to_helper left it: no path reaches this block
        break;
      }
      case OpDemoteToHelperInvocation: {
        if (late_alloca) {
          b.store(m.constInt(m.intTy(8), 1), late_alloca, 1);
          ++late_discards;
          break;
        }
        auto *disc = get_or_declare_intrinsic(
            m, "air.discard_fragment", m.voidTy(), {},
            /*is_noreturn=*/false, /*is_sample=*/false, /*is_side_effect_willreturn=*/true, &intrinsic_cache);
        b.call(disc, {});
        break;
      }
      case OpExtInst: {
        if (non_semantic_ext_ids.count(iv.w[3])) {
          break;
        }
        if (iv.w[3] != glsl_ext_id || iv.wc < 6) {
          set_err(err_buf, err_cap, "unsupported OpExtInst set");
          return 2;
        }
        uint32_t ext_op = iv.w[4];
        const std::string en = std::string("GLSL.std.450 ") + glsl_std_450_name(ext_op);
        // Every GLSL.std.450 instruction has a fixed operand list (the grammar has no optional operand there), so the
        // word count is checked once here and the handlers below read operands 0..n-1 without checking it.
        if (const int ext_nops = glsl_std_450_operand_count(ext_op);
            ext_nops >= 0 && iv.wc != 5u + static_cast<unsigned>(ext_nops)) {
          set_err(err_buf, err_cap, en + " takes " + std::to_string(ext_nops) + " operand(s), the instruction has " +
                                        std::to_string(iv.wc - 5u) + " (malformed SPIR-V)");
          return 3;
        }
        auto *rty = types[iv.w[1]].air_ty;
        if (!rty) { set_err(err_buf, err_cap, en + " missing result type (malformed SPIR-V)"); return 3; }
        // First shape error seen by the checks below (2 = unsupported, 3 = malformed); reported when `res` stays null.
        int ext_rc = 0;
        auto fail = [&](int rc, const std::string &msg) -> bool {
          if (!ext_rc) { set_err(err_buf, err_cap, msg); ext_rc = rc; }
          return false;
        };
        auto req = [&](airbc::Type *ty, ElemCat cat, unsigned lanes, uint32_t supported, uint32_t spec, const char *what) -> bool {
          if (ext_rc) return false;
          int rc = require_ty(ty, cat, lanes, supported, spec, en + " " + what);
          if (rc) ext_rc = rc;
          return rc == 0;
        };
        auto req_fp = [&](airbc::Type *ty, const char *what, unsigned lanes = kAnyLanes) -> bool {
          return req(ty, ElemCat::Fp, lanes, kWFp, kWAll, what);
        };
        auto req_int = [&](airbc::Type *ty, const char *what, unsigned lanes = kAnyLanes, uint32_t supported = kWAll) -> bool {
          return req(ty, ElemCat::Int, lanes, supported, kWAll, what);
        };
        // Operand `k` (0-based after the opcode word), or null (recorded as malformed) when undefined.
        auto opnd = [&](unsigned k, const char *what) -> airbc::Value * {
          if (ext_rc) return nullptr;
          auto *v = get_val(b, iv.w[5 + k]);
          if (!v || !v->type) fail(3, en + " " + what + " is undefined (malformed SPIR-V)");
          return v;
        };
        // Operand `k` that the spec requires to have exactly the Result type.
        auto opnd_rty = [&](unsigned k, const char *what) -> airbc::Value * {
          auto *v = opnd(k, what);
          if (v && v->type != rty) {
            fail(3, en + " " + what + " type must match the Result type (malformed SPIR-V)");
            return nullptr;
          }
          return v;
        };
        auto splat_scalar_like = [&](airbc::Value *scalar_val, airbc::Type *target_ty) -> airbc::Value * {
          if (target_ty->kind != airbc::Type::Vector) return scalar_val;
          airbc::Value *vec = m.constUndef(target_ty);
          for (unsigned l = 0; l < target_ty->n; ++l) {
            vec = b.insertElement(vec, scalar_val, m.constInt(i32, l));
          }
          return vec;
        };
        auto emit_dot_fp = [&](airbc::Value *va, airbc::Value *vb) -> airbc::Value * {
          auto *prod = b.binop(airbc::FMul, va, vb, kFmfRelaxed);
          if (va->type->kind != airbc::Type::Vector) return prod;
          airbc::Value *acc = b.extractElement(prod, m.constInt(i32, 0));
          for (unsigned c = 1; c < va->type->n; ++c) {
            acc = b.binop(airbc::FAdd, acc, b.extractElement(prod, m.constInt(i32, c)), kFmfRelaxed);
          }
          return acc;
        };
        auto lane = [&](airbc::Value *v, unsigned l) -> airbc::Value * {
          return (v->type->kind == airbc::Type::Vector) ? b.extractElement(v, m.constInt(i32, l)) : v;
        };
        // Applies `fn_scalar(scalar_ty, x_lane, lane_index)` per lane of `x` (which has the Result type).
        auto per_lane = [&](airbc::Value *x, auto fn_scalar) -> airbc::Value * {
          if (rty->kind != airbc::Type::Vector) return fn_scalar(rty, x, 0u);
          airbc::Value *vec = m.constUndef(rty);
          for (unsigned l = 0; l < rty->n; ++l) {
            vec = b.insertElement(vec, fn_scalar(rty->elem, lane(x, l), l), m.constInt(i32, l));
          }
          return vec;
        };
        auto call_1 = [&](const char *base, uint8_t fmf = kFmfRelaxed) -> airbc::Value * {
          if (!req_fp(rty, "Result")) return nullptr;
          auto *x = opnd_rty(0, "x");
          if (!x) return nullptr;
          return per_lane(x, [&](airbc::Type *st, airbc::Value *sa, unsigned) {
            auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name(base, st), st, {st}, false, false, false, &intrinsic_cache);
            return b.call(fn_i, {sa}, nullptr, "", fmf);
          });
        };
        auto call_2 = [&](const char *base, uint8_t fmf = kFmfRelaxed) -> airbc::Value * {
          if (!req_fp(rty, "Result")) return nullptr;
          auto *x = opnd_rty(0, "x");
          auto *y = opnd_rty(1, "y");
          if (!x || !y) return nullptr;
          return per_lane(x, [&](airbc::Type *st, airbc::Value *sa, unsigned l) {
            auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name(base, st), st, {st, st}, false, false, false, &intrinsic_cache);
            return b.call(fn_i, {sa, lane(y, l)}, nullptr, "", fmf);
          });
        };
        airbc::Value *res = nullptr;
        switch (ext_op) {
          case GLSLstd450Round:  res = call_1("air.fast_round"); break;
          case GLSLstd450FAbs:  res = call_1("air.fast_fabs"); break;
          case GLSLstd450RoundEven:  res = call_1("air.fast_rint"); break;
          case GLSLstd450Sqrt: res = call_1("air.fast_sqrt"); break;
          case GLSLstd450InverseSqrt: res = call_1("air.fast_rsqrt"); break;
          case GLSLstd450Sin: res = call_1("air.fast_sin"); break;
          case GLSLstd450Cos: res = call_1("air.fast_cos"); break;
          case GLSLstd450Tan: res = call_1("air.fast_tan"); break;
          case GLSLstd450Asin: res = call_1("air.fast_asin"); break;
          case GLSLstd450Acos: res = call_1("air.fast_acos"); break;
          case GLSLstd450Atan: res = call_1("air.fast_atan"); break;
          case GLSLstd450Sinh: res = call_1("air.fast_sinh"); break;
          case GLSLstd450Cosh: res = call_1("air.fast_cosh"); break;
          case GLSLstd450Tanh: {
            // air.fast_tanh returns NaN once e^2x overflows (x >~ 44 in f32; found by the differential fuzzer). tanh
            // is +-1 in the type well before |x| = 10, so clamp there (NaN stays NaN: the compares are false).
            if (!req_fp(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            if (!x) break;
            auto *hi = splat_fp(rty, 10.0f), *lo = splat_fp(rty, -10.0f);
            auto *c1 = b.select(b.fcmp(2 /*OGT*/, x, hi, airbc::FMF_Strict), hi, x);
            auto *xc = b.select(b.fcmp(4 /*OLT*/, c1, lo, airbc::FMF_Strict), lo, c1);
            res = per_lane(xc, [&](airbc::Type *st, airbc::Value *sx, unsigned) {
              auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name("air.fast_tanh", st), st, {st}, false, false, false, &intrinsic_cache);
              return b.call(fn_i, {sx}, nullptr, "", kFmfRelaxed);
            });
            break;
          }
          case GLSLstd450Asinh: res = call_1("air.fast_asinh"); break;
          case GLSLstd450Acosh: res = call_1("air.fast_acosh"); break;
          case GLSLstd450Atanh: res = call_1("air.fast_atanh"); break;
          case GLSLstd450Exp: res = call_1("air.fast_exp"); break;
          case GLSLstd450Log: res = call_1("air.fast_log"); break;
          case GLSLstd450Exp2: res = call_1("air.fast_exp2"); break;
          case GLSLstd450Log2: res = call_1("air.fast_log2"); break;
          case GLSLstd450Floor:  res = call_1("air.fast_floor"); break;
          case GLSLstd450Ceil:  res = call_1("air.fast_ceil"); break;
          case GLSLstd450Trunc:  res = call_1("air.fast_trunc"); break;
          case GLSLstd450Atan2: {
            // air.fast_atan2(y, -0) returns -sign(y) pi/2 (found by the differential fuzzer); atan2(y, +-0) is
            // sign(y) pi/2. x + 0.0 without nsz turns -0 into +0 and keeps every other x; the strict flags stop the
            // compiler from folding the add away.
            if (!req_fp(rty, "Result")) break;
            auto *y = opnd_rty(0, "y");
            auto *x = opnd_rty(1, "x");
            if (!y || !x) break;
            auto *xp = b.binop(airbc::FAdd, x, m.constNull(x->type), airbc::FMF_Strict);
            res = per_lane(y, [&](airbc::Type *st, airbc::Value *sy, unsigned l) {
              auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name("air.fast_atan2", st), st, {st, st}, false, false, false, &intrinsic_cache);
              return b.call(fn_i, {sy, lane(xp, l)}, nullptr, "", kFmfRelaxed);
            });
            break;
          }
          case GLSLstd450Pow: res = call_2("air.fast_pow"); break;
          case GLSLstd450FMin:
          case GLSLstd450NMin: res = call_2("air.fmin", airbc::FMF_Strict); break;
          case GLSLstd450FMax:
          case GLSLstd450NMax: res = call_2("air.fmax", airbc::FMF_Strict); break;
          case GLSLstd450SAbs: { // SAbs(x) = x < 0 ? -x : x
            if (!req_int(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            if (!x) break;
            auto *z = m.constNull(x->type);
            res = b.select(b.icmp(40 /*SLT*/, x, z), b.binop(airbc::Sub, z, x), x);
            break;
          }
          case GLSLstd450FSign: { // FSign(x)
            if (!req_fp(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            if (!x) break;
            res = per_lane(x, [&](airbc::Type *st, airbc::Value *sa, unsigned) {
              auto *z = m.constNull(st);
              auto *one = splat_fp(st, 1.0f);
              auto *neg1 = splat_fp(st, -1.0f);
              return b.select(b.fcmp(2 /*OGT*/, sa, z), one, b.select(b.fcmp(4 /*OLT*/, sa, z), neg1, z));
            });
            break;
          }
          case GLSLstd450SSign: { // SSign(x)
            if (!req_int(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            if (!x) break;
            auto *z = m.constNull(rty);
            auto *one = splat_int(b, rty, 1);
            auto *neg1 = splat_int(b, rty, -1);
            res = b.select(b.icmp(38 /*SGT*/, x, z), one, b.select(b.icmp(40 /*SLT*/, x, z), neg1, z));
            break;
          }
          case GLSLstd450Radians:   // Radians(deg) = deg * (pi / 180)
          case GLSLstd450Degrees: { // Degrees(rad) = rad * (180 / pi)
            if (!req_fp(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            if (!x) break;
            res = b.binop(airbc::FMul, x, splat_fp(rty, ext_op == GLSLstd450Radians ? 0.017453292519943295f : 57.29577951308232f), kFmfRelaxed);
            break;
          }
          case GLSLstd450UMin: case GLSLstd450SMin: case GLSLstd450UMax: case GLSLstd450SMax: { // UMin, SMin, UMax, SMax
            if (!need_wc(iv, 7)) return 1;
            if (!req_int(rty, "Result")) break;
            auto *va = opnd_rty(0, "x");
            auto *vb = opnd_rty(1, "y");
            if (!va || !vb) break;
            uint8_t pred = (ext_op == GLSLstd450UMin) ? 36 : (ext_op == GLSLstd450SMin) ? 40 : (ext_op == GLSLstd450UMax) ? 34 : 38;
            res = b.select(b.icmp(pred, va, vb), va, vb);
            break;
          }
          case GLSLstd450UClamp: case GLSLstd450SClamp: { // UClamp, SClamp
            if (!need_wc(iv, 8)) return 1;
            if (!req_int(rty, "Result")) break;
            auto *vx = opnd_rty(0, "x");
            auto *lo = opnd_rty(1, "minVal");
            auto *hi = opnd_rty(2, "maxVal");
            if (!vx || !lo || !hi) break;
            uint8_t lt = (ext_op == GLSLstd450UClamp) ? 36 : 40;
            uint8_t gt = (ext_op == GLSLstd450UClamp) ? 34 : 38;
            auto *c1 = b.select(b.icmp(lt, vx, lo), lo, vx);
            res = b.select(b.icmp(gt, c1, hi), hi, c1);
            break;
          }
          case GLSLstd450Ldexp: { // Ldexp(x, exp)
            if (!need_wc(iv, 7)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *vx = opnd_rty(0, "x");
            auto *vexp = opnd(1, "exp");
            if (!vx || !vexp) break;
            // exp: integer scalar/vector of any width with x's component count. AIR's ldexp takes an i32 exponent:
            // sign-extend narrower widths; clamp 64-bit ones to +-1024 first (beyond that every f16/f32 result is
            // already 0 or inf), so truncation cannot wrap a huge exponent into a small one.
            if (!req_int(vexp->type, "exp", ty_lanes(rty))) break;
            airbc::Value *exp32 = vexp;
            airbc::Type *ee = ty_elem(vexp->type);
            if (ee->n > 32) {
              auto *hi = splat_int(b, vexp->type, 1024), *lo = splat_int(b, vexp->type, -1024);
              auto *c1 = b.select(b.icmp(38 /*SGT*/, vexp, hi), hi, vexp);
              exp32 = b.select(b.icmp(40 /*SLT*/, c1, lo), lo, c1);
            }
            // The exponent's declared signedness decides how it widens: an unsigned 8-bit 128 is +128 (a defined
            // exponent), not -128.
            bool exp_signed = true;
            if (const uint32_t etid = result_type_of(iv.w[6]); types.count(etid)) {
              const SpvType &et = types[etid];
              const uint32_t sid = et.kind == SpvType::Vector ? et.elem_id : etid;
              if (types.count(sid) && types[sid].kind == SpvType::Int) exp_signed = types[sid].is_signed;
            }
            if (!exp_signed && ee->n > 32) {
              // Unsigned 64-bit: the signed clamp above misreads values >= 2^63; anything that large is +inf anyway.
              exp32 = vexp;
              auto *hi = splat_int(b, vexp->type, 1024);
              exp32 = b.select(b.icmp(34 /*UGT*/, vexp, hi), hi, vexp);
            }
            exp32 = resize_int(b, exp32, i32, exp_signed);
            res = per_lane(vx, [&](airbc::Type *st, airbc::Value *sx, unsigned l) {
              auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name("air.fast_ldexp", st), st, {st, i32}, false, false, false, &intrinsic_cache);
              return b.call(fn_i, {sx, lane(exp32, l)}, nullptr, "", kFmfRelaxed);
            });
            break;
          }
          case GLSLstd450PackSnorm4x8: case GLSLstd450PackUnorm4x8: case GLSLstd450PackSnorm2x16: case GLSLstd450PackUnorm2x16: { // PackSnorm4x8, PackUnorm4x8, PackSnorm2x16, PackUnorm2x16
            unsigned exp_n = (ext_op == GLSLstd450PackSnorm4x8 || ext_op == GLSLstd450PackUnorm4x8) ? 4u : 2u;
            if (!req(rty, ElemCat::Int, 1, kW32, kW32, "Result")) break;
            auto *v = opnd(0, "v");
            if (!v || !req(v->type, ElemCat::Fp, exp_n, kW32, kW32, "v")) break;
            const char *nm = (ext_op == GLSLstd450PackSnorm4x8) ? "air.pack.snorm4x8.v4f32"
                           : (ext_op == GLSLstd450PackUnorm4x8) ? "air.pack.unorm4x8.v4f32"
                           : (ext_op == GLSLstd450PackSnorm2x16) ? "air.pack.snorm2x16.v2f32"
                                            : "air.pack.unorm2x16.v2f32";
            auto *fn_i = get_or_declare_intrinsic(m, nm, i32, {v->type}, false, false, false, &intrinsic_cache);
            res = b.call(fn_i, {v});
            break;
          }
          case GLSLstd450PackHalf2x16: { // PackHalf2x16(v2f32) -> i32
            if (!req(rty, ElemCat::Int, 1, kW32, kW32, "Result")) break;
            auto *v = opnd(0, "v");
            if (!v || !req(v->type, ElemCat::Fp, 2, kW32, kW32, "v")) break;
            auto *hv = b.cast(airbc::FPTrunc, v, m.vecTy(m.halfTy(), 2));
            res = b.cast(airbc::BitCast, hv, i32);
            break;
          }
          case GLSLstd450UnpackSnorm2x16: case GLSLstd450UnpackUnorm2x16: case GLSLstd450UnpackSnorm4x8: case GLSLstd450UnpackUnorm4x8: { // UnpackSnorm2x16, UnpackUnorm2x16, UnpackSnorm4x8, UnpackUnorm4x8
            unsigned exp_n = (ext_op == GLSLstd450UnpackSnorm4x8 || ext_op == GLSLstd450UnpackUnorm4x8) ? 4u : 2u;
            if (!req(rty, ElemCat::Fp, exp_n, kW32, kW32, "Result")) break;
            auto *v = opnd(0, "p");
            if (!v || !req(v->type, ElemCat::Int, 1, kW32, kW32, "p")) break;
            const char *nm = (ext_op == GLSLstd450UnpackSnorm2x16) ? "air.unpack.snorm2x16.v2f32"
                           : (ext_op == GLSLstd450UnpackUnorm2x16) ? "air.unpack.unorm2x16.v2f32"
                           : (ext_op == GLSLstd450UnpackSnorm4x8) ? "air.unpack.snorm4x8.v4f32"
                                            : "air.unpack.unorm4x8.v4f32";
            auto *fn_i = get_or_declare_intrinsic(m, nm, rty, {i32}, false, false, false, &intrinsic_cache);
            res = b.call(fn_i, {v});
            break;
          }
          case GLSLstd450UnpackHalf2x16: { // UnpackHalf2x16(i32) -> v2f32
            if (!req(rty, ElemCat::Fp, 2, kW32, kW32, "Result")) break;
            auto *v = opnd(0, "v");
            if (!v || !req(v->type, ElemCat::Int, 1, kW32, kW32, "v")) break;
            auto *hv = b.cast(airbc::BitCast, v, m.vecTy(m.halfTy(), 2));
            res = b.cast(airbc::FPExt, hv, m.vecTy(m.floatTy(), 2));
            break;
          }
          case GLSLstd450Length:   // Length(x)
          case GLSLstd450Distance: { // Distance(p0, p1) = Length(p0 - p1)
            if (!req_fp(rty, "Result", 1)) break;
            auto *x = opnd(0, ext_op == GLSLstd450Length ? "x" : "p0");
            if (!x || !req_fp(x->type, ext_op == GLSLstd450Length ? "x" : "p0")) break;
            if (ty_elem(x->type) != rty) { fail(3, en + " operand component type must match the Result type (malformed SPIR-V)"); break; }
            if (ext_op == GLSLstd450Distance) {
              auto *p1 = opnd(1, "p1");
              if (!p1) break;
              if (p1->type != x->type) { fail(3, en + " p0 and p1 types differ (malformed SPIR-V)"); break; }
              x = b.binop(airbc::FSub, x, p1, kFmfRelaxed);
            }
            if (x->type == rty) {
              auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name("air.fast_fabs", rty), rty, {rty}, false, false, false, &intrinsic_cache);
              res = b.call(fn_i, {x}, nullptr, "", kFmfRelaxed);
            } else {
              auto *d2 = emit_dot_fp(x, x);
              auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name("air.fast_sqrt", rty), rty, {rty}, false, false, false, &intrinsic_cache);
              res = b.call(fn_i, {d2}, nullptr, "", kFmfRelaxed);
            }
            break;
          }
          case GLSLstd450Cross: { // Cross(x, y) on vec3
            if (!need_wc(iv, 7)) return 1;
            if (!req_fp(rty, "Result", 3)) break;
            auto *va = opnd_rty(0, "x");
            auto *vb = opnd_rty(1, "y");
            if (!va || !vb) break;
            auto *ax = lane(va, 0), *ay = lane(va, 1), *az = lane(va, 2);
            auto *bx = lane(vb, 0), *by = lane(vb, 1), *bz = lane(vb, 2);
            auto *cx = b.binop(airbc::FSub, b.binop(airbc::FMul, ay, bz, kFmfRelaxed), b.binop(airbc::FMul, az, by, kFmfRelaxed), kFmfRelaxed);
            auto *cy = b.binop(airbc::FSub, b.binop(airbc::FMul, az, bx, kFmfRelaxed), b.binop(airbc::FMul, ax, bz, kFmfRelaxed), kFmfRelaxed);
            auto *cz = b.binop(airbc::FSub, b.binop(airbc::FMul, ax, by, kFmfRelaxed), b.binop(airbc::FMul, ay, bx, kFmfRelaxed), kFmfRelaxed);
            airbc::Value *vec = m.constUndef(rty);
            vec = b.insertElement(vec, cx, m.constInt(i32, 0));
            vec = b.insertElement(vec, cy, m.constInt(i32, 1));
            vec = b.insertElement(vec, cz, m.constInt(i32, 2));
            res = vec;
            break;
          }
          case GLSLstd450Normalize: { // Normalize(x)
            if (!req_fp(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            if (!x) break;
            airbc::Type *st = ty_elem(rty);
            auto *d2 = emit_dot_fp(x, x);
            auto *fn_i = get_or_declare_intrinsic(m, air_math_intrinsic_name("air.fast_rsqrt", st), st, {st}, false, false, false, &intrinsic_cache);
            auto *inv = b.call(fn_i, {d2}, nullptr, "", kFmfRelaxed);
            res = b.binop(airbc::FMul, x, splat_scalar_like(inv, rty), kFmfRelaxed);
            break;
          }
          case GLSLstd450FaceForward: { // FaceForward(N, I, Nref)
            if (!need_wc(iv, 8)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *vn = opnd_rty(0, "N");
            auto *vi = opnd_rty(1, "I");
            auto *vnref = opnd_rty(2, "Nref");
            if (!vn || !vi || !vnref) break;
            auto *d = emit_dot_fp(vnref, vi);
            auto *cond = b.fcmp(4 /*OLT*/, d, m.constNull(d->type), airbc::FMF_Strict);
            res = b.select(cond, vn, b.fneg(vn, kFmfRelaxed));
            break;
          }
          case GLSLstd450Reflect: { // Reflect(I, N) = I - 2 * dot(N, I) * N
            if (!need_wc(iv, 7)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *vi = opnd_rty(0, "I");
            auto *vn = opnd_rty(1, "N");
            if (!vi || !vn) break;
            airbc::Type *st = ty_elem(rty);
            auto *d = emit_dot_fp(vn, vi);
            auto *two_d = b.binop(airbc::FMul, splat_fp(st, 2.0f), d, kFmfRelaxed);
            res = b.binop(airbc::FSub, vi, b.binop(airbc::FMul, splat_scalar_like(two_d, rty), vn, kFmfRelaxed), kFmfRelaxed);
            break;
          }
          case GLSLstd450Refract: { // Refract(I, N, eta)
            if (!need_wc(iv, 8)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *vi = opnd_rty(0, "I");
            auto *vn = opnd_rty(1, "N");
            auto *eta = opnd(2, "eta");
            if (!vi || !vn || !eta) break;
            // eta: a float scalar whose width is independent of I/N (e.g. f32 eta with f16 vectors): convert it.
            if (!req_fp(eta->type, "eta", 1)) break;
            airbc::Type *st = ty_elem(rty);
            if (eta->type != st) {
              bool narrower = (width_bit(eta->type) > width_bit(st));
              eta = b.cast(narrower ? airbc::FPTrunc : airbc::FPExt, eta, st);
            }
            auto *d = emit_dot_fp(vn, vi);
            auto *one = splat_fp(st, 1.0f);
            auto *eta2 = b.binop(airbc::FMul, eta, eta, kFmfRelaxed);
            auto *d2 = b.binop(airbc::FMul, d, d, kFmfRelaxed);
            auto *k = b.binop(airbc::FSub, one, b.binop(airbc::FMul, eta2, b.binop(airbc::FSub, one, d2, kFmfRelaxed), kFmfRelaxed), kFmfRelaxed);
            std::string sfx = air_type_suffix(st);
            auto *fmx = get_or_declare_intrinsic(m, "air.fmax." + sfx, st, {st, st}, false, false, false, &intrinsic_cache);
            auto *k_safe = b.call(fmx, {k, m.constNull(st)}, nullptr, "", airbc::FMF_Strict);
            auto *fsqrt = get_or_declare_intrinsic(m, air_math_intrinsic_name("air.fast_sqrt", st), st, {st}, false, false, false, &intrinsic_cache);
            auto *sk = b.call(fsqrt, {k_safe}, nullptr, "", kFmfRelaxed);
            auto *scaleN = b.binop(airbc::FAdd, b.binop(airbc::FMul, eta, d, kFmfRelaxed), sk, kFmfRelaxed);
            auto *refr = b.binop(airbc::FSub,
                                 b.binop(airbc::FMul, splat_scalar_like(eta, rty), vi, kFmfRelaxed),
                                 b.binop(airbc::FMul, splat_scalar_like(scaleN, rty), vn, kFmfRelaxed),
                                 kFmfRelaxed);
            auto *cond = b.fcmp(4 /*OLT*/, k, m.constNull(st), airbc::FMF_Strict);
            res = b.select(cond, m.constNull(rty), refr);
            break;
          }
          case GLSLstd450FindILsb: { // FindILsb
            // The spec limits Find* to 32-bit components; 16/64-bit are accepted as an extension (they lower the same
            // way), 8-bit is reported as malformed.
            if (!req(rty, ElemCat::Int, kAnyLanes, kW16 | kW32 | kW64, kW16 | kW32 | kW64, "Result")) break;
            auto *v = opnd_rty(0, "Value");
            if (!v) break;
            auto *fn_i = get_or_declare_intrinsic(m, "air.ctz." + air_type_suffix(v->type), v->type, {v->type, m.intTy(1)}, false, false, false, &intrinsic_cache);
            auto *c = b.call(fn_i, {v, m.constInt(m.intTy(1), 0)});
            auto *isz = b.icmp(32, v, m.constNull(v->type));
            res = b.select(isz, splat_int(b, v->type, -1), c);
            break;
          }
          case GLSLstd450FindSMsb:   // FindSMsb
          case GLSLstd450FindUMsb: { // FindUMsb
            if (!req(rty, ElemCat::Int, kAnyLanes, kW16 | kW32 | kW64, kW16 | kW32 | kW64, "Result")) break;
            auto *v = opnd_rty(0, "Value");
            if (!v) break;
            const unsigned bits = ty_elem(rty)->n;
            auto *neg1 = splat_int(b, v->type, -1);
            airbc::Value *norm = v;
            if (ext_op == GLSLstd450FindSMsb) {  // signed: look at ~v for negative values
              auto *is_neg = b.icmp(40 /*SLT*/, v, m.constNull(v->type));
              norm = b.select(is_neg, b.binop(airbc::Xor, v, neg1), v);
            }
            auto *fn_i = get_or_declare_intrinsic(m, "air.clz." + air_type_suffix(v->type), v->type, {v->type, m.intTy(1)}, false, false, false, &intrinsic_cache);
            auto *clz = b.call(fn_i, {norm, m.constInt(m.intTy(1), 0)});
            auto *msb = b.binop(airbc::Sub, splat_int(b, v->type, static_cast<int64_t>(bits - 1)), clz);
            auto *isz = b.icmp(32, norm, m.constNull(v->type));
            res = b.select(isz, neg1, msb);
            break;
          }
          case GLSLstd450Step: { // Step(edge, x)
            if (!need_wc(iv, 7)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *edge = opnd_rty(0, "edge");
            auto *x = opnd_rty(1, "x");
            if (!edge || !x) break;
            res = b.select(b.fcmp(4 /*OLT*/, x, edge, airbc::FMF_Strict), m.constNull(x->type), splat_fp(x->type, 1.0f));
            break;
          }
          case GLSLstd450SmoothStep: { // SmoothStep(e0, e1, x)
            if (!need_wc(iv, 8)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *e0 = opnd_rty(0, "edge0");
            auto *e1 = opnd_rty(1, "edge1");
            auto *x = opnd_rty(2, "x");
            if (!e0 || !e1 || !x) break;
            res = per_lane(x, [&](airbc::Type *st, airbc::Value *sx, unsigned l) {
              auto *se0 = lane(e0, l);
              auto *se1 = lane(e1, l);
              auto *t = b.binop(airbc::FDiv, b.binop(airbc::FSub, sx, se0, kFmfRelaxed), b.binop(airbc::FSub, se1, se0, kFmfRelaxed), kFmfRelaxed);
              std::string sfx = air_type_suffix(st);
              auto *fmx = get_or_declare_intrinsic(m, "air.fmax." + sfx, st, {st, st}, false, false, false, &intrinsic_cache);
              auto *fmn = get_or_declare_intrinsic(m, "air.fmin." + sfx, st, {st, st}, false, false, false, &intrinsic_cache);
              auto *tc = b.call(fmn, {b.call(fmx, {t, m.constNull(st)}, nullptr, "", airbc::FMF_Strict), splat_fp(st, 1.0f)}, nullptr, "", airbc::FMF_Strict);
              auto *t2 = b.binop(airbc::FMul, tc, tc, kFmfRelaxed);
              auto *three_m_2t = b.binop(airbc::FSub, splat_fp(st, 3.0f), b.binop(airbc::FMul, splat_fp(st, 2.0f), tc, kFmfRelaxed), kFmfRelaxed);
              return b.binop(airbc::FMul, t2, three_m_2t, kFmfRelaxed);
            });
            break;
          }
          case GLSLstd450Fract: { // Fract: x - floor(x)
            auto *fl = call_1("air.fast_floor");
            if (!fl) break;
            res = b.binop(airbc::FSub, get_val(b, iv.w[5]), fl, kFmfRelaxed);
            break;
          }
          case GLSLstd450FClamp:
          case GLSLstd450NClamp: { // FClamp / NClamp(x, lo, hi)
            if (!need_wc(iv, 8)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            auto *lo = opnd_rty(1, "minVal");
            auto *hi = opnd_rty(2, "maxVal");
            if (!x || !lo || !hi) break;
            res = per_lane(x, [&](airbc::Type *st, airbc::Value *sa, unsigned l) {
              std::string sfx = air_type_suffix(st);
              auto *fmx = get_or_declare_intrinsic(m, "air.fmax." + sfx, st, {st, st}, false, false, false, &intrinsic_cache);
              auto *fmn = get_or_declare_intrinsic(m, "air.fmin." + sfx, st, {st, st}, false, false, false, &intrinsic_cache);
              return b.call(fmn, {b.call(fmx, {sa, lane(lo, l)}, nullptr, "", airbc::FMF_Strict), lane(hi, l)}, nullptr, "", airbc::FMF_Strict);
            });
            break;
          }
          case GLSLstd450FMix: { // FMix(x, y, a) = x * (1 - a) + y * a
            // The spec's formula, whose precision Vulkan says the result inherits: x + a * (y - x) overflows on y - x
            // where it does not (mix(-max, max, a), or big half x with a near 1; found by the differential fuzzer).
            if (!need_wc(iv, 8)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *x = opnd_rty(0, "x");
            auto *y = opnd_rty(1, "y");
            auto *a = opnd_rty(2, "a");
            if (!x || !y || !a) break;
            auto *one_m_a = b.binop(airbc::FSub, splat_fp(rty, 1.0f), a, kFmfRelaxed);
            res = b.binop(airbc::FAdd, b.binop(airbc::FMul, x, one_m_a, kFmfRelaxed), b.binop(airbc::FMul, y, a, kFmfRelaxed), kFmfRelaxed);
            break;
          }
          case GLSLstd450Fma: { // Fma(a, b, c)
            if (!need_wc(iv, 8)) return 1;
            if (!req_fp(rty, "Result")) break;
            auto *va = opnd_rty(0, "a");
            auto *vb = opnd_rty(1, "b");
            auto *vc = opnd_rty(2, "c");
            if (!va || !vb || !vc) break;
            res = per_lane(va, [&](airbc::Type *st, airbc::Value *sa, unsigned l) {
              auto *fn_i = get_or_declare_intrinsic(m, "air.fma." + air_type_suffix(st), st, {st, st, st}, false, false, false, &intrinsic_cache);
              return b.call(fn_i, {sa, lane(vb, l), lane(vc, l)}, nullptr, "", kFmfRelaxed);
            });
            break;
          }
          default:
            if (glsl_std_450_operand_count(ext_op) < 0) {
              set_err(err_buf, err_cap, "undefined GLSL.std.450 opcode " + std::to_string(ext_op) + " (malformed SPIR-V)");
              return 3;
            }
            set_err(err_buf, err_cap, "unsupported GLSL.std.450 opcode " + std::to_string(ext_op) + " (" + glsl_std_450_name(ext_op) + ")");
            return 2;
        }
        if (!res) {
          if (!ext_rc) fail(3, en + " invalid operand or result type (malformed SPIR-V)");
          return ext_rc;
        }
        values[iv.w[2]] = res;
        break;
      }
      case OpBranch: {
        if (!need_wc(iv, 2)) return 1;
        if (auto lgit = loop_guard_at_bb.find(cur_spv_bb_id);
            lgit != loop_guard_at_bb.end() && lgit->second.loc == LoopGuardLoc::HeaderUncond) {
          airbc::Value *lg_ok = emit_loop_guard(lgit->second);
          auto *cont_bb = m.addBlock(cur_fn, "lg_uncond_cont");
          auto *mbb = kk9_target(lgit->second.merge_bb);
          if (!mbb) { set_err(err_buf, err_cap, "loop guard missing merge block"); return 3; }
          b.condBr(lg_ok, cont_bb, mbb);
          cur_bb = cont_bb;
          if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
          b.setInsertBlock(cont_bb);
        }
        auto *tbb = kk9_target(iv.w[1]);
        if (!tbb) { set_err(err_buf, err_cap, "OpBranch missing target block"); return 3; }
        b.br(tbb);
        break;
      }
      case OpBranchConditional: {
        if (!need_wc(iv, 4)) return 1;
        auto *cond = get_val(b, iv.w[1]);
        if (!cond) { set_err(err_buf, err_cap, "OpBranchConditional missing operand"); return 3; }
        if (auto lgit = loop_guard_at_bb.find(cur_spv_bb_id); lgit != loop_guard_at_bb.end()) {
          airbc::Value *lg_ok = emit_loop_guard(lgit->second);
          if (lgit->second.loc == LoopGuardLoc::HeaderUncond) {
            auto *cont_bb = m.addBlock(cur_fn, "lg_uncond_cont");
            auto *mbb = kk9_target(lgit->second.merge_bb);
            if (!mbb) { set_err(err_buf, err_cap, "loop guard missing merge block"); return 3; }
            b.condBr(lg_ok, cont_bb, mbb);
            cur_bb = cont_bb;
            if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
            b.setInsertBlock(cont_bb);
          } else {
            if (iv.w[3] == lgit->second.merge_bb) {
              cond = b.binop(airbc::And, cond, lg_ok);
            } else if (iv.w[2] == lgit->second.merge_bb) {
              cond = b.binop(airbc::Or, cond, b.binop(airbc::Xor, lg_ok, m.constInt(i1, 1)));
            }
          }
        }
        auto *tbb = kk9_target(iv.w[2]), *fbb = kk9_target(iv.w[3]);
        if (!tbb || !fbb) { set_err(err_buf, err_cap, "OpBranchConditional missing block"); return 3; }
        b.condBr(cond, tbb, fbb);
        break;
      }
      case OpSwitch: {
        if (!need_wc(iv, 3)) return 1;
        auto *sel = get_val(b, iv.w[1]);
        if (!sel) { set_err(err_buf, err_cap, "OpSwitch missing selector"); return 3; }
        if (auto lgit = loop_guard_at_bb.find(cur_spv_bb_id);
            lgit != loop_guard_at_bb.end() && lgit->second.loc == LoopGuardLoc::HeaderUncond) {
          airbc::Value *lg_ok = emit_loop_guard(lgit->second);
          auto *cont_bb = m.addBlock(cur_fn, "lg_uncond_cont");
          auto *mbb = kk9_target(lgit->second.merge_bb);
          if (!mbb) { set_err(err_buf, err_cap, "loop guard missing merge block"); return 3; }
          b.condBr(lg_ok, cont_bb, mbb);
          cur_bb = cont_bb;
          if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
          b.setInsertBlock(cont_bb);
        }
        auto *def_bb = kk9_target(iv.w[2]);
        if (!def_bb) { set_err(err_buf, err_cap, "OpSwitch missing default"); return 3; }
        auto *sw = b.switch_(sel, def_bb);
        uint16_t step = (sel->type->kind == airbc::Type::Int && sel->type->n == 64) ? 3 : 2;
        for (uint16_t j = 3; j + step - 1 < iv.wc; j += step) {
          uint64_t lit = (step == 3) ? (static_cast<uint64_t>(iv.w[j]) | (static_cast<uint64_t>(iv.w[j + 1]) << 32)) : iv.w[j];
          auto *cbb = kk9_target(iv.w[j + step - 1]);
          if (!cbb) { set_err(err_buf, err_cap, "OpSwitch missing case block"); return 3; }
          b.addCase(sw, m.constInt(sel->type, static_cast<int64_t>(lit)), cbb);
        }
        break;
      }
      case OpReturn:
        if (depth > 0 && ret_cont_bb) {
          b.br(ret_cont_bb);
        } else if (side.emit_geometry_capture) {
          // Initialize words[0..144] to default (0x3f800000 at k==3, k==4, and k>=19 && k%4==3; else 0)
          auto *pre_init_bb = cur_bb;
          auto *init_hdr = m.addBlock(cur_fn, "gs_init_hdr");
          auto *init_body = m.addBlock(cur_fn, "gs_init_body");
          auto *init_done = m.addBlock(cur_fn, "gs_init_done");
          b.br(init_hdr);
          b.setInsertBlock(init_hdr);
          auto *k_init = b.phi(i32, {});
          k_init->ops.push_back(m.constInt(i32, 0));
          k_init->bbs.push_back(pre_init_bb);
          b.condBr(b.icmp(36 /*ULT*/, k_init, m.constInt(i32, 144)), init_body, init_done);

          b.setInsertBlock(init_body);
          auto *is_k3 = b.icmp(32 /*EQ*/, k_init, m.constInt(i32, 3));
          auto *is_k4 = b.icmp(32 /*EQ*/, k_init, m.constInt(i32, 4));
          auto *ge19 = b.icmp(35 /*UGE*/, k_init, m.constInt(i32, 19));
          auto *mod4_3 = b.icmp(32 /*EQ*/, b.binop(airbc::And, k_init, m.constInt(i32, 3)), m.constInt(i32, 3));
          auto *is_one = b.binop(airbc::Or, b.binop(airbc::Or, is_k3, is_k4), b.binop(airbc::And, ge19, mod4_3));
          auto *def_w = b.select(is_one, m.constInt(i32, 0x3f800000u), m.constInt(i32, 0));
          auto *k64_init = b.cast(airbc::ZExt, k_init, m.intTy(64));
          b.store(def_w, b.gep(m.arrayTy(i32, 144), gs_words_alloca, {m.constInt(i32, 0), k64_init}, true), 4);
          auto *k_init_next = b.binop(airbc::Add, k_init, m.constInt(i32, 1));
          k_init->ops.push_back(k_init_next);
          k_init->bbs.push_back(init_body);
          b.br(init_hdr);

          b.setInsertBlock(init_done);
          for (const auto &gm : gs_out_maps) {
            const auto &fo = flat_outputs[gm.fo_idx];
            auto *ov_al = out_allocas[fo.ov->id];
            auto *fty = types[fo.type_id].air_ty;
            airbc::Value *lv = nullptr;
            if (fo.member_idx >= 0) {
              const auto &st = types[fo.ov->pointee_type_id];
              uint32_t air_mi = !st.member_air_idx.empty() ? st.member_air_idx[fo.member_idx] : static_cast<uint32_t>(fo.member_idx);
              auto *gep = b.gep(st.air_ty, ov_al, {m.constInt(i32, 0), m.constInt(i32, air_mi)}, true);
              lv = b.load(fty, gep, air_natural_align(fty));
            } else {
              lv = b.load(fty, ov_al, 16);
            }
            for (uint32_t c = 0; c < gm.count; ++c) {
              airbc::Value *comp = nullptr;
              if (gm.is_array) {
                comp = b.extractValue(lv, {c});
              } else if (lv->type->kind == airbc::Type::Vector) {
                comp = b.extractElement(lv, m.constInt(i32, c));
              } else {
                comp = lv;
              }
              airbc::Value *word = (comp->type == i32) ? comp : b.cast(airbc::BitCast, comp, i32);
              b.store(word, b.gep(m.arrayTy(i32, 144), gs_words_alloca, {m.constInt(i32, 0), m.constInt(i32, gm.word_base + c)}, true), 4);
            }
          }

          auto *scat_hdr = m.addBlock(cur_fn, "gs_scat_hdr");
          auto *scat_body = m.addBlock(cur_fn, "gs_scat_body");
          auto *scat_wr = m.addBlock(cur_fn, "gs_scat_wr");
          auto *scat_cont = m.addBlock(cur_fn, "gs_scat_cont");
          auto *scat_done = m.addBlock(cur_fn, "gs_scat_done");
          b.br(scat_hdr);
          b.setInsertBlock(scat_hdr);
          auto *k_scat = b.phi(i32, {});
          k_scat->ops.push_back(m.constInt(i32, 0));
          k_scat->bbs.push_back(init_done);
          b.condBr(b.icmp(36 /*ULT*/, k_scat, m.constInt(i32, 144)), scat_body, scat_done);

          b.setInsertBlock(scat_body);
          auto *k64_scat = b.cast(airbc::ZExt, k_scat, m.intTy(64));
          auto *dm_gs_ptr = cur_fn->args[gs_arg_idx];
          auto *s16 = b.load(m.intTy(16), b.gep(dm_gs_ty, dm_gs_ptr, {m.constInt(i32, 0), m.constInt(i32, 3), k64_scat}, true), 2);
          b.condBr(b.icmp(39 /*SGE*/, s16, m.constInt(m.intTy(16), 0)), scat_wr, scat_cont);

          b.setInsertBlock(scat_wr);
          auto *w_val = b.load(i32, b.gep(m.arrayTy(i32, 144), gs_words_alloca, {m.constInt(i32, 0), k64_scat}, true), 4);
          auto *s64 = b.cast(airbc::ZExt, s16, m.intTy(64));
          b.store(w_val, b.gep(i32, gs_dm_p, {s64}, true), 4);
          b.br(scat_cont);

          b.setInsertBlock(scat_cont);
          auto *k_scat_next = b.binop(airbc::Add, k_scat, m.constInt(i32, 1));
          k_scat->ops.push_back(k_scat_next);
          k_scat->bbs.push_back(scat_cont);
          b.br(scat_hdr);

          b.setInsertBlock(scat_done);
          b.retVoid();
        } else if (exec_model == EM_GLCompute || side.emit_vs_discard || (flat_outputs.empty() && extra_pad_locs.empty())) {
          b.retVoid();
        } else {
          auto load_flat_out = [&](const FlatOutput &fo) -> airbc::Value * {
            if (!fo.ov) return nullptr;
            auto *ov_al = out_allocas[fo.ov->id];
            auto *fty = types[fo.type_id].air_ty;
            airbc::Value *lv = nullptr;
            if (fo.member_idx >= 0) {
              const auto &st = types[fo.ov->pointee_type_id];
              uint32_t air_mi = !st.member_air_idx.empty() ? st.member_air_idx[fo.member_idx] : static_cast<uint32_t>(fo.member_idx);
              auto *gep = b.gep(st.air_ty, ov_al, {m.constInt(i32, 0), m.constInt(i32, air_mi)}, true);
              lv = b.load(fty, gep, air_natural_align(fty));
            } else if (fo.builtin == BI_SampleMask) {
              auto *gep = b.gep(fty, ov_al, {m.constInt(i32, 0), m.constInt(i32, 0)}, true);
              lv = b.load(i32, gep, 4);
            } else {
              lv = b.load(fty, ov_al, 16);
            }
            if (gl_depth_rewrite && exec_model == EM_Vertex && fo.builtin == BI_Position) {
              auto *z = b.extractElement(lv, m.constInt(i32, 2));
              auto *w_comp = b.extractElement(lv, m.constInt(i32, 3));
              auto *half = m.constFloat(0.5f);
              auto *nz = b.binop(airbc::FAdd, b.binop(airbc::FMul, z, half, kFmfRelaxed), b.binop(airbc::FMul, w_comp, half, kFmfRelaxed), kFmfRelaxed);
              lv = b.insertElement(lv, nz, m.constInt(i32, 2));
            }
            if (side.flip_vert_y && exec_model == EM_Vertex && fo.builtin == BI_Position) {
              auto *y = b.extractElement(lv, m.constInt(i32, 1));
              auto *ny = b.binop(airbc::FSub, m.constFloat(-0.0f), y, kFmfRelaxed);
              lv = b.insertElement(lv, ny, m.constInt(i32, 1));
            }
            return lv;
          };

          // Load all flat outputs
          std::vector<airbc::Value *> out_vals;
          out_vals.reserve(flat_outputs.size());
          for (const auto &fo : flat_outputs) out_vals.push_back(load_flat_out(fo));
          if (synth_layer_src_fo >= 0) {
            airbc::Value *src_v = out_vals[static_cast<size_t>(synth_layer_src_fo)];
            airbc::Value *comp = (src_v->type->kind == airbc::Type::Vector)
                                     ? b.extractElement(src_v, m.constInt(i32, side.layer_from_comp))
                                     : src_v;
            out_vals.back() = (comp->type == i32) ? comp : b.cast(airbc::BitCast, comp, i32);
          }

          // Apply blend_zero (dm_blend0: dm_bz + dm_rop) on fragment float4 color outputs when active
          if (blend_zero_active) {
            auto *f32 = m.floatTy();
            auto *f4 = m.vecTy(f32, 4);
            auto *u4 = m.vecTy(i32, 4);
            auto *i1 = m.intTy(1);
            auto *orig_bb = cur_bb;
            auto *bz_run = m.addBlock(cur_fn);
            auto *bz_done = m.addBlock(cur_fn);
            auto *fn_isdef = get_or_declare_intrinsic(
                m, "air.is_function_constant_defined", i1, {m.ptrTy(m.intTy(8), 2)}, false, false, false, &intrinsic_cache);
            auto *blend_ptr = cur_fn->args[blend_arg_idx];
            // templates.rs dm_blend0: the pipeline's own word when the host set it and it is not the « dynamic » one (bit
            // 31), else the one of the buffer. Set to 0, all that follows goes when the pipeline is made.
            auto blend_word = [&](airbc::GlobalVariable *fc, int member) -> airbc::Value * {
              auto *is_def = b.call(fn_isdef, {m.constCast(airbc::BitCast, fc, m.ptrTy(m.intTy(8), 2))});
              auto *own = b.load(i32, fc, 4);
              auto *use_own = b.binop(airbc::And, is_def, b.icmp(39 /*SGE*/, own, m.constInt(i32, 0)));
              auto *dyn = b.load(i32, b.gep(dm_blend_ty, blend_ptr, {m.constInt(i32, 0), m.constInt(i32, member)}, true), 4);
              return b.select(use_own, own, dyn);
            };
            auto *m_word = blend_word(fc_blend_zero, 0);
            auto *r_word = blend_word(fc_blend_round, 1);
            auto *any_nz = b.icmp(33 /*NE*/, b.binop(airbc::Or, m_word, r_word), m.constInt(i32, 0));
            b.condBr(any_nz, bz_run, bz_done);

            b.setInsertBlock(bz_run);
            auto *fn_rint = get_or_declare_intrinsic(m, "air.rint.f32", f32, {f32}, false, false, false, &intrinsic_cache);
            auto splat_u4 = [&](uint32_t v) -> airbc::Value * {
              auto *c = m.constInt(i32, static_cast<int64_t>(v));
              return m.constAggregate(u4, {c, c, c, c});
            };
            auto splat_f4 = [&](float v) -> airbc::Value * {
              auto *c = m.constFloat(v);
              return m.constAggregate(f4, {c, c, c, c});
            };
            std::vector<airbc::Value *> fixed_vals = out_vals;
            for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
              const auto &fo = flat_outputs[oi];
              const auto &ft = types[fo.type_id];
              if (fo.builtin >= 0 || ft.kind != SpvType::Vector || ft.count != 4 ||
                  !types.count(ft.elem_id) || types[ft.elem_id].kind != SpvType::Float || types[ft.elem_id].width != 32) {
                continue;
              }
              uint32_t loc = static_cast<uint32_t>(std::max(0, fo.location));
              airbc::Value *cval = out_vals[oi];

              // dm_bz(cval, (m_word >> (2 * loc)) & 3)
              auto *mz = b.binop(airbc::And, (loc == 0 ? m_word : b.binop(airbc::LShr, m_word, m.constInt(i32, 2 * loc))), m.constInt(i32, 3));
              auto *cw = b.extractElement(cval, m.constInt(i32, 3));
              auto *cond1 = b.binop(airbc::And, b.icmp(32 /*EQ*/, mz, m.constInt(i32, 1)), b.fcmp(1 /*OEQ*/, cw, m.constFloat(0.0f)));
              auto *cond2 = b.binop(airbc::And, b.icmp(32 /*EQ*/, mz, m.constInt(i32, 2)), b.fcmp(1 /*OEQ*/, cw, m.constFloat(1.0f)));
              auto *do_bz = b.binop(airbc::Or, cond1, cond2);
              auto *cbits = b.cast(airbc::BitCast, cval, u4);
              auto *exp_mask = splat_u4(0x7f800000u);
              auto *is_nf = b.icmp(32 /*EQ*/, b.binop(airbc::And, cbits, exp_mask), exp_mask);
              auto *bz_all = b.select(is_nf, splat_f4(0.0f), cval);
              auto *bz_xyz = b.insertElement(bz_all, cw, m.constInt(i32, 3));
              cval = b.select(do_bz, bz_xyz, cval);

              // dm_rop(cval, (r_word >> (3 * loc)) & 7)
              auto *mr = b.binop(airbc::And, (loc == 0 ? r_word : b.binop(airbc::LShr, r_word, m.constInt(i32, 3 * loc))), m.constInt(i32, 7));
              // Path r == 4: half float truncation toward zero (templates.rs:42-47)
              auto *u = b.cast(airbc::BitCast, cval, u4);
              auto *e = b.binop(airbc::And, b.binop(airbc::LShr, u, splat_u4(23)), splat_u4(0xff));
              auto *sg = b.binop(airbc::And, u, splat_u4(0x80000000u));
              auto *e_lo = b.select(b.icmp(36 /*ULT*/, e, splat_u4(103)), splat_u4(103), e);
              auto *e_cl = b.select(b.icmp(34 /*UGT*/, e_lo, splat_u4(113)), splat_u4(113), e_lo);
              auto *sh = b.binop(airbc::Sub, splat_u4(126), e_cl);
              auto *trunc_mask = b.binop(airbc::Xor, b.binop(airbc::Sub, b.binop(airbc::Shl, splat_u4(1), sh), splat_u4(1)), splat_u4(0xffffffffu));
              auto *t_h = b.binop(airbc::And, u, trunc_mask);
              t_h = b.select(b.icmp(36 /*ULT*/, e, splat_u4(103)), sg, t_h);
              t_h = b.select(b.icmp(34 /*UGT*/, e, splat_u4(142)), b.binop(airbc::Or, sg, splat_u4(0x477fe000u)), t_h);
              t_h = b.select(b.icmp(32 /*EQ*/, e, splat_u4(255)), u, t_h);
              auto *rop4 = b.cast(airbc::BitCast, t_h, f4);

              // Path r in {1,2,3}: unorm rounding via precise NaN->0 clamp + air.rint.f32
              auto *s10 = m.constAggregate(f4, {m.constFloat(1023.0f), m.constFloat(1023.0f), m.constFloat(1023.0f), m.constFloat(3.0f)});
              auto *s2 = b.select(b.icmp(32 /*EQ*/, mr, m.constInt(i32, 2)), splat_f4(65535.0f), s10);
              auto *scale = b.select(b.icmp(32 /*EQ*/, mr, m.constInt(i32, 1)), splat_f4(255.0f), s2);
              // precise::clamp(cval, 0, 1): NaN -> 0
              auto *is_nan = emit_fp_classify_bits(b, cval, /*check_inf=*/false);
              auto *v_nonan = b.select(is_nan, splat_f4(0.0f), cval);
              auto *v_ge0 = b.select(b.fcmp(4 /*OLT*/, v_nonan, splat_f4(0.0f)), splat_f4(0.0f), v_nonan);
              auto *v_cl = b.select(b.fcmp(2 /*OGT*/, v_ge0, splat_f4(1.0f)), splat_f4(1.0f), v_ge0);
              auto *scaled = b.binop(airbc::FMul, v_cl, scale);
              airbc::Value *rounded = m.constUndef(f4);
              for (unsigned l = 0; l < 4; ++l) {
                auto *el = b.extractElement(scaled, m.constInt(i32, l));
                rounded = b.insertElement(rounded, b.call(fn_rint, {el}), m.constInt(i32, l));
              }
              auto *rop_unorm = b.binop(airbc::FDiv, rounded, scale, kFmfRelaxed);  // as the .metal: times 1 / scale
              auto *rop_nz = b.select(b.icmp(32 /*EQ*/, mr, m.constInt(i32, 4)), rop4, rop_unorm);
              fixed_vals[oi] = b.select(b.icmp(32 /*EQ*/, mr, m.constInt(i32, 0)), cval, rop_nz);
            }
            b.br(bz_done);

            cur_bb = bz_done;
            if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
            b.setInsertBlock(bz_done);
            for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
              if (fixed_vals[oi] == out_vals[oi]) continue;
              auto *phi = b.phi(out_vals[oi]->type, {});
              phi->ops.push_back(out_vals[oi]); phi->bbs.push_back(orig_bb);
              phi->ops.push_back(fixed_vals[oi]); phi->bbs.push_back(bz_run);
              out_vals[oi] = phi;
            }
          }

          // SideMode::Alpha or SideMode::Typed (u_alpha): alpha test on color 0
          if (side.mode == SideMode::Alpha || (side.mode == SideMode::Typed && side.u_alpha)) {
            size_t c0_fo_idx = SIZE_MAX;
            int c0_kind = 0;
            for (const auto &co : color_outs) {
              if (co.color == 0 && co.width == 4) { c0_fo_idx = co.fo_idx; c0_kind = co.kind; break; }
            }
            if (c0_fo_idx != SIZE_MAX) {
              auto *f32 = m.floatTy();
              auto *i1 = m.intTy(1);
              airbc::BasicBlock *alpha_done_bb = nullptr;
              if (fc_dm_at) {
                auto *at_on = b.icmp(33 /*NE*/, b.load(m.intTy(8), fc_dm_at, 1), m.constInt(m.intTy(8), 0));
                auto *alpha_bb = m.addBlock(cur_fn);
                alpha_done_bb = m.addBlock(cur_fn);
                b.condBr(at_on, alpha_bb, alpha_done_bb);
                b.setInsertBlock(alpha_bb);
              }
              airbc::Value *a_val = b.extractElement(out_vals[c0_fo_idx], m.constInt(i32, 3));
              if (c0_kind != 0) a_val = b.cast(airbc::BitCast, a_val, f32);
              auto *aptr = cur_fn->args[alpha_arg_idx];
              auto *func_v = b.load(i32, b.gep(dm_alpha_ty, aptr, {m.constInt(i32, 0), m.constInt(i32, 0)}, true), 4);
              auto *ref_v = b.load(f32, b.gep(dm_alpha_ty, aptr, {m.constInt(i32, 0), m.constInt(i32, 1)}, true), 4);
              airbc::Value *pass = m.constInt(i1, 1);
              pass = b.select(b.icmp(32 /*EQ*/, func_v, m.constInt(i32, 1)), m.constInt(i1, 0), pass);
              pass = b.select(b.icmp(32 /*EQ*/, func_v, m.constInt(i32, 2)), b.fcmp(4 /*OLT*/, a_val, ref_v), pass);
              pass = b.select(b.icmp(32 /*EQ*/, func_v, m.constInt(i32, 3)), b.fcmp(1 /*OEQ*/, a_val, ref_v), pass);
              pass = b.select(b.icmp(32 /*EQ*/, func_v, m.constInt(i32, 4)), b.fcmp(5 /*OLE*/, a_val, ref_v), pass);
              pass = b.select(b.icmp(32 /*EQ*/, func_v, m.constInt(i32, 5)), b.fcmp(2 /*OGT*/, a_val, ref_v), pass);
              pass = b.select(b.icmp(32 /*EQ*/, func_v, m.constInt(i32, 6)), b.fcmp(14 /*UNE*/, a_val, ref_v), pass);
              pass = b.select(b.icmp(32 /*EQ*/, func_v, m.constInt(i32, 7)), b.fcmp(3 /*OGE*/, a_val, ref_v), pass);
              auto *disc_bb = m.addBlock(cur_fn);
              auto *pass_bb = alpha_done_bb ? alpha_done_bb : m.addBlock(cur_fn);
              b.condBr(pass, pass_bb, disc_bb);
              b.setInsertBlock(disc_bb);
              if (late_alloca) {
                b.store(m.constInt(m.intTy(8), 1), late_alloca, 1);
              } else {
                // the call returns, as OpDemoteToHelperInvocation's of the same declaration: with `unreachable` after it LLVM
                // would take the test for always passed
                auto *disc_fn = get_or_declare_intrinsic(m, "air.discard_fragment", m.voidTy(), {}, /*is_noreturn=*/false, false,
                                                         /*is_side_effect_willreturn=*/true, &intrinsic_cache);
                b.call(disc_fn, {});
              }
              b.br(pass_bb);
              cur_bb = pass_bb;
              if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
              b.setInsertBlock(pass_bb);
            }
          }

          // the entry's return: `if (dm_late) { discard_fragment(); return out; } return out;` with discard_late
          auto ret_out = [&](airbc::Value *rv) {
            if (late_alloca) {
              auto *on = b.icmp(33 /*NE*/, b.load(m.intTy(8), late_alloca, 1), m.constInt(m.intTy(8), 0));
              auto *late_bb = m.addBlock(cur_fn);
              auto *live_bb = m.addBlock(cur_fn);
              b.condBr(on, late_bb, live_bb);
              b.setInsertBlock(late_bb);
              auto *disc_fn = get_or_declare_intrinsic(m, "air.discard_fragment", m.voidTy(), {}, /*is_noreturn=*/false, false,
                                                       /*is_side_effect_willreturn=*/true, &intrinsic_cache);
              b.call(disc_fn, {});
              b.ret(rv);
              cur_bb = live_bb;
              if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
              b.setInsertBlock(live_bb);
            }
            b.ret(rv);
          };
          auto pad_to_4 = [&](airbc::Value *v, airbc::Type *elem_ty, airbc::Constant *zero_elem) -> airbc::Value * {
            if (v->type->kind == airbc::Type::Vector && v->type->n == 4) return v;
            auto *v4 = m.vecTy(elem_ty, 4);
            airbc::Value *r = m.constAggregate(v4, {zero_elem, zero_elem, zero_elem, zero_elem});
            if (v->type->kind != airbc::Type::Vector) return b.insertElement(r, v, m.constInt(i32, 0));
            for (unsigned l = 0; l < v->type->n; ++l) {
              r = b.insertElement(r, b.extractElement(v, m.constInt(i32, l)), m.constInt(i32, l));
            }
            return r;
          };
          auto unpad_from_4 = [&](airbc::Value *v4, airbc::Type *dst_ty) -> airbc::Value * {
            if (dst_ty->kind != airbc::Type::Vector) return b.extractElement(v4, m.constInt(i32, 0));
            if (dst_ty->n == 4) return v4;
            std::vector<airbc::Constant *> mask;
            for (unsigned l = 0; l < dst_ty->n; ++l) mask.push_back(m.constInt(i32, l));
            return b.shuffleVector(v4, v4, m.constAggregate(m.vecTy(i32, dst_ty->n), std::move(mask)));
          };
          auto emit_dm_logic = [&](airbc::Value *s_u4, airbc::Value *d_u4, airbc::Value *lop_ptr, uint32_t col_idx) -> airbc::Value * {
            auto *u4 = m.vecTy(i32, 4);
            auto splat_u4 = [&](uint32_t val) {
              auto *c = m.constInt(i32, static_cast<int64_t>(val));
              return m.constAggregate(u4, {c, c, c, c});
            };
            auto *all1 = splat_u4(0xffffffffu);
            auto *op = b.load(i32, b.gep(dm_logic_ty, lop_ptr, {m.constInt(i32, 0), m.constInt(i32, 0)}, true), 4);
            auto *mask = b.load(u4, b.gep(dm_logic_ty, lop_ptr, {m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(i32, col_idx)}, true), 16);
            auto *ns = b.binop(airbc::Xor, s_u4, all1);
            auto *nd = b.binop(airbc::Xor, d_u4, all1);
            airbc::Value *r = s_u4;
            r = b.select(b.icmp(32, op, m.constInt(i32, 0)), m.constNull(u4), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 1)), b.binop(airbc::And, s_u4, d_u4), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 2)), b.binop(airbc::And, s_u4, nd), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 4)), b.binop(airbc::And, ns, d_u4), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 5)), d_u4, r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 6)), b.binop(airbc::Xor, s_u4, d_u4), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 7)), b.binop(airbc::Or, s_u4, d_u4), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 8)), b.binop(airbc::Xor, b.binop(airbc::Or, s_u4, d_u4), all1), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 9)), b.binop(airbc::Xor, b.binop(airbc::Xor, s_u4, d_u4), all1), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 10)), nd, r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 11)), b.binop(airbc::Or, s_u4, nd), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 12)), ns, r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 13)), b.binop(airbc::Or, ns, d_u4), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 14)), b.binop(airbc::Xor, b.binop(airbc::And, s_u4, d_u4), all1), r);
            r = b.select(b.icmp(32, op, m.constInt(i32, 15)), all1, r);
            return b.binop(airbc::And, r, mask);
          };
          auto emit_dm_logic_norm = [&](airbc::Value *s_f4, airbc::Value *d_f4, airbc::Value *lop_ptr, uint32_t col_idx) -> airbc::Value * {
            auto *f32 = m.floatTy();
            auto *f4 = m.vecTy(f32, 4);
            auto *u4 = m.vecTy(i32, 4);
            auto *mask = b.load(u4, b.gep(dm_logic_ty, lop_ptr, {m.constInt(i32, 0), m.constInt(i32, 2), m.constInt(i32, col_idx)}, true), 16);
            auto *m_or = b.binop(airbc::Or,
                b.binop(airbc::Or, b.extractElement(mask, m.constInt(i32, 0)), b.extractElement(mask, m.constInt(i32, 1))),
                b.binop(airbc::Or, b.extractElement(mask, m.constInt(i32, 2)), b.extractElement(mask, m.constInt(i32, 3))));
            auto *all_zero = b.icmp(32 /*EQ*/, m_or, m.constInt(i32, 0));
            auto *pre_z_bb = cur_bb;
            auto *nz_bb = m.addBlock(cur_fn);
            auto *done_z_bb = m.addBlock(cur_fn);
            b.condBr(all_zero, done_z_bb, nz_bb);
            b.setInsertBlock(nz_bb);
            auto *scale = b.cast(airbc::UIToFP, mask, f4);
            auto *fn_floor = get_or_declare_intrinsic(m, "air.floor.f32", f32, {f32}, false, false, false, &intrinsic_cache);
            auto *f0 = m.constAggregate(f4, {m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(0.0f)});
            auto *f1 = m.constAggregate(f4, {m.constFloat(1.0f), m.constFloat(1.0f), m.constFloat(1.0f), m.constFloat(1.0f)});
            auto *fhalf = m.constAggregate(f4, {m.constFloat(0.5f), m.constFloat(0.5f), m.constFloat(0.5f), m.constFloat(0.5f)});
            auto quant = [&](airbc::Value *v) -> airbc::Value * {
              auto *v_nonan = b.select(emit_fp_classify_bits(b, v, /*check_inf=*/false), f0, v);
              auto *v_ge0 = b.select(b.fcmp(4 /*OLT*/, v_nonan, f0), f0, v_nonan);
              auto *v_sat = b.select(b.fcmp(2 /*OGT*/, v_ge0, f1), f1, v_ge0);
              auto *sc = b.binop(airbc::FAdd, b.binop(airbc::FMul, v_sat, scale, kFmfRelaxed), fhalf, kFmfRelaxed);
              airbc::Value *fl = m.constUndef(f4);
              for (unsigned l = 0; l < 4; ++l) {
                fl = b.insertElement(fl, b.call(fn_floor, {b.extractElement(sc, m.constInt(i32, l))}), m.constInt(i32, l));
              }
              return b.cast(airbc::FPToUI, fl, u4);
            };
            auto *comb = emit_dm_logic(quant(s_f4), quant(d_f4), lop_ptr, col_idx);
            auto *safe_scale = b.select(b.icmp(32 /*EQ*/, mask, m.constNull(u4)), f1, scale);
            auto *res = b.binop(airbc::FDiv, b.cast(airbc::UIToFP, comb, f4), safe_scale, kFmfRelaxed);
            b.br(done_z_bb);
            cur_bb = done_z_bb;
            if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
            b.setInsertBlock(done_z_bb);
            auto *phi = b.phi(f4, {});
            phi->ops.push_back(s_f4); phi->bbs.push_back(pre_z_bb);
            phi->ops.push_back(res);  phi->bbs.push_back(nz_bb);
            return phi;
          };

          if (side.mode == SideMode::Logic) {
            auto *lop_ptr = cur_fn->args[logic_arg_idx];
            for (const auto &co : color_outs) {
              const auto &tf = typed_fcs[color_to_typed_idx[co.color]];
              auto *on = b.icmp(33 /*NE*/, b.load(m.intTy(8), tf.fc_lfb, 1), m.constInt(m.intTy(8), 0));
              auto *ov = out_vals[co.fo_idx];
              auto *pre_bb = cur_bb;
              auto *do_bb = m.addBlock(cur_fn);
              auto *done_bb = m.addBlock(cur_fn);
              b.condBr(on, do_bb, done_bb);
              cur_bb = do_bb;
              b.setInsertBlock(do_bb);
              airbc::Value *comb = nullptr;
              if (co.kind == 1) {
                auto *fb = cur_fn->args[tf.fb_u_arg_idx];
                comb = unpad_from_4(emit_dm_logic(pad_to_4(ov, i32, m.constInt(i32, 0)), fb, lop_ptr, co.color), ov->type);
              } else {
                auto *fb = cur_fn->args[tf.fb_f_arg_idx];
                comb = unpad_from_4(emit_dm_logic_norm(pad_to_4(ov, m.floatTy(), m.constFloat(0.0f)), fb, lop_ptr, co.color), ov->type);
              }
              auto *do_end_bb = cur_bb;
              b.br(done_bb);
              cur_bb = done_bb;
              if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
              b.setInsertBlock(done_bb);
              auto *phi = b.phi(ov->type, {});
              phi->ops.push_back(ov);   phi->bbs.push_back(pre_bb);
              phi->ops.push_back(comb); phi->bbs.push_back(do_end_bb);
              out_vals[co.fo_idx] = phi;
            }
          }

          if (side.mode == SideMode::Typed) {
            airbc::Value *agg = m.constUndef(ret_ty);
            uint32_t field_idx = 0;
            auto *lop_ptr = (side.u_logic && logic_arg_idx != UINT32_MAX) ? cur_fn->args[logic_arg_idx] : nullptr;
            airbc::Value *lo_on = fc_dm_lo ? b.icmp(33 /*NE*/, b.load(m.intTy(8), fc_dm_lo, 1), m.constInt(m.intTy(8), 0)) : nullptr;
            airbc::Value *du_on = fc_dm_du ? b.icmp(33 /*NE*/, b.load(m.intTy(8), fc_dm_du, 1), m.constInt(m.intTy(8), 0)) : nullptr;
            airbc::Value *wd_on = fc_dm_wd ? b.icmp(33 /*NE*/, b.load(m.intTy(8), fc_dm_wd, 1), m.constInt(m.intTy(8), 0)) : nullptr;
            for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
              if (!fo_to_color_idx.count(oi)) {
                airbc::Value *v = out_vals[oi];
                if (wd_on && flat_outputs[oi].builtin == BI_FragDepth) {
                  v = b.select(wd_on, v, m.constNull(v->type));
                }
                agg = b.insertValue(agg, v, {field_idx++});
                continue;
              }
              const auto &co = color_outs[fo_to_color_idx[oi]];
              const auto &tf = typed_fcs[color_to_typed_idx[co.color]];
              auto *ov = out_vals[oi];
              auto vec_or_scalar = [&](airbc::Type *elem) -> airbc::Type * {
                return (co.width > 1) ? m.vecTy(elem, co.width) : elem;
              };
              auto *f_ty = vec_or_scalar(m.floatTy());
              auto *i_ty = vec_or_scalar(m.intTy(32));
              airbc::Value *vf = (ov->type == f_ty) ? ov : b.cast(airbc::BitCast, ov, f_ty);
              airbc::Value *vu = (ov->type == i_ty) ? ov : b.cast(airbc::BitCast, ov, i_ty);
              airbc::Value *vi = vu;
              if (side.u_logic && lop_ptr && lo_on) {
                auto *lfb_on = b.icmp(33 /*NE*/, b.load(m.intTy(8), tf.fc_lfb, 1), m.constInt(m.intTy(8), 0));
                auto *ui_on = b.icmp(33 /*NE*/, b.load(m.intTy(8), tf.fc_ui, 1), m.constInt(m.intTy(8), 0));
                auto *si_on = b.icmp(33 /*NE*/, b.load(m.intTy(8), tf.fc_si, 1), m.constInt(m.intTy(8), 0));
                auto *i1_1 = m.constInt(m.intTy(1), 1);
                auto *uf_on = b.binop(airbc::And, b.binop(airbc::Xor, ui_on, i1_1), b.binop(airbc::Xor, si_on, i1_1));
                if (du_on && co.color >= 1) uf_on = b.binop(airbc::And, uf_on, b.binop(airbc::Xor, du_on, i1_1));
                auto *do_f = b.binop(airbc::And, b.binop(airbc::And, lfb_on, uf_on), lo_on);
                auto *do_u = b.binop(airbc::And, b.binop(airbc::And, lfb_on, ui_on), lo_on);
                {
                  auto *pre_bb = cur_bb;
                  auto *run_bb = m.addBlock(cur_fn);
                  auto *done_bb = m.addBlock(cur_fn);
                  b.condBr(do_f, run_bb, done_bb);
                  cur_bb = run_bb;
                  b.setInsertBlock(run_bb);
                  auto *comb_f = unpad_from_4(emit_dm_logic_norm(pad_to_4(vf, m.floatTy(), m.constFloat(0.0f)), cur_fn->args[tf.fb_f_arg_idx], lop_ptr, co.color), f_ty);
                  auto *run_end_bb = cur_bb;
                  b.br(done_bb);
                  cur_bb = done_bb;
                  if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
                  b.setInsertBlock(done_bb);
                  auto *phi = b.phi(f_ty, {});
                  phi->ops.push_back(vf);     phi->bbs.push_back(pre_bb);
                  phi->ops.push_back(comb_f); phi->bbs.push_back(run_end_bb);
                  vf = phi;
                }
                {
                  auto *pre_bb = cur_bb;
                  auto *run_bb = m.addBlock(cur_fn);
                  auto *done_bb = m.addBlock(cur_fn);
                  b.condBr(do_u, run_bb, done_bb);
                  b.setInsertBlock(run_bb);
                  auto *comb_u = unpad_from_4(emit_dm_logic(pad_to_4(vu, i32, m.constInt(i32, 0)), cur_fn->args[tf.fb_u_arg_idx], lop_ptr, co.color), i_ty);
                  b.br(done_bb);
                  cur_bb = done_bb;
                  if (cur_spv_bb_id != 0) block_end_bb[cur_spv_bb_id] = cur_bb;
                  b.setInsertBlock(done_bb);
                  auto *phi = b.phi(i_ty, {});
                  phi->ops.push_back(vu);     phi->bbs.push_back(pre_bb);
                  phi->ops.push_back(comb_u); phi->bbs.push_back(run_bb);
                  vu = phi;
                }
              }
              agg = b.insertValue(agg, vf, {field_idx++});
              agg = b.insertValue(agg, vu, {field_idx++});
              agg = b.insertValue(agg, vi, {field_idx++});
              if (side.u_dual && co.color == 1) {
                agg = b.insertValue(agg, vf, {field_idx++});
              }
            }
            ret_out(agg);
          } else if (side.mode == SideMode::Fetch) {
            airbc::Value *agg = m.constUndef(ret_ty);
            for (size_t j = 0; j < side.fo_count; ++j) {
              auto *ov = out_vals[fetch_j_to_fo[j]];
              for (uint32_t q = 0; q < 8; ++q) {
                agg = b.insertValue(agg, ov, {static_cast<uint32_t>(j * 8 + q)});
              }
            }
            ret_out(agg);
          } else if (scalar_ret) {
            ret_out(out_vals[0]);
          } else {
            airbc::Value *agg = m.constUndef(ret_ty);
            for (uint32_t oi = 0; oi < out_vals.size(); ++oi) {
              agg = b.insertValue(agg, out_vals[oi], {oi});
            }
            // gl_ClipDistance_K [[user(clipK)]] = gl_ClipDistance[K], as SPIRV-Cross copies them before `return out;`
            for (uint32_t k = 0; k < clip_count; ++k) {
              auto *ck = b.extractValue(out_vals[static_cast<size_t>(clip_fo)], {k});
              agg = b.insertValue(agg, ck, {static_cast<uint32_t>(out_vals.size() + k)});
            }
            auto *pad_v = m.constAggregate(m.vecTy(m.floatTy(), 4), {m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(0.0f), m.constFloat(1.0f)});
            for (size_t pi = 0; pi < extra_pad_locs.size(); ++pi) {
              agg = b.insertValue(agg, pad_v, {static_cast<uint32_t>(out_vals.size() + clip_count + pi)});
            }
            ret_out(agg);
          }
        }
        break;
      case OpReturnValue: {
        if (!need_wc(iv, 2)) return 1;
        auto *rv = get_val(b, iv.w[1]);
        if (!rv) { set_err(err_buf, err_cap, "OpReturnValue missing value"); return 3; }
        if (depth > 0 && ret_cont_bb) {
          if (ret_vals) ret_vals->push_back({rv, cur_bb});
          b.br(ret_cont_bb);
        } else {
          b.ret(rv);
        }
        break;
      }
      case OpUnreachable:
        b.unreachable();
        break;
      default:
        set_err(err_buf, err_cap, "unsupported SPIR-V opcode " + std::to_string(iv.op));
        return 2;
    }
  }

  if (depth == 0 && late_alloca && late_discards == 0) {
    set_err(err_buf, err_cap, "discard_late requested but the fragment shader has no discard");
    return 2;
  }
  // Resolve Phis (using post-split block_end_bb and full get_val lookup)
  for (const auto &pp : pending_phis) {
    for (auto [vid, bid] : pp.incoming) {
      uint64_t ek = (uint64_t(bid) << 32) | uint64_t(pp.dst_spv_bb_id);
      bool via_guard = kk9_edge_override.count(ek) > 0;
      airbc::BasicBlock *bb = via_guard ? kk9_edge_override[ek]
                            : block_end_bb.count(bid) ? block_end_bb[bid]
                            : (blocks.count(bid) ? blocks[bid] : nullptr);
      if (!bb) { set_err(err_buf, err_cap, "OpPhi missing predecessor block"); return 2; }
      if (via_guard && std::find(pp.phi->bbs.begin(), pp.phi->bbs.end(), bb) != pp.phi->bbs.end()) {
        continue;
      }
      airbc::Value *val = get_val(b, vid);
      if (!val) val = m.constUndef(pp.phi->type);
      pp.phi->ops.push_back(val);
      pp.phi->bbs.push_back(bb);
    }
  }
  return 0;
  }; // end lower_fn

  int lrc = lower_fn(lower_fn, entry_fn_id, {}, fn_start_bb, nullptr, nullptr, 0);
  if (lrc != 0) return lrc;
  if (side.enable_atomic_fadd && atomic_fadd_matched == 0) {
    set_err(err_buf, err_cap, "dm_atomic_add_f32 requested but no float-add CAS site matched");
    return 2;
  }
  if (side.mode == SideMode::Fetch) {
    size_t matched_count = 0;
    for (bool mhit : fetch_matched) if (mhit) ++matched_count;
    if (matched_count != side.fetch_call_count) {
      set_err(err_buf, err_cap, "main0_f fetch call site count mismatch (" + std::to_string(matched_count) + " vs " + std::to_string(side.fetch_call_count) + ")");
      return 2;
    }
  }

  if (!hoisted_allocas.empty()) {
    entry_bb->insts.insert(entry_bb->insts.begin(), hoisted_allocas.begin(), hoisted_allocas.end());
  }

  for (auto *bb : cur_fn->blocks) {
    for (auto *inst : bb->insts) {
      if (!inst->type || (inst->type->kind == airbc::Type::Pointer && !inst->type->elem)) {
        set_err(err_buf, err_cap, "null type in lowered IR op=" + std::to_string(static_cast<int>(inst->op)));
        return 4;
      }
      for (auto *op : inst->ops) {
        if (!op || !op->type) {
          set_err(err_buf, err_cap, "null operand in lowered IR op=" + std::to_string(static_cast<int>(inst->op)));
          return 4;
        }
      }
    }
  }

  // The passes assume a well-formed function (every block terminated, phis matching the edges...): a malformed module
  // that lowered into something else is refused here, before a pass can trip over it.
  std::string pre_verr = spirv2air::verifyFunction(cur_fn);
  if (!pre_verr.empty()) {
    set_err(err_buf, err_cap, "IR verification failed before the passes: " + pre_verr);
    return 4;
  }
  if (parsed.kill_lowered && !values_reach_their_uses(cur_fn)) {
    set_err(err_buf, err_cap, "a value defined beside an OpKill is used after the merge block");
    return 2;
  }

  // Pass 4: SSA promotion (mem2reg) + instsimplify + cleanup + CSE + simplifyCfg + verify
  spirv2air::budget_check();
  spirv2air::promoteAllocas(m, cur_fn);
  spirv2air::budget_check();
  spirv2air::simplifyInstructions(m, cur_fn);
  write_bit0_masks(m, cur_fn);
  spirv2air::budget_check();
  spirv2air::cleanupFunction(m, cur_fn);
  size_t total_ir_insts = 0;
  for (auto *bb : cur_fn->blocks) total_ir_insts += bb->insts.size();
  if (total_ir_insts <= 40000) {
    spirv2air::budget_check();
    spirv2air::cseFunction(m, cur_fn, true);
    spirv2air::budget_check();
    spirv2air::simplifyCfg(m, cur_fn);
    spirv2air::budget_check();
    spirv2air::cleanupFunction(m, cur_fn);
  }

  std::string verr = spirv2air::verifyFunction(cur_fn);
  if (!verr.empty()) {
    set_err(err_buf, err_cap, "IR verification failed: " + verr);
    return 4;
  }
  return 0;
  }; // end emit_variant

  meta_out.ftype = (exec_model == EM_Vertex) ? mtlb::FunctionType::Vertex
                 : (exec_model == EM_Fragment) ? mtlb::FunctionType::Fragment
                                     : mtlb::FunctionType::Kernel;
  meta_out.air_v = air_v;
  meta_out.lang_v = lang_v;
  meta_out.vattr_names = std::move(vattr_names);
  meta_out.vattrs.reserve(vattrs.size());
  for (size_t i = 0; i < vattrs.size(); ++i) {
    auto va = vattrs[i];
    va.name = meta_out.vattr_names[i];
    meta_out.vattrs.push_back(va);
  }
  meta_out.fc_names = std::move(fc_names);
  meta_out.fc_tags.reserve(fc_tags.size());
  for (size_t i = 0; i < fc_tags.size(); ++i) {
    auto fc = fc_tags[i];
    fc.name = meta_out.fc_names[i];
    meta_out.fc_tags.push_back(fc);
  }

  auto copy_variant_meta = [&](VariantMetaOut &dst) {
    dst.ftype = meta_out.ftype;
    dst.air_v = meta_out.air_v;
    dst.lang_v = meta_out.lang_v;
    dst.vattr_names = meta_out.vattr_names;
    dst.vattrs = meta_out.vattrs;
    for (size_t i = 0; i < dst.vattrs.size(); ++i) {
      dst.vattrs[i].name = dst.vattr_names[i];
    }
    dst.fc_names = meta_out.fc_names;
    dst.fc_tags = meta_out.fc_tags;
    for (size_t i = 0; i < dst.fc_tags.size(); ++i) {
      dst.fc_tags[i].name = dst.fc_names[i];
    }
  };

  if (z_out && exec_model == EM_Vertex && !side.emit_vs_discard && !side.emit_geometry_capture) {
    int vrc = emit_variant(fn, /*gl_depth_rewrite=*/false);
    if (vrc != 0) return vrc;

    fn->name = z_out->name;
    z_out->bc = airbc::writeBitcode(m);
    if (z_out->bc.empty()) {
      set_err(err_buf, err_cap, "writeBitcode returned empty buffer for z variant");
      return 4;
    }
    copy_variant_meta(z_out->meta);
    z_out->emitted = true;

    fn->name = fn_name;
    if (gl_depth_rewrite) {
      int32_t pos_fo_idx = -1;
      for (size_t oi = 0; oi < flat_outputs.size(); ++oi) {
        if (flat_outputs[oi].builtin == BI_Position) {
          pos_fo_idx = static_cast<int32_t>(oi);
          break;
        }
      }
      if (pos_fo_idx >= 0) {
        constexpr uint8_t kFmfRelaxed = airbc::FMF_NSZ | airbc::FMF_ARcp | airbc::FMF_Afn;
        auto *half = m.constFloat(0.5f);
        auto *i32 = m.intTy(32);
        for (auto *bb : fn->blocks) {
          if (bb->insts.empty()) continue;
          auto *ret_inst = bb->insts.back();
          if (ret_inst->op != airbc::Op::Ret || ret_inst->ops.empty()) continue;
          bb->insts.pop_back();
          airbc::Builder zb(m, bb);
          auto *rv = ret_inst->ops[0];
          auto *pos = scalar_ret ? rv : zb.extractValue(rv, {static_cast<uint32_t>(pos_fo_idx)});
          auto *z = zb.extractElement(pos, m.constInt(i32, 2));
          auto *w_comp = zb.extractElement(pos, m.constInt(i32, 3));
          auto *zh = zb.binop(airbc::FMul, z, half, kFmfRelaxed);
          auto *wh = zb.binop(airbc::FMul, w_comp, half, kFmfRelaxed);
          auto *nz = zb.binop(airbc::FAdd, zh, wh, kFmfRelaxed);
          auto *new_pos = zb.insertElement(pos, nz, m.constInt(i32, 2));
          ret_inst->ops[0] = scalar_ret ? new_pos : zb.insertValue(rv, new_pos, {static_cast<uint32_t>(pos_fo_idx)});
          bb->insts.push_back(ret_inst);
        }
        std::string verr = spirv2air::verifyFunction(fn);
        if (!verr.empty()) {
          set_err(err_buf, err_cap, "IR verification failed after depth splice: " + verr);
          return 4;
        }
      }
    }
    out_bc = airbc::writeBitcode(m);
    if (out_bc.empty()) {
      set_err(err_buf, err_cap, "writeBitcode returned empty buffer");
      return 4;
    }
    return 0;
  }

  int vrc = emit_variant(fn, gl_depth_rewrite);
  if (vrc != 0) return vrc;

  out_bc = airbc::writeBitcode(m);
  if (out_bc.empty()) {
    set_err(err_buf, err_cap, "writeBitcode returned empty buffer");
    return 4;
  }
  if (early_out && exec_model == EM_Fragment) {
    fn->name = early_out->name;
    if (!side.early_fragment_tests && !(side.honor_spv_early_fragment_tests && spv_early_fragment_tests)) {
      stage_md_node->ops.push_back(m.mdString("early_fragment_tests"));
    }
    early_out->bc = airbc::writeBitcode(m);
    if (early_out->bc.empty()) {
      set_err(err_buf, err_cap, "writeBitcode returned empty buffer for early variant");
      return 4;
    }
    copy_variant_meta(early_out->meta);
    early_out->emitted = true;
  }
  return 0;
}

int translate_spirv_impl(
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
    char *err_buf, size_t err_cap) {
  if (!words || word_count < 5 || !out_buf || !out_len) {
    set_err(err_buf, err_cap, "invalid arguments to translate_spirv");
    return 1;
  }
  Argbuf0Expect argbuf0;
  if (!make_argbuf0_expect(expected_argbuf0_slots, argbuf0_layout, argbuf0_layout_count, argbuf0, err_buf, err_cap)) return 1;
  bool emit_vs_depth_variants = (flags & 0x01u) != 0;
  bool fixup_clipspace = (flags & 0x2000u) != 0;
  bool enable_border_emu = (flags & 0x02u) != 0;
  bool enable_blend_zero = (flags & 0x04u) != 0;
  bool emit_vs_gs = (flags & 0x08u) != 0;
  bool rewrite_vp_base_instance = (flags & 0x10u) != 0;
  bool early_fragment_tests = (flags & 0x20u) != 0;
  bool emit_ps_early_variant = (flags & 0x40u) != 0;
  bool enable_metalwa = (flags & 0x80u) != 0;
  bool emit_vs_discard = (flags & 0x100u) != 0;
  bool enable_loop_guard = (flags & 0x200u) != 0;
  bool enable_zsnap = (flags & 0x400u) != 0;
  bool enable_atomic_fadd = (flags & 0x800u) != 0;
  std::string fn_name = (entry_name && *entry_name) ? entry_name : "main0";
  std::string fn_z_name = fn_name + "_z";
  std::string fn_gs_name = fn_name + "_gs";
  std::string fn_early_name = fn_name + "_early";
  std::string fn_l_name = fn_name + "_l";
  std::string fn_lz_name = fn_name + "_lz";
  std::string fn_discard_name = fn_name + "_discard";
  mtlb::Platform plat = to_platform(platform);
  mtlb::Target target = mtlb::make_target(plat, {min_major, min_minor});

  SideConfig main_cfg = make_base_side_config(flags);
  main_cfg.early_fragment_tests = emit_ps_early_variant ? false : early_fragment_tests;
  main_cfg.honor_spv_early_fragment_tests = !emit_ps_early_variant;
  main_cfg.tg_spill = tg_spill;

  ParsedSpv parsed;
  int rc = parse_spirv_module(words, word_count, parsed, err_buf, err_cap, discard_shape);
  if (rc != 0) return rc;

  std::vector<uint8_t> bc0, bc1, bc2, bc3, bc_l, bc_lz, bc_disc, bc_u;
  VariantMetaOut meta0, meta1, meta2, meta3, meta_l, meta_lz, meta_disc, meta_u;
  EarlyOut early_out;
  early_out.name = fn_early_name;
  EarlyOut z_out;
  z_out.name = fn_z_name;
  rc = translate_single_module(
      parsed, platform, min_major, min_minor,
      fn_name, binding_mode, emit_vs_depth_variants || fixup_clipspace,
      enable_border_emu, enable_blend_zero, argbuf0,
      vs_pad_locs, vs_pad_count, bc0, meta0, err_buf, err_cap, main_cfg,
      emit_ps_early_variant ? &early_out : nullptr,
      emit_vs_depth_variants ? &z_out : nullptr);
  if (rc != 0) return rc;

  bool has_z = (emit_vs_depth_variants && meta0.ftype == mtlb::FunctionType::Vertex && z_out.emitted);
  if (has_z) {
    bc1 = std::move(z_out.bc);
    meta1 = std::move(z_out.meta);
  }

  bool has_gs = (emit_vs_gs && meta0.ftype == mtlb::FunctionType::Vertex);
  if (has_gs) {
    SideConfig gs_cfg = main_cfg;
    gs_cfg.emit_geometry_capture = true;
    rc = translate_single_module(
        parsed, platform, min_major, min_minor,
        fn_gs_name, binding_mode, /*gl_depth_rewrite=*/false,
        enable_border_emu, enable_blend_zero, argbuf0,
        vs_pad_locs, vs_pad_count, bc2, meta2, err_buf, err_cap, gs_cfg);
    if (rc != 0) return rc;
  }

  bool has_early = (emit_ps_early_variant && meta0.ftype == mtlb::FunctionType::Fragment && early_out.emitted);
  if (has_early) {
    bc3 = std::move(early_out.bc);
    meta3 = std::move(early_out.meta);
  }

  // main0_u beside main0 (`<key>_bpv`, one library where a pixel shader usually has `_b` and `_bx`)
  const bool has_typed = (typed_mask & 0x04u) != 0 && meta0.ftype == mtlb::FunctionType::Fragment;
  if (has_typed) {
    rc = translate_single_module(
        parsed, platform, min_major, min_minor,
        "main0_u", binding_mode, /*gl_depth_rewrite=*/false,
        enable_border_emu, enable_blend_zero, argbuf0,
        nullptr, 0, bc_u, meta_u, err_buf, err_cap, typed_side_config(flags, typed_mask));
    if (rc != 0) return rc;
  }

  bool has_layer = (layer_from_loc >= 0 && meta0.ftype == mtlb::FunctionType::Vertex);
  if (has_layer) {
    SideConfig l_cfg = main_cfg;
    l_cfg.layer_from_loc = layer_from_loc;
    l_cfg.layer_from_comp = layer_from_comp;
    EarlyOut lz_out;
    lz_out.name = fn_lz_name;
    rc = translate_single_module(
        parsed, platform, min_major, min_minor,
        fn_l_name, binding_mode, emit_vs_depth_variants,
        enable_border_emu, enable_blend_zero, argbuf0,
        vs_pad_locs, vs_pad_count, bc_l, meta_l, err_buf, err_cap, l_cfg,
        nullptr, has_z ? &lz_out : nullptr);
    if (rc != 0) return rc;
    if (has_z && lz_out.emitted) {
      bc_lz = std::move(lz_out.bc);
      meta_lz = std::move(lz_out.meta);
    }
  }

  bool has_discard = (emit_vs_discard && meta0.ftype == mtlb::FunctionType::Vertex);
  if (has_discard) {
    SideConfig d_cfg = main_cfg;
    d_cfg.emit_vs_discard = true;
    rc = translate_single_module(
        parsed, platform, min_major, min_minor,
        fn_discard_name, binding_mode, /*gl_depth_rewrite=*/false,
        enable_border_emu, enable_blend_zero, argbuf0,
        vs_pad_locs, vs_pad_count, bc_disc, meta_disc, err_buf, err_cap, d_cfg);
    if (rc != 0) return rc;
  }

  auto make_meta = [&](const std::string &name, const std::vector<uint8_t> &bc, const VariantMetaOut &mo) {
    mtlb::Function fm;
    fm.name = name;
    fm.type = mo.ftype;
    fm.bitcode = bc.data();
    fm.bitcode_size = bc.size();
    fm.air = mo.air_v;
    fm.language = mo.lang_v;
    fm.attributes = mo.vattrs.empty() ? nullptr : mo.vattrs.data();
    fm.num_attributes = static_cast<uint32_t>(mo.vattrs.size());
    fm.constants = mo.fc_tags.empty() ? nullptr : mo.fc_tags.data();
    fm.num_constants = static_cast<uint32_t>(mo.fc_tags.size());
    return fm;
  };
  std::vector<mtlb::Function> fn_metas;
  fn_metas.push_back(make_meta(fn_name, bc0, meta0));
  if (has_z) fn_metas.push_back(make_meta(fn_z_name, bc1, meta1));
  if (has_gs) fn_metas.push_back(make_meta(fn_gs_name, bc2, meta2));
  if (has_early) fn_metas.push_back(make_meta(fn_early_name, bc3, meta3));
  if (has_typed) fn_metas.push_back(make_meta("main0_u", bc_u, meta_u));
  if (has_layer) {
    fn_metas.push_back(make_meta(fn_l_name, bc_l, meta_l));
    if (has_z) fn_metas.push_back(make_meta(fn_lz_name, bc_lz, meta_lz));
  }
  if (has_discard) fn_metas.push_back(make_meta(fn_discard_name, bc_disc, meta_disc));

  size_t total = mtlb::library_size(fn_metas.data(), static_cast<uint32_t>(fn_metas.size()));

  if (total == 0) { set_err(err_buf, err_cap, "metallib tags too large (u16 length field)"); return 5; }
  auto *buf = static_cast<uint8_t *>(std::malloc(total));
  if (!buf) {
    set_err(err_buf, err_cap, "out of memory");
    return 5;
  }
  mtlb::write(buf, target, fn_metas.data(), static_cast<uint32_t>(fn_metas.size()));
  *out_buf = buf;
  *out_len = total;
  return 0;
}

}  // namespace

extern "C" int air_ffi_translate_spirv_ex(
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
    char *err_buf, size_t err_cap) {
  try {
    spirv2air::BudgetScope budget;  // a translation past its budget is given up (status 2: the shader keeps its .metal)
    return translate_spirv_impl(
        words, word_count, platform, min_major, min_minor,
        entry_name, binding_mode, flags, layer_from_loc, layer_from_comp,
        expected_argbuf0_slots, argbuf0_layout, argbuf0_layout_count,
        vs_pad_locs, vs_pad_count, tg_spill, discard_shape, typed_mask, out_buf, out_len, err_buf, err_cap);
  } catch (...) {
    return status_of_current_exception(err_buf, err_cap);
  }
}


extern "C" int air_ffi_translate_spirv(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    const char *entry_name, uint8_t binding_mode,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap) {
  return air_ffi_translate_spirv_ex(
      words, word_count, platform, min_major, min_minor,
      entry_name, binding_mode, 0, -1, 0, -1, nullptr, -1, nullptr, 0, 0, nullptr, 0,
      out_buf, out_len, err_buf, err_cap);
}

extern "C" int air_ffi_translate_ps_bx(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    uint32_t flags,
    uint8_t bx_mask,
    int32_t expected_argbuf0_slots,
    const AirArgSlotC *argbuf0_layout, int32_t argbuf0_layout_count,
    const char *discard_shape,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap) {
  try {
    spirv2air::BudgetScope budget;  // a translation past its budget is given up (status 2: the shader keeps its .metal)
    if (!words || word_count < 5 || !out_buf || !out_len || (bx_mask & 0x07u) == 0) {
      set_err(err_buf, err_cap, "invalid arguments to translate_ps_bx");
      return 1;
    }
    Argbuf0Expect argbuf0;
    if (!make_argbuf0_expect(expected_argbuf0_slots, argbuf0_layout, argbuf0_layout_count, argbuf0, err_buf, err_cap)) return 1;
    bool enable_border_emu = (flags & 0x02u) != 0;
    bool enable_blend_zero = (flags & 0x04u) != 0;
    mtlb::Target target = mtlb::make_target(to_platform(platform), {min_major, min_minor});

    struct EntrySpec {
      std::string name;
      SideConfig cfg;
      std::vector<uint8_t> bc;
      VariantMetaOut meta;
    };
    std::vector<EntrySpec> specs;
    if (bx_mask & 0x01u) {
      SideConfig cfg = make_base_side_config(flags);
      cfg.mode = SideMode::Alpha;
      cfg.honor_spv_early_fragment_tests = false;
      specs.push_back({"main0_a", cfg, {}, {}});
    }
    if (bx_mask & 0x02u) {
      SideConfig cfg = make_base_side_config(flags);
      cfg.mode = SideMode::Logic;
      cfg.early_fragment_tests = (flags & 0x20u) != 0;
      cfg.honor_spv_early_fragment_tests = true;
      specs.push_back({"main0_l", cfg, {}, {}});
    }
    if (bx_mask & 0x04u) {
      specs.push_back({"main0_u", typed_side_config(flags, bx_mask), {}, {}});
    }

    ParsedSpv parsed;
    int prc = parse_spirv_module(words, word_count, parsed, err_buf, err_cap, discard_shape);
    if (prc != 0) return prc;
    for (auto &sp : specs) {
      int rc = translate_single_module(
          parsed, platform, min_major, min_minor,
          sp.name, /*binding_mode=*/1, /*gl_depth_rewrite=*/false,
          enable_border_emu, enable_blend_zero, argbuf0,
          nullptr, 0, sp.bc, sp.meta, err_buf, err_cap, sp.cfg);
      if (rc != 0) return rc;
    }
    std::vector<mtlb::Function> fn_metas;
    fn_metas.reserve(specs.size());
    for (const auto &sp : specs) {
      mtlb::Function fm;
      fm.name = sp.name;
      fm.type = sp.meta.ftype;
      fm.bitcode = sp.bc.data();
      fm.bitcode_size = sp.bc.size();
      fm.air = sp.meta.air_v;
      fm.language = sp.meta.lang_v;
      fm.attributes = nullptr;
      fm.num_attributes = 0;
      fm.constants = sp.meta.fc_tags.empty() ? nullptr : sp.meta.fc_tags.data();
      fm.num_constants = static_cast<uint32_t>(sp.meta.fc_tags.size());
      fn_metas.push_back(fm);
    }
    size_t total = mtlb::library_size(fn_metas.data(), static_cast<uint32_t>(fn_metas.size()));
    if (total == 0) { set_err(err_buf, err_cap, "metallib tags too large (u16 length field)"); return 5; }
    auto *buf = static_cast<uint8_t *>(std::malloc(total));
    if (!buf) { set_err(err_buf, err_cap, "out of memory"); return 5; }
    mtlb::write(buf, target, fn_metas.data(), static_cast<uint32_t>(fn_metas.size()));
    *out_buf = buf;
    *out_len = total;
    return 0;
  } catch (...) {
    return status_of_current_exception(err_buf, err_cap);
  }
}


extern "C" int air_ffi_translate_ps_bf(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    uint32_t flags,
    int32_t expected_argbuf0_slots,
    const AirArgSlotC *argbuf0_layout, int32_t argbuf0_layout_count,
    const char *discard_shape,
    const AirFetchCallC *calls, size_t call_count,
    const uint32_t *fo_colors, size_t fo_count,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap) {
  try {
    spirv2air::BudgetScope budget;  // a translation past its budget is given up (status 2: the shader keeps its .metal)
    if (!words || word_count < 5 || !out_buf || !out_len || !fo_colors || fo_count == 0) {
      set_err(err_buf, err_cap, "invalid arguments to translate_ps_bf");
      return 1;
    }
    Argbuf0Expect argbuf0;
    if (!make_argbuf0_expect(expected_argbuf0_slots, argbuf0_layout, argbuf0_layout_count, argbuf0, err_buf, err_cap)) return 1;
    bool enable_border_emu = (flags & 0x02u) != 0;
    bool enable_blend_zero = (flags & 0x04u) != 0;
    mtlb::Target target = mtlb::make_target(to_platform(platform), {min_major, min_minor});

    ParsedSpv parsed;
    int prc = parse_spirv_module(words, word_count, parsed, err_buf, err_cap, discard_shape);
    if (prc != 0) return prc;
    SideConfig cfg = make_base_side_config(flags);
    cfg.mode = SideMode::Fetch;
    cfg.early_fragment_tests = (flags & 0x20u) != 0;
    cfg.fetch_calls = calls;
    cfg.fetch_call_count = call_count;
    cfg.fo_colors = fo_colors;
    cfg.fo_count = fo_count;
    std::vector<uint8_t> bc;
    VariantMetaOut meta;
    int rc = translate_single_module(
        parsed, platform, min_major, min_minor,
        "main0_f", /*binding_mode=*/1, /*gl_depth_rewrite=*/false,
        enable_border_emu, enable_blend_zero, argbuf0,
        nullptr, 0, bc, meta, err_buf, err_cap, cfg);
    if (rc != 0) return rc;

    mtlb::Function fm;
    fm.name = "main0_f";
    fm.type = meta.ftype;
    fm.bitcode = bc.data();
    fm.bitcode_size = bc.size();
    fm.air = meta.air_v;
    fm.language = meta.lang_v;
    fm.attributes = nullptr;
    fm.num_attributes = 0;
    fm.constants = meta.fc_tags.empty() ? nullptr : meta.fc_tags.data();
    fm.num_constants = static_cast<uint32_t>(meta.fc_tags.size());
    size_t total = mtlb::library_size(&fm, 1);
    if (total == 0) { set_err(err_buf, err_cap, "metallib tags too large (u16 length field)"); return 5; }
    auto *buf = static_cast<uint8_t *>(std::malloc(total));
    if (!buf) { set_err(err_buf, err_cap, "out of memory"); return 5; }
    mtlb::write(buf, target, &fm, 1);
    *out_buf = buf;
    *out_len = total;
    return 0;
  } catch (...) {
    return status_of_current_exception(err_buf, err_cap);
  }
}


extern "C" int air_ffi_translate_vs_bv(
    const uint32_t *words, size_t word_count,
    uint8_t platform, uint16_t min_major, uint16_t min_minor,
    const char *entry_name, const char *entry_z_name,
    uint32_t flags,
    int32_t expected_argbuf0_slots,
    const AirArgSlotC *argbuf0_layout, int32_t argbuf0_layout_count,
    const uint32_t *vs_pad_locs, size_t vs_pad_count,
    const AirVsShadowRuleC *shadows, size_t shadow_count,
    uint8_t **out_buf, size_t *out_len,
    char *err_buf, size_t err_cap) {
  try {
    spirv2air::BudgetScope budget;  // a translation past its budget is given up (status 2: the shader keeps its .metal)
    if (!words || word_count < 5 || !out_buf || !out_len || !shadows || shadow_count == 0) {
      set_err(err_buf, err_cap, "invalid arguments to translate_vs_bv");
      return 1;
    }
    Argbuf0Expect argbuf0;
    if (!make_argbuf0_expect(expected_argbuf0_slots, argbuf0_layout, argbuf0_layout_count, argbuf0, err_buf, err_cap)) return 1;
    bool enable_border_emu = (flags & 0x02u) != 0;
    std::string fn_name = (entry_name && *entry_name) ? entry_name : "main0";
    std::string fn_z_name = (entry_z_name && *entry_z_name) ? entry_z_name : "main0_z";
    mtlb::Target target = mtlb::make_target(to_platform(platform), {min_major, min_minor});

    SideConfig cfg = make_base_side_config(flags);
    cfg.vs_shadows = shadows;
    cfg.vs_shadow_count = shadow_count;

    ParsedSpv parsed;
    int prc = parse_spirv_module(words, word_count, parsed, err_buf, err_cap);
    if (prc != 0) return prc;

    std::vector<uint8_t> bc0, bc1;
    VariantMetaOut meta0, meta1;
    EarlyOut z_out;
    z_out.name = fn_z_name;
    int rc = translate_single_module(
        parsed, platform, min_major, min_minor,
        fn_name, /*binding_mode=*/1, /*gl_depth_rewrite=*/true,
        enable_border_emu, /*enable_blend_zero=*/false, argbuf0,
        vs_pad_locs, vs_pad_count, bc0, meta0, err_buf, err_cap, cfg,
        nullptr, &z_out);
    if (rc != 0) return rc;
    if (meta0.ftype != mtlb::FunctionType::Vertex) {
      set_err(err_buf, err_cap, "translate_vs_bv only supported for vertex shaders");
      return 2;
    }
    bc1 = std::move(z_out.bc);
    meta1 = std::move(z_out.meta);

    auto make_meta = [&](const std::string &name, const std::vector<uint8_t> &bc, const VariantMetaOut &mo) {
      mtlb::Function fm;
      fm.name = name;
      fm.type = mo.ftype;
      fm.bitcode = bc.data();
      fm.bitcode_size = bc.size();
      fm.air = mo.air_v;
      fm.language = mo.lang_v;
      fm.attributes = mo.vattrs.empty() ? nullptr : mo.vattrs.data();
      fm.num_attributes = static_cast<uint32_t>(mo.vattrs.size());
      fm.constants = mo.fc_tags.empty() ? nullptr : mo.fc_tags.data();
      fm.num_constants = static_cast<uint32_t>(mo.fc_tags.size());
      return fm;
    };
    mtlb::Function fn_metas[2] = {
        make_meta(fn_name, bc0, meta0),
        make_meta(fn_z_name, bc1, meta1),
    };
    size_t total = mtlb::library_size(fn_metas, 2);
    if (total == 0) { set_err(err_buf, err_cap, "metallib tags too large (u16 length field)"); return 5; }
    auto *buf = static_cast<uint8_t *>(std::malloc(total));
    if (!buf) { set_err(err_buf, err_cap, "out of memory"); return 5; }
    mtlb::write(buf, target, fn_metas, 2);
    *out_buf = buf;
    *out_len = total;
    return 0;
  } catch (...) {
    return status_of_current_exception(err_buf, err_cap);
  }
}

// The time budget of the translations the calling thread starts from now on: -1 = the default (budget.h), 0 = none,
// > 0 = this many microseconds.
extern "C" void air_ffi_set_thread_budget_us(int64_t us) { spirv2air::setThreadBudgetUs(us); }

extern "C" int air_ffi_verify_selftest(char *err_buf, size_t err_cap) {
  try {
    using namespace airbc;
    Module m;
    Type *voidT = m.voidTy();
    Type *i32 = m.intTy(32);
    Type *f32 = m.floatTy();
    Type *pi32 = m.ptrTy(i32, 0);

    auto makeCallee = [&](const char *name, std::vector<Type *> params, const AttrList *attrs) -> Function * {
      Type *fty = m.fnTy(voidT, std::move(params));
      Function *fn = m.addFunction(name, fty);
      fn->attrs = attrs;
      return fn;
    };
    auto makeCaller = [&](Function *callee, std::vector<Value *> callArgs, const AttrList *callAttrs) -> Function * {
      Type *fty = m.fnTy(voidT, {});
      Function *caller = m.addFunction("caller", fty);
      BasicBlock *bb = m.addBlock(caller, "entry");
      Instruction *call = m.newInst(Op::Call, voidT);
      call->srcElemTy = callee->fty;
      call->ops.push_back(callee);
      for (Value *a : callArgs) call->ops.push_back(a);
      call->attrs = callAttrs;
      bb->insts.push_back(call);
      bb->insts.push_back(m.newInst(Op::Ret, voidT));
      return caller;
    };

    const AttrList *ptrParam1 = m.attrList(
        {}, {},
        {{
            Attr::get("readonly"),
            Attr::get("nocapture"),
            Attr::get("noalias"),
            Attr::get("align", 4),
        }});
    Constant *cI32 = m.constInt(i32, 1);
    Constant *cF32 = m.constFloat(1.0f);
    Constant *cNullPtr = m.constNull(pi32);

    // 1. Valid call with pointer-only attrs on pointer param -> accepted
    {
      Function *callee = makeCallee("ok_ptr", {pi32}, ptrParam1);
      Function *caller = makeCaller(callee, {cNullPtr}, ptrParam1);
      std::string err = spirv2air::verifyFunction(caller);
      if (!err.empty()) { set_err(err_buf, err_cap, err); return 1; }
    }
    // 2. Mismatched call arg type (f32 passed to i32) -> rejected
    {
      Function *callee = makeCallee("bad_type", {i32}, nullptr);
      Function *caller = makeCaller(callee, {cF32}, nullptr);
      if (spirv2air::verifyFunction(caller).empty()) {
        set_err(err_buf, err_cap, "accepted mismatched call arg type");
        return 2;
      }
    }
    // 3. Wrong call arg count (2 args passed to 1-arg fn) -> rejected
    {
      Function *callee = makeCallee("bad_count", {i32}, nullptr);
      Function *caller = makeCaller(callee, {cI32, cI32}, nullptr);
      if (spirv2air::verifyFunction(caller).empty()) {
        set_err(err_buf, err_cap, "accepted wrong call arg count");
        return 3;
      }
    }
    // 4. Pointer-only attrs on non-pointer param in function def -> rejected
    for (const char *attrName : {"readonly", "nocapture", "noalias", "align"}) {
      Attr a = std::strcmp(attrName, "align") == 0 ? Attr::get("align", 4) : Attr::get(attrName);
      const AttrList *al = m.attrList({}, {}, {{a}});
      Type *fty = m.fnTy(voidT, {i32});
      Function *fn = m.addFunction("bad_def", fty);
      fn->attrs = al;
      BasicBlock *bb = m.addBlock(fn, "entry");
      bb->insts.push_back(m.newInst(Op::Ret, voidT));
      if (spirv2air::verifyFunction(fn).empty()) {
        set_err(err_buf, err_cap, std::string("accepted ") + attrName + " on non-pointer fn param");
        return 4;
      }
    }
    // 5. Pointer-only attr on non-pointer param at call site -> rejected
    {
      const AttrList *al = m.attrList({}, {}, {{Attr::get("readonly")}});
      Function *callee = makeCallee("bad_call_attr", {i32}, nullptr);
      Function *caller = makeCaller(callee, {cI32}, al);
      if (spirv2air::verifyFunction(caller).empty()) {
        set_err(err_buf, err_cap, "accepted readonly on non-pointer call arg");
        return 5;
      }
    }
    return 0;
  } catch (const std::exception &e) {
    set_err(err_buf, err_cap, e.what());
    return 99;
  }
}
