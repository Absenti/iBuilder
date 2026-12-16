// shader-bridge/src/ShaderMemBatch.cs -- zero-disk in-memory batch translator.
//
// Translates a batch of Switch shader jobs from in-memory JSON + code buffers into a packed binary
// blob of SPIR-V + reader.spv + res.json, avoiding all temporary file writes on APFS.
using Ryujinx.Graphics.Shader;
using Ryujinx.Graphics.Shader.Translation;
using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;

namespace HyperCore.ShaderBridge;

public static unsafe class ShaderMemBatch
{
    const int E_ARG = -1;
    const int E_EXCEPTION = -2;

    static byte* DupUtf8(string text)
    {
        if (text == null) return null;
        int n = Encoding.UTF8.GetByteCount(text);
        byte* p = (byte*)NativeMemory.Alloc((nuint)n + 1);
        fixed (char* src = text)
            Encoding.UTF8.GetBytes(src, text.Length, p, n);
        p[n] = 0;
        return p;
    }

    static readonly JsonWriterOptions s_compactWriter = new() { Indented = false };
    [ThreadStatic] static MemoryStream t_ms;
    [ThreadStatic] static MemoryStream t_resMs;

    static void AppendTexOrImages(JsonArray dst, IReadOnlyCollection<TextureDescriptor> list)
    {
        foreach (var t in list)
        {
            var o = new JsonObject
            {
                ["binding"] = t.Binding,
                ["type"] = (int)t.Type,
                ["format"] = t.Format.ToString(),
                ["cbuf_slot"] = t.CbufSlot,
                ["handle"] = t.HandleIndex,
                ["array"] = t.ArrayLength,
                ["separate"] = t.Separate,
                ["flags"] = (int)t.Flags,
            };
            if (t.BufferBias >= 0) o["tbx"] = t.BufferBias;
            if (t.BufferBias >= 0 && (t.Type & SamplerType.Mask) == SamplerType.Texture2D) o["row_bias"] = true;
            if (t.C2SlotArray) o["c2_slots"] = true; // nxnative 100a5f2: a proven c[2]-only dynamic slot array (BindlessElimination.IsC2SlotHandle)
            dst.Add((JsonNode)o);
        }
    }

    [UnmanagedCallersOnly(EntryPoint = "hc_ryujinx_free_blob")]
    public static void FreeBlob(byte* ptr)
    {
        if (ptr != null) NativeMemory.Free(ptr);
    }

