//! The post-rewrite chain (`tools/shader_post.py post_rewrites` = `dmsh_build.py finish()` between spirv-cross and the compile), for ps / vs / cs.
//!
//! Order and conditions are those of `finish()` (nxnative 2b67b381, dmsh_build.py l.885-1050: since 34a7b06, `discard_outputs` after `blend_zero` and the `main0_early` entry point). Every step of the Python for these stages is ported except `hmma_msl`, which
//! returns `Unported` for a shader that defines the HMMA helper (see `hmma.rs`). The Metal compiler workarounds (`dmsh_metalwa.apply`) run for ps and cs (task / mesh shaders
//! included) after `blend_zero`; a hull shader takes them after its tessellation rewrite (`finish::mod`), a vertex or domain shader never.
use crate::fsuint::fs_uint;
use crate::{
    PostError, ampere, bit0, blend, border, cs, guards, hmma, metalwa, pervertex, pool, side,
    steps, utest, vs, wide, zsnap,
};
use std::borrow::Cow;
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Stage {
    #[default]
    Ps,
    Vs,
    Cs,
    Hs,
    Ds,
    Other(String),
}
impl Stage {
    pub fn parse(s: &str) -> Stage {
        match s {
            "ps" => Stage::Ps,
            "vs" => Stage::Vs,
            "cs" => Stage::Cs,
            "hs" => Stage::Hs,
            "ds" => Stage::Ds,
            o => Stage::Other(o.to_string()),
        }
    }
}

#[derive(Default)]
pub struct Job<'a> {
    pub stage: Stage,
    /// the compute thread group `[x, y, z]` of the answer table
    pub local: Option<Vec<i64>>,
    /// `bool(j.get('tf'))`: a transform feedback layout is present. When true the layout itself must be in `tf` (a vertex shader that has none gets no capture entry point: `Unported`)
    pub has_tf: bool,
    /// `j['tf']`: the four feedback streams, as `dmsh_build.tf_layout` returns them (`tf::tf_layout`)
    pub tf: Option<&'a serde_json::Value>,
    /// `PAIRS.get(key)` non-empty: the `user(locnN)` numbers the paired pixel shaders' MSL reads (None: the vertex shader has no pairs)
    pub partner_locs: Option<&'a BTreeSet<u32>>,
    /// the translator's answer json (`<key>.res.json`), read by the vertex shaders' reflection (`rw` of storage buffers)
    pub res: Option<&'a serde_json::Value>,
    /// a task or mesh shader (a job with `mesh_stage`; its stage is `cs`): the compute tail of `finish()` (`tg_spill`, `max_threads`) does not run, `dmsh_meshstage.to_stage` replaces it
    pub mesh: bool,
    /// `bool(j.get('early_killer'))` (upstream 1ac400bca): flagged colour-writing pixel shader that may discard; kept late on `main0` with a `main0_early` read-only variant unless
    /// `pool::fragment_stores` finds shader-owned memory writes (in which case `main0` gets `[[early_fragment_tests]]` directly)
    pub early_killer: bool,
}

#[derive(Debug, Default, Clone)]
pub struct PostOut {
    /// the text `finish()` writes to `<key>.metal` (and the library's `_b.metal`): with the extra entry points
    pub out: String,
    /// the source the reflection reads (`src` of `finish()` after the chain, before the extra entry points): None when it is `out` itself (cs; a pixel shader without a shared body)
    /// vertex shader: main0 only, with the GL depth rewrite (`vs_depth`'s first result); pixel shader with a shared body: `main0` as it was before `dm_body_main0`
    pub analysis: Option<String>,
    /// vertex shader: `out[..plain_len]` is `plain` (the source without the layer entry points, which a library that does not build falls back to)
    pub plain_len: Option<usize>,
    pub blend_zero: u32,
    pub fs_uint: bool,
    pub shared_body: bool,
    pub vs_pad: Vec<u32>,
    pub entry_discard: bool,
    pub layer_entry: bool,
    /// vs_layer_entry's `{'loc', 'comp'}` (the reflection's `layer_from`)
    pub layer_from: Option<(u32, char)>,
    /// vertex shader: `vs_viewport_mask` lowered a draw-uniform viewport mask (the reflection's `viewport_mask`)
    pub viewport_mask: bool,
    /// pixel shader: the typed-output entry point holds the alpha test / the logic operation / dual-source blending (`dmsh_entry.typed_ops`: the reflection's
    /// `entry_u_alpha` / `entry_u_logic` / `entry_u_dual` / `entry_u_depth`)
    pub typed: crate::fsuint::TypedOps,
    /// pixel shader: the `[[early_fragment_tests]]` entry point `main0_early` was added (nxnative 2b67b381 `dmsh_reflect.pool_early_variant` and upstream 1ac400bca `early_killer`):
    /// `Some("standard")` or `Some("read_only")` (the reflection's `entry_early`, and `early_read_only` for the second)
    pub early: Option<&'static str>,
    /// pixel shader: `early_killer` was promoted back to `[[early_fragment_tests]]` on `main0` because `pool::fragment_stores` found shader-owned writes
    pub early_killer_promoted: bool,
    /// compute: tg_spill's bytes per workgroup (0: unchanged)
    pub tg_spill: u64,
    /// compute: compute_loops' contained loops (the reflection's `loop_sites`)
    pub loop_sites: Vec<cs::LoopSite>,
}

