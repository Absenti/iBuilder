//! The real finisher: `ibuilder_shader::finish` (package F2, `docs/shaders/SHADER-FINISH-RUST.md` section 1) behind [`Finisher`]. Feature `f2-finish`.
use crate::finish::{Finished, Finisher, OwnFacts};
use ibuilder_shader::finish::{
    Ctx, MemShaderInput, Options, Partners, finish_partners, finish_partners_mem, finish_with_locs,
};
use ibuilder_shader::tools::ShaderTools;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;

pub struct RustFinisher {
    ctx: Ctx,
    opts_fp: String,
}

impl RustFinisher {
    /// `profile_dir`: the folder holding `game.tsv` and the tables (the game's own folder, as `shader_device.build` copies it); `pulling`: `DMSH_IOS_PULL`
    pub fn load(
        profile_dir: &Path,
        game_id: &str,
        chain: &str,
        pulling: bool,
    ) -> Result<RustFinisher, String> {
        let opts = Options::ios_source_mode(pulling);
        let opts_fp = format!(
            "{}|{}|{}",
            opts.pulling, opts.chain_metal, opts.chain_compiler
        );
        let ctx = Ctx::load(profile_dir, game_id, chain, opts)?;
        Ok(RustFinisher { ctx, opts_fp })
    }

    pub fn with_lazy_variants(mut self, on: bool) -> Self {
        self.ctx.lazy_variants = on;
        self
    }
}

impl Finisher for RustFinisher {
    fn fingerprint(&self) -> String {
        // the code's own fingerprint is in the cache digest through build.rs; the options (they decide the reflection's compiler fields) are here
        format!("ibuilder_shader::finish / {}", self.opts_fp)
    }

    fn finish(
        &self,
        key: &str,
        work: &Path,
        job: &mut Value,
        c1: &[u8],
        tools: &dyn ShaderTools,
        paired_locs: &dyn Fn(&str) -> Option<BTreeSet<u32>>,
    ) -> Finished {
        let r = finish_with_locs(&self.ctx, key, work, job, c1, tools, paired_locs);
        Finished {
            status: r.status,
            detail: r.detail,
            refl: r.refl,
            outputs: r.outputs,
            ps_locs: r.ps_locs,
            log: r.log,
            final_spv: r.final_spv,
        }
    }

    fn finish_with(
        &self,
        key: &str,
        work: &Path,
        job: &mut Value,
        c1: &[u8],
        tools: &dyn ShaderTools,
        partners: &dyn Partners,
    ) -> Finished {
        let r = finish_partners(&self.ctx, key, work, job, c1, tools, partners);
        Finished {
            status: r.status,
            detail: r.detail,
            refl: r.refl,
            outputs: r.outputs,
            ps_locs: r.ps_locs,
            log: r.log,
            final_spv: r.final_spv,
        }
    }

    fn finish_with_mem(
        &self,
        key: &str,
        work: &Path,
        job: &mut Value,
        c1: &[u8],
        tools: &dyn ShaderTools,
        partners: &dyn Partners,
        mem: MemShaderInput<'_>,
    ) -> Finished {
        let r = finish_partners_mem(&self.ctx, key, work, job, c1, tools, partners, Some(mem));
        Finished {
            status: r.status,
            detail: r.detail,
            refl: r.refl,
            outputs: r.outputs,
            ps_locs: r.ps_locs,
            log: r.log,
            final_spv: r.final_spv,
        }
    }

    fn own_facts(&self, key: &str) -> Option<OwnFacts<'_>> {
        Some(OwnFacts {
            pairs: self.ctx.is_paired(key).then(|| self.ctx.pairs_of(key)),
            bf_want: self.ctx.wants_bf(key),
        })
    }

    fn relabel_reflection(&self, json: &[u8], from: &str, to: &str) -> Option<Vec<u8>> {
        self.ctx.relabel_reflection(json, from, to)
    }

    fn try_direct_air(
        &self,
        key: &str,
        job: &Value,
        c1: &[u8],
        mem: MemShaderInput<'_>,
        need_tables: bool,
        partner_locs: Option<&BTreeSet<u32>>,
    ) -> Option<ibuilder_shader::finish::spv_direct::DirectAirPlan> {
        ibuilder_shader::finish::spv_direct::try_direct_air_plan_with_partners(
            &self.ctx,
            key,
            job,
            c1,
            mem.spv,
            mem.res_json,
            mem.code,
            need_tables,
            partner_locs,
        )
    }
}