    /// Translates `jobsJson` using `codeCount` `(key, codePtr, codeLen)` pairs in RAM.
    /// Output blob format (little-endian):
    ///   u32 record_count
    ///   for each record:
    ///     u16 key_len, key_utf8, u32 spv_len, spv, u32 reader_spv_len, reader_spv, u32 res_json_len, res_json
    /// Returns 0 if all ok, 1 if any job failed, E_ARG / E_EXCEPTION on fatal error.
    [UnmanagedCallersOnly(EntryPoint = "hc_ryujinx_translate_mem")]
    public static int TranslateMem(
        byte* jobsJsonPtr, int jobsJsonLen,
        int codeCount, byte** codeKeysPtr, byte** codeBufsPtr, int* codeLensPtr,
        byte** outBlobPtr, int* outBlobLenPtr, byte** outStderrPtr)
    {
        if (outBlobPtr != null) *outBlobPtr = null;
        if (outBlobLenPtr != null) *outBlobLenPtr = 0;
        if (outStderrPtr != null) *outStderrPtr = null;
        if (jobsJsonPtr == null || jobsJsonLen <= 0 || codeCount < 0 || outBlobPtr == null || outBlobLenPtr == null)
            return E_ARG;
        if (codeCount > 0 && (codeKeysPtr == null || codeBufsPtr == null || codeLensPtr == null))
            return E_ARG;

        var errSb = new StringBuilder();
        try
        {
            var codeMap = new Dictionary<string, byte[]>(codeCount, StringComparer.Ordinal);
            for (int i = 0; i < codeCount; i++)
            {
                string k = Marshal.PtrToStringUTF8((IntPtr)codeKeysPtr[i]);
                if (k == null || codeBufsPtr[i] == null || codeLensPtr[i] < 0) return E_ARG;
                var buf = new byte[codeLensPtr[i]];
                if (codeLensPtr[i] > 0)
                    new ReadOnlySpan<byte>(codeBufsPtr[i], codeLensPtr[i]).CopyTo(buf);
                codeMap[k] = buf;
            }

            var jobs = JsonNode.Parse(new ReadOnlySpan<byte>(jobsJsonPtr, jobsJsonLen))?.AsArray();
            if (jobs == null) return E_ARG;

            var ms = t_ms;
            if (ms == null)
            {
                ms = new MemoryStream(Math.Max(jobs.Count * 16384, 65536));
                t_ms = ms;
            }
            else
            {
                ms.SetLength(0);
            }
            try
            {
            using var bw = new BinaryWriter(ms, Encoding.UTF8, leaveOpen: true);
            bw.Write((uint)0); // placeholder record_count

            uint ok = 0;
            int bad = 0;
            // one stack buffer for the keys of the whole batch: a stackalloc inside the loop grows the frame per job (CA2014)
            Span<byte> keyStack = stackalloc byte[256];
            foreach (JsonNode node in jobs)
            {
                if (node is not JsonObject job) continue;
                string key = (string)job["key"];
                try
                {
                    if (!codeMap.TryGetValue(key, out byte[] code))
                        throw new KeyNotFoundException($"missing code buffer for {key}");

                    // Line for line SwshXlate.Main (dmsh_xlate/Program.cs) with the files replaced by the blob: a field or a branch Main has and this loop does not is a
                    // library the host reads wrong (row_bias: the offset table's second group of a wrapped 1D fetch; rt: no bounds flags, its own context and reflection).
                    // build-shader-bridge.sh refuses a build where a reflection key Main writes is missing here.
                    var acc = new SwshXlate.Accessor(code, job);
                    var flags = TranslationFlags.MetalImageAtomics |
                        (job["rt"] != null ? 0 : TranslationFlags.MetalUniformBounds | TranslationFlags.MetalBufferImageBias | TranslationFlags.MetalStorageBounds) |
                        (job["debug"] is JsonNode dbg && !(bool)dbg ? 0 : TranslationFlags.DebugMode) |
                        ((string)job["stage"] == "cs" ? TranslationFlags.Compute : 0) |
                        ((string)job["stage"] == "cs" && job["mesh_stage"] == null && job["rt"] == null && job["geometry_topology"] == null && job["local"] is JsonArray ? TranslationFlags.MetalFirstStore : 0) |
                        ((string)job["arch"] == "sm86" ? TranslationFlags.Ampere : 0);
                    RayTracingProgram rt = SwshXlate.ReadRayTracingProgram(job["rt"] as JsonObject);
                    TranslatorContext Context(SwshXlate.Accessor accessor) => rt == null
                        ? Translator.CreateContext(0, accessor, new TranslationOptions(TargetLanguage.Spirv, TargetApi.Vulkan, flags))
                        : Translator.CreateRayTracingContext(accessor, new TranslationOptions(TargetLanguage.Spirv, TargetApi.Vulkan, flags), rt);
                    var ctx = Context(acc);
                    bool geometry = job["geometry_topology"] != null;
                    ShaderProgram p = ctx.Translate(geometry);
                    Dictionary<int, SamplerType> imageTypes = null, textureTypes = null;
                    if (acc.ImageQueryGuessed && (imageTypes = acc.ImageTypesOf(p)).Count == 0) imageTypes = null;
                    if ((textureTypes = acc.TextureTypesOf(p)).Count == 0) textureTypes = null;
                    if (imageTypes != null || textureTypes != null)
                    {
                        acc = new SwshXlate.Accessor(code, job, imageTypes, textureTypes);
                        ctx = Context(acc);
                        p = ctx.Translate(geometry);
                    }
                    if (SwshXlate.UsesFloat64(p.BinaryCode))
                    {
                        job["softfloat64"] = true;
                        acc = new SwshXlate.Accessor(code, job, imageTypes, textureTypes);
                        ctx = Context(acc);
                        p = ctx.Translate(geometry);
                        acc.Notes.Add("FP64 lowered to FP32 (DoubleToFloat)");
                    }
                    byte[] readerSpv = null;
                    if (geometry)
                    {
                        // A fresh context: translation mutates the decoded program.
                        var reader = Translator.CreateContext(0, new SwshXlate.Accessor(code, job, imageTypes, textureTypes), new TranslationOptions(TargetLanguage.Spirv, TargetApi.Vulkan, flags));
                        readerSpv = reader.GenerateVertexPassthroughForCompute().BinaryCode;
                    }
                    byte[] spv = VertexCounterLowering.Apply(code, (string)job["stage"], p.BinaryCode, acc.Notes);
                    var res = new JsonObject
                    {
                        ["key"] = key, ["stage"] = (string)job["stage"], ["notes"] = new JsonArray(acc.Notes.ConvertAll(n => (JsonNode)n).ToArray()),
                        ["cbufs"] = new JsonArray(), ["sbufs"] = new JsonArray(), ["textures"] = new JsonArray(), ["images"] = new JsonArray(),
                        ["geometry_stride"] = geometry ? ctx.GetResourceReservations().OutputSizePerInvocation : 0,
                        ["uses_frag_coord"] = p.Info.UsesFragCoord, ["frag_out_map"] = p.Info.FragmentOutputMap,
                    };
                    if (rt != null) res["rt"] = new JsonObject
                    {
                        ["version"] = 1, ["scene_binding"] = RayTracingProgram.SceneBinding,
                        ["parameters_binding"] = RayTracingProgram.ParametersBinding, ["errors_binding"] = RayTracingProgram.ErrorsBinding,
                        ["instance_sbt_binding"] = RayTracingProgram.InstanceSbtBinding,
                        ["parameter_words"] = (RayTracingProgram.MembershipBase + (rt.Entries.Max(e => e.LogicalId) / 32 + 1) + 3) & ~3,
                        ["image_class_base"] = RayTracingProgram.ImageClassBase, ["membership_base"] = RayTracingProgram.MembershipBase,
                        ["local_bytes"] = rt.LocalMemoryBytes, ["local_bias"] = rt.LocalMemoryBias,
                        ["core_offset"] = rt.CoreOffset, ["descriptor_offset"] = rt.DescriptorOffset,
                        ["entries"] = job["rt"]["entries"].DeepClone(),
                    };
                    if (rt != null)
                    {
                        var slots = new JsonObject();
                        foreach (var pair in ctx.GetRayTracingAccelerationSlots())
                            slots[pair.Key.ToString()] = new JsonArray(pair.Value.Select(slot => (JsonNode)JsonValue.Create(slot)).ToArray());
                        res["rt"]["as_slots_by_module"] = slots;
                    }
                    foreach (var b in p.Info.CBuffers) res["cbufs"].AsArray().Add((JsonNode)new JsonObject { ["binding"] = b.Binding, ["slot"] = b.Slot, ["fixed"] = b.FixedSize });
                    foreach (var b in p.Info.SBuffers) res["sbufs"].AsArray().Add((JsonNode)new JsonObject { ["binding"] = b.Binding, ["slot"] = b.Slot, ["cb_slot"] = b.SbCbSlot, ["cb_offset"] = b.SbCbOffset, ["flags"] = (int)b.Flags });
                    AppendTexOrImages(res["textures"].AsArray(), p.Info.Textures);
                    AppendTexOrImages(res["images"].AsArray(), p.Info.Images);
                    if (acc.Fetch1D.Count > 0) { var f1 = new JsonArray(); foreach (int h in acc.Fetch1D) f1.Add((JsonNode)JsonValue.Create(h)); res["fetch1d"] = f1; }
                    if (p.Info.FirstStores.Count > 0)   // nxnative 100a5f2 (bb260083): the first invocation's stores, hoisted by the translator (FirstStoreHoist.cs) for the host to make
                    {
                        var fs = new JsonArray();
                        foreach (var st in p.Info.FirstStores)
                            fs.Add((JsonNode)new JsonObject { ["reg"] = st.Reg, ["word"] = st.Word, ["value"] = st.Value });
                        res["first_store"] = fs;
                    }
                    var resMs = t_resMs;
                    if (resMs == null)
                    {
                        resMs = new MemoryStream(4096);
                        t_resMs = resMs;
                    }
                    else
                    {
                        resMs.SetLength(0);
                    }
                    using (var jw = new Utf8JsonWriter(resMs, s_compactWriter))
                    {
                        res.WriteTo(jw);
                    }
                    int keyByteCount = Encoding.UTF8.GetByteCount(key);
                    if (keyByteCount <= 256)
                    {
                        Span<byte> keyBuf = keyStack.Slice(0, keyByteCount);
                        Encoding.UTF8.GetBytes(key, keyBuf);
                        bw.Write((ushort)keyByteCount);
                        bw.Write(keyBuf);
                    }
                    else
                    {
                        byte[] keyBytes = Encoding.UTF8.GetBytes(key);
                        bw.Write((ushort)keyBytes.Length);
                        bw.Write(keyBytes);
                    }
                    bw.Write((uint)spv.Length);
                    bw.Write(spv);
                    bw.Write((uint)(readerSpv?.Length ?? 0));
                    if (readerSpv != null && readerSpv.Length > 0) bw.Write(readerSpv);
                    int resLen = (int)resMs.Length;
                    bw.Write((uint)resLen);
                    bw.Write(resMs.GetBuffer(), 0, resLen);
                    ok++;
                }
                catch (Exception e)
                {
                    bad++;
                    errSb.AppendLine($"[RED] {key}: {e.GetType().Name}: {e.Message.Split('\n')[0]}");
                }
            }
            bw.Flush();
            int totalLen = (int)ms.Length;
            byte* blob = (byte*)NativeMemory.Alloc((nuint)totalLen);
            ms.GetBuffer().AsSpan(0, totalLen).CopyTo(new Span<byte>(blob, totalLen));
            *(uint*)blob = ok;
            *outBlobPtr = blob;
            *outBlobLenPtr = totalLen;
            if (outStderrPtr != null) *outStderrPtr = DupUtf8(errSb.ToString());
            return bad == 0 ? 0 : 1;
            }
            finally
            {
                if (ms.Capacity > (4 << 20))
                    t_ms = null;
            }
        }
        catch (Exception e)
        {
            errSb.AppendLine($"[RED] translate_mem: {e.GetType().Name}: {e.Message}");
            if (outStderrPtr != null) *outStderrPtr = DupUtf8(errSb.ToString());
            return E_EXCEPTION;
        }
    }
}