impl PostError {
    /// the `status` string `dmsh_build.finish()` returns when it catches this failure (what the build log and the summary print); "exception" for a Python exception `finish()` does not
    /// catch (SystemExit / ValueError out of a step that has no handler: the build itself stops there)
    pub fn status(&self) -> &'static str {
        match self {
            PostError::Unported(_) => "unported",
            PostError::Failed { step, .. } => match *step {
                "check_msl" => "image atomic MSL failed",
                "vs_viewport_mask" => "vertex viewport mask failed",
                "per_vertex" => "per-vertex input rewrite failed",
                "select_guards" => "uniform bounds rewrite failed",
                "float_add_msl" => "float atomic add rewrite failed",
                "metalwa" => "metal workaround rewrite failed",
                "gather_offsets" => "gather offsets rewrite failed",
                "hmma_msl" => "HMMA rewrite failed",
                "shared_store_msl" => "shared store rewrite failed",
                "pool_arrays" => "pool rewrite failed",
                "uniform_tests" => "uniform tests rewrite failed",
                "sb_fits" => "storage bounds specialization failed",
                "tg_spill" => "shared memory rewrite failed",
                "compute_loops" => "compute loop containment failed",
                _ => "exception",
            },
        }
    }
}

macro_rules! step {
    ($cur:ident, $e:expr) => {{
        let n: Option<String> = match $e {
            Cow::Owned(o) => Some(o),
            Cow::Borrowed(_) => None,
        };
        if let Some(o) = n {
            $cur = Cow::Owned(o);
        }
    }};
}

/// `dmsh_metalwa.apply(src)[0]` as a step: the Python's ValueError is the build's `metal workaround rewrite failed`
pub fn metalwa_step(src: &str) -> Result<Cow<'_, str>, PostError> {
    match metalwa::apply(src) {
        Ok((Some(t), _)) => Ok(Cow::Owned(t)),
        Ok((None, _)) => Ok(Cow::Borrowed(src)),
        Err(e) => Err(crate::failed("metalwa", e)),
    }
}

/// `dmsh_chain.storage_constant_mode()`: DMSH_SCONST, default `fp`; another value gives another chain id, which the host does not load
pub const STORAGE_CONSTANT_MODE: &str = "fp";

