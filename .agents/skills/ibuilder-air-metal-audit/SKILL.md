---
name: ibuilder-air-metal-audit
description: >-
  Verify and audit SPIR-V to Metal AIR translation changes in crates/ibuilder-air against
  the Apple Metal compiler oracle (xcrun metal -S -emit-llvm) and oracle_verify_pso.
  Use when editing or auditing spv_to_air.cpp, AIR intrinsics, texture/barrier ops, or
  BindingMode::Direct / ArgumentBuffer layouts.
---

# iBuilderNX AIR / Metal Compiler Audit

Follow this procedure whenever modifying or auditing `crates/ibuilder-air/src/spv_to_air.cpp` or `crates/ibuilder-air/src/lib.rs`:

## 1. Verify Metal AIR Signatures with `xcrun metal` First
Before changing or adding any `air.*` intrinsic or texture type, emit reference LLVM IR from Metal source using the target iOS SDK:

```bash
xcrun -sdk iphoneos metal -mios-version-min=18.0 -x metal -S -emit-llvm - -o - <<'EOF'
#include <metal_stdlib>
using namespace metal;
// minimal reproduction of the target intrinsic / texture access mode
EOF
```

Check and match:
- Exact intrinsic name, return type, and parameter types.
- Parameter attributes: `readonly` / `nocapture` only on pointer parameters (`airbc::Type::Pointer`), and **never** `readonly` on `access::read_write` (`image_sampled == 2`) storage textures in `BindingMode::Direct`.
- Access flags and AIR metadata (`air.sample`, `air.read`, `air.read_write`) matching `image_msl_name`.

## 2. Enforce Symmetrical Type & Resource Guards
- Check `is_valid_metal_image_type` on **both** live descriptor `resources` (standalone `Image`, `SampledImage`, `Array` / `RuntimeArray`, pools) **and** every image instruction handler (`OpImageSample*`, `OpImageFetch`, `OpImageRead`, `OpImageGather*`, `OpImageQuery*`, `OpImageWrite`).
- Validate coordinate element type and lane count with `coord_matches`, then slice oversized vectors uniformly via `trim_coord` across **all** branches (including non-arrayed `OpImageSample*` and `OpImageWrite`).
- Validate constant non-specialization operands (e.g. `OpImageGather` component, `OpControlBarrier` scopes/semantics) and result types (`OpImageQuerySize*`, `OpImageQueryLod`, `OpImageQueryLevels`).

## 3. Run Targeted Oracle & Crate Verification
1. Add regression tests in `crates/ibuilder-air/src/lib.rs` covering both valid PSO acceptance (`#[cfg(target_os = "macos")] oracle_verify_pso`) and clean error rejection (`is_err()`) for unsupported types/modes.
2. Run:
   ```bash
   cargo test -p ibuilder-air -p ibuilder-shaderbuild
   ```
