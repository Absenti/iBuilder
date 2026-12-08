# metal-oracle

A macOS CLI that answers, with real GPU execution instead of documentation,
the Metal questions `dm/gfx/nvn/nvn_mtl.m` has to get right. No iPhone, no
simulator, no engine tree: it builds against the macOS SDK only.

```
./build.sh
./build/metal-oracle                       # no validation layer
MTL_DEBUG_LAYER=1 MTL_DEBUG_LAYER_ERROR_MODE=assert MTL_SHADER_VALIDATION=1 \
  ./build/metal-oracle                     # full validation, aborts on violations
```

Every command buffer is created with `commandBufferWithDescriptor:` and
`MTLCommandBufferErrorOptionEncoderExecutionStatus`; every `[cmdBuf logs]`
entry is printed, and tests A/B/D/F fail on the first one. The Metal 4 cases (F4) commit
`MTL4CommandBuffer`s and read the `MTL4CommitFeedback` error and the `MTLLogState` instead
(a Metal 4 command buffer has no `logs` and no `status`).

Each test runs in a **child process** of the driver, because
`MTL_DEBUG_LAYER_ERROR_MODE=assert` aborts the process on the first validation
error. That way one forbidden configuration cannot hide the rest of the run,
and the abort text lands in the summary table.

| test | question |
|------|----------|
| A  | memoryless depth vs private depth: bit-identical pixels? |
| A2 | 4x MSAA, memoryless colour+depth (`MultisampleResolve`) vs private twin |
| B  | argument-buffer (Tier 2, dynamic index) vs classic bindings, same MSL |
| C  | the four forbidden memoryless/promotion combinations, plus controls |
| D  | zeroed argument buffer: does `[cmdBuf logs]` get an entry? |
| F / F4 | 4x MSAA resolved by the store of the drawing pass (engine-patches/0542) vs Store + a resolve pass of its own (the engine today): byte-identical? (legacy / Metal 4 encoders) |
| F_mrt / F4_mrt | two 4x attachments resolved by the drawing pass's deferred store (0542's run of resolves) vs Store + two resolve passes: both destinations byte-identical? |
| F_cancel / F4_cancel | a resolve target on the descriptor whose deferred store ends `Store`: accepted? |
| F_srgb / F_srgb_mix | an sRGB view attachment resolved in the pass (into an sRGB view / into the linear texture) vs today's linear resolve |
| G_d32 / G_ds / G_ms | engine-patches/0543's form (Metal 4, deferred store `Unknown` → `DontCare` / `MultisampleResolve`, Depth32Float_Stencil8 on both slots, 4x + resolve) vs private: byte-identical? |
| G_d32_res | a memoryless texture in a residency set: accepted? |
| G_usage | memoryless with `RenderTarget \| ShaderRead \| PixelFormatView`: made? |
| H_tex / H_heap / H_read | `setPurgeableState:Empty` on a private texture (own / alone in a placement heap): memory given back? usable after? a GPU read of it? |
| H_free / H_free_heap / H_memless | releasing the private texture; what a memoryless twin costs |

Layout:

```
build.sh            clang + xcrun metal/metallib, nothing else
shaders/quad.metal  one MSL source, compiled -DUSE_AB=0 and -DUSE_AB=1
src/main.m          driver + tests A-F
src/memless_g.m     tests G and H (#included by main.m)
FINDINGS.md         results on the machine this was written on
```

`ORACLE_AB_DEBUG=1` dumps the encoded argument buffer, 8 bytes per resource id.

Results and the conclusions for the engine: see `FINDINGS.md`.