pub fn post_rewrites(src: &str, job: &Job) -> Result<PostOut, PostError> {
    if let Stage::Other(_) = job.stage {
        return Err(PostError::Unported("stage"));
    }
    let ps = job.stage == Stage::Ps;
    let mut cur: Cow<str> = Cow::Borrowed(src);
    step!(cur, steps::check_msl(&cur)?);
    if ps {
        step!(cur, pervertex::per_vertex(&cur)?);
    }
    step!(cur, steps::precise(&cur));
    step!(cur, bit0::bit0_mask(&cur));
    step!(cur, steps::const_subgroup_shuffle(&cur));
    step!(cur, steps::storage_subword_msl(&cur));
    step!(cur, guards::select_guards(&cur)?);
    step!(cur, ampere::mul_extended(&cur));
    step!(cur, ampere::float_add_msl(&cur)?);
    step!(cur, ampere::gather_offsets(&cur)?);
    step!(cur, steps::ldsm_barriers(&cur));
    step!(cur, hmma::hmma_msl(&cur)?);
    step!(cur, ampere::shared_store_msl(&cur)?);
    step!(cur, pool::pool_arrays(&cur)?);
    step!(cur, wide::wide_loads(&cur));
    if let Some(res) = job.res {
        // the storage buffers the translator found read-only, by their MSL number (binding order), the raw pool table left out
        let mut sb: Vec<&serde_json::Value> = res
            .get("sbufs")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        sb.sort_by_key(|b| b.get("binding").and_then(|x| x.as_i64()).unwrap_or(0));
        let read_only: std::collections::HashSet<u32> = sb
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.get("flags").and_then(|x| x.as_i64()).unwrap_or(0) & 1 == 0
                    && b.get("cb_slot").and_then(|x| x.as_i64())
                        != Some(crate::finish::abi::GMEM_MAP_CB_SLOT)
            })
            .map(|(i, _)| i as u32)
            .collect();
        step!(
            cur,
            wide::constant_reads(&cur, &read_only, STORAGE_CONSTANT_MODE)
        );
    }
    step!(cur, steps::tg_fence(&cur)?);
    step!(cur, border::border_emu(&cur)?);
    if ps {
        let (n, _) = zsnap::frag_z_snap(&cur);
        step!(cur, n);
    }
    step!(cur, utest::uniform_tests(&cur)?);
    if let Some(res) = job.res {
        let bounded_sbufs: Vec<&serde_json::Value> = res
            .get("sbufs")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter(|b| b.get("flags").and_then(|x| x.as_i64()).unwrap_or(0) & 2 != 0)
            .collect();
        if !bounded_sbufs.is_empty()
            && bounded_sbufs
                .iter()
                .all(|b| b.get("cb_slot").and_then(|x| x.as_i64()) == Some(0))
        {
            step!(cur, guards::sb_fits(&cur)?);
        }
    }
    let mut blend0 = 0;
    if ps {
        let (n, k) = blend::blend_zero(&cur)?;
        blend0 = k;
        step!(cur, n);
        let (n, _) = blend::discard_outputs(&cur);
        step!(cur, n);
        // 100a5f2 (abc92036) + 3348825dc (#4513): top-level conditional discards unified / loop-wrapped, after discard_outputs (see blend::discard_unify)
        let (n, _) = blend::discard_unify(&cur);
        step!(cur, n);
        // b8b5b5f32 (#4235): defer post-discard output writes to one end-of-main0 discard (see blend::discard_late)
        let (n, _) = blend::discard_late(&cur);
        step!(cur, n);
    }
    let mut res = PostOut {
        blend_zero: blend0,
        ..Default::default()
    };
    // Metal GPU compiler workarounds (KK3 ballots behind DMSH_MWA_FC, KK9 loop breaks), before mesh wrapping, compute_loops and shared_body; a hull shader's after its
    // tessellation rewrite (finish::mod), never a vertex or domain shader's
    if matches!(job.stage, Stage::Ps | Stage::Cs) {
        step!(cur, metalwa_step(&cur)?);
    }
    match job.stage {
        Stage::Cs if job.mesh => res.out = cur.into_owned(),
        Stage::Hs | Stage::Ds => res.out = cur.into_owned(),
        Stage::Cs => {
            let local = job.local.as_deref();
            // 100a5f2 (bb260083): the first invocation's stores are the translator's (`res['first_store']`, finish::mod), no longer a rewrite of the MSL
            let (s, spill) = cs::tg_spill(&cur)?;
            res.tg_spill = spill;
            let (s, sites) = cs::compute_loops(&s)?;
            res.loop_sites = sites;
            let mut text = s;
            if let Cow::Owned(o) = steps::max_threads(&text, local) {
                text = o;
            }
            if let Cow::Owned(o) = steps::raw_noinline(&text, "cs") {
                text = o;
            }
            if let Cow::Owned(o) = steps::raw_cache_by_value(&text) {
                text = o;
            }
            // nxnative fed17fe7 (100a5f2), updated in 12809b7d: sparse storage helpers plain `static` + dm_sparse_off gate
            if let Cow::Owned(o) = steps::sparse_storage_inline(&text, "cs") {
                text = o;
            }
            res.out = text;
        }
        Stage::Vs => {
            step!(cur, steps::raw_noinline(&cur, "vs"));
            step!(cur, steps::raw_cache_by_value(&cur));
            step!(cur, steps::sparse_storage_inline(&cur, "vs"));
            let mut s = vs::vs_init(&cur);
            s = vs::vs_layer(s)?;
            s = vs::vs_base_instance(&s);
            if let Some(partner) = job.partner_locs {
                let (n, pad) = vs::vs_pad(&s, partner);
                s = n;
                res.vs_pad = pad;
            }
            let Some(answer) = job.res else {
                return Err(PostError::Unported(
                    "vs_writes without the translator's answer json",
                ));
            };
            let e = vs::vertex_entries(&s, answer, job.has_tf, job.tf)?;
            res.entry_discard = e.discard;
            res.viewport_mask = e.viewport_mask;
            res.plain_len = Some(e.plain_len);
            res.layer_entry = e.layer_from.is_some();
            res.layer_from = e.layer_from;
            res.out = e.full;
            res.analysis = Some(e.single);
        }
        Stage::Ps => {
            step!(cur, steps::raw_noinline(&cur, "ps"));
            step!(cur, steps::raw_cache_by_value(&cur));
            step!(cur, steps::sparse_storage_inline(&cur, "ps"));
            let mut early_killer = job.early_killer;
            // upstream 1ac400bca: a flagged colour-writing pixel killer with its own memory stores must not run for hidden fragments: promote main0 to [[early_fragment_tests]]
            if early_killer
                && pool::fragment_stores(&cur)
                && let Ok(Some(e)) = side::entry(&cur, "main0")
                && e.attr.is_empty()
            {
                let mut promoted = String::with_capacity(cur.len() + 25);
                promoted.push_str(&cur[..e.start]);
                promoted.push_str("[[early_fragment_tests]] ");
                promoted.push_str(&cur[e.start..]);
                cur = Cow::Owned(promoted);
                early_killer = false;
                res.early_killer_promoted = true;
            }
            let fu = fs_uint(&cur);
            // nxnative 2b67b381 (dmsh_build.py finish) + upstream 1ac400bca (early_killer): a fragment shader whose only store is the host's pool read mark (or a flagged colour-writing
            // pixel killer without stores of its own) gets a `[[early_fragment_tests]]` twin of main0, `main0_early`, calling the shared body; discarding shaders get it as `read_only`
            let early = pool::pool_early_variant(&cur).or_else(|| {
                (early_killer && !cur.contains("[[early_fragment_tests]]")).then_some("read_only")
            });
            let shared = if fu.is_some() || early.is_some() {
                side::shared_body(&cur)
            } else {
                None
            };
            // `if shared and early: e = dmsh_side.entry(src, 'main0'); if e and not e['attr']: early_src = dmsh_side.calling({**e, 'attr': '[[early_fragment_tests]] '},
            // 'main0_early', e['ret'], 'return out;')` (entry cannot fail here: shared_body read main0 already)
            let early_src = match (&shared, early) {
                (Some(_), Some(_)) => match side::entry(&cur, "main0") {
                    Ok(Some(e)) if e.attr.is_empty() => {
                        let at = side::Entry {
                            attr: "[[early_fragment_tests]] ".into(),
                            ..e.clone()
                        };
                        side::calling(&at, "main0_early", &e.ret, "return out;")
                    }
                    _ => String::new(),
                },
                _ => String::new(),
            };
            // `if shared and (fu or early_src): plain = src; write(shared + (fu or '') + early_src)`, else fu = None
            match shared {
                Some(mut sh) if fu.is_some() || !early_src.is_empty() => {
                    if let Some(u) = &fu {
                        res.fs_uint = true;
                        res.typed = crate::fsuint::typed_ops(u);
                        sh.push_str(u);
                    }
                    if !early_src.is_empty() {
                        res.early = early;
                        sh.push_str(&early_src);
                    }
                    res.shared_body = true;
                    res.analysis = Some(cur.into_owned());
                    res.out = sh;
                }
                _ => res.out = cur.into_owned(),
            }
        }
        Stage::Other(_) => unreachable!(),
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_killer_emits_read_only_variant_unless_shader_stores_memory() {
        let plain = concat!(
            "#include <metal_stdlib>\nusing namespace metal;\n",
            "struct main0_out\n{\n    float4 o [[color(0)]];\n};\n",
            "fragment main0_out main0(float4 p [[position]])\n{\n",
            "    main0_out out = {};\n",
            "    if (p.x < 0.0)\n    {\n        discard_fragment();\n    }\n",
            "    out.o = float4(1.0);\n",
            "    return out;\n}\n",
        );
        let res = serde_json::json!({"notes": [], "sbufs": []});
        let jb = Job {
            stage: Stage::Ps,
            res: Some(&res),
            early_killer: true,
            ..Default::default()
        };
        let out = post_rewrites(plain, &jb).unwrap();
        assert!(!out.early_killer_promoted);
        assert_eq!(out.early, Some("read_only"));
        assert!(
            out.out
                .contains("[[early_fragment_tests]] fragment main0_out main0_early(")
        );
        assert!(
            !out.analysis
                .as_deref()
                .unwrap()
                .contains("[[early_fragment_tests]]")
        );

        // With shader-owned memory writes: promote main0 directly instead of emitting main0_early
        let storing = concat!(
            "#include <metal_stdlib>\nusing namespace metal;\n",
            "struct main0_out\n{\n    float4 o [[color(0)]];\n};\n",
            "fragment main0_out main0(device uint* buf [[buffer(0)]], float4 p [[position]])\n{\n",
            "    main0_out out = {};\n",
            "    if (p.x < 0.0)\n    {\n        discard_fragment();\n    }\n",
            "    buf[0] = 1u;\n",
            "    out.o = float4(1.0);\n",
            "    return out;\n}\n",
        );
        let out = post_rewrites(storing, &jb).unwrap();
        assert!(out.early_killer_promoted);
        assert_eq!(out.early, None);
        assert!(
            out.out
                .contains("[[early_fragment_tests]] fragment main0_out main0(")
        );
        assert!(!out.out.contains("main0_early"));
    }
}
