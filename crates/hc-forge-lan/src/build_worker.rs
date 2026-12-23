//! #13 — HyperForge Mac Build Worker (Stage 3 offload + optional `metal-tt` archive).
//!
//! Coordinates remote Stage 3 shader compilation on a Mac host over LAN so the iPhone avoids
//! heavy CPU/battery/thermal load during shader split & AIR `.metallib` generation.

use crate::catalog::sha256_file;
use crate::error::{Error, Result};
use std::fs;
use std::path::{Path, PathBuf};

/// Request sent by an iPhone (or local CLI) to compile a game's Stage 3 shaders on the Mac.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildJobRequest {
    pub title_id: String,
    pub shader_chain: String,
    /// Optional Apple GPU target (e.g. `"apple-gpu-a17pro"`) for `metal-tt` precompiled `.mtl4a`.
    pub metal_tt_gpu: Option<String>,
    /// Optional iOS build string (e.g. `"23A341"`); `.mtl4a` archives are invalidated when this changes.
    pub ios_build: Option<String>,
    /// Opt-in FP16 fragment relaxation (`DM_SHADER_FP16=1`, `ibuilder_shader::fp16_relax`).
    /// Stage 3 applies it when `ibuilder_pipeline::shaderpack::fp16_relax` is on (the app's `shader_fp16_relax`);
    /// keeping it in the request and pack key ensures relaxed and plain packs never collide.
    pub fp16_relax: bool,
}

/// Verified artifact produced by the Mac build worker and ready to stream over HyperForge LAN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildJobResult {
    pub title_id: String,
    pub shader_chain: String,
    pub pack_path: PathBuf,
    pub pack_size: u64,
    pub pack_sha256: [u8; 32],
    pub mtl4a_path: Option<PathBuf>,
}

/// Local Mac worker root holding per-title Stage 3 output packs (`<root>/<TITLE_ID>/b-<chain>.img`).
#[derive(Debug, Clone)]
pub struct BuildWorker {
    root: PathBuf,
}

fn is_safe_path_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

impl BuildWorker {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Expected pack path for `(title_id, shader_chain)` with default build options (`fp16_relax = false`).
    pub fn pack_path(&self, title_id: &str, shader_chain: &str) -> Result<PathBuf> {
        self.pack_path_with_opts(title_id, shader_chain, false)
    }

    /// Expected pack path for `(title_id, shader_chain, fp16_relax)`.
    pub fn pack_path_with_opts(
        &self,
        title_id: &str,
        shader_chain: &str,
        fp16_relax: bool,
    ) -> Result<PathBuf> {
        if title_id.len() != 16 || !title_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Protocol(format!(
                "invalid title_id for build worker: {title_id}"
            )));
        }
        if !is_safe_path_token(shader_chain) {
            return Err(Error::Protocol(format!(
                "invalid shader_chain for build worker: {shader_chain}"
            )));
        }
        let suffix = if fp16_relax { "-fp16" } else { "" };
        Ok(self
            .root
            .join(title_id.to_ascii_uppercase())
            .join(format!("b-{shader_chain}{suffix}.img")))
    }

    /// Expected optional `metal-tt` archive path, keyed by both GPU and iOS build so stale
    /// archives are never served after an iOS update.
    pub fn mtl4a_path(
        &self,
        title_id: &str,
        shader_chain: &str,
        gpu: &str,
        ios_build: &str,
    ) -> Result<PathBuf> {
        self.mtl4a_path_with_opts(title_id, shader_chain, false, gpu, ios_build)
    }

    /// Expected optional `metal-tt` archive path including build-output options (`fp16_relax`).
    pub fn mtl4a_path_with_opts(
        &self,
        title_id: &str,
        shader_chain: &str,
        fp16_relax: bool,
        gpu: &str,
        ios_build: &str,
    ) -> Result<PathBuf> {
        let base = self.pack_path_with_opts(title_id, shader_chain, fp16_relax)?;
        if !is_safe_path_token(gpu) || !is_safe_path_token(ios_build) {
            return Err(Error::Protocol(format!(
                "invalid metal-tt gpu/ios_build token: {gpu} / {ios_build}"
            )));
        }
        let dir = base.parent().unwrap_or(&self.root);
        let suffix = if fp16_relax { "-fp16" } else { "" };
        Ok(dir.join(format!(
            "pso-{shader_chain}{suffix}-{gpu}-{ios_build}.mtl4a"
        )))
    }

    /// Runs `compiler` into a `.tmp` sibling when the pack is missing (or `force = true`),
    /// atomically renames it into place, verifies size & SHA-256, and returns a [`BuildJobResult`].
    pub fn run_or_reuse<F>(
        &self,
        req: &BuildJobRequest,
        force: bool,
        compiler: F,
    ) -> Result<BuildJobResult>
    where
        F: FnOnce(&BuildJobRequest, &Path) -> Result<()>,
    {
        let pack = self.pack_path_with_opts(&req.title_id, &req.shader_chain, req.fp16_relax)?;
        if let Some(parent) = pack.parent() {
            fs::create_dir_all(parent)?;
        }
        if force || !pack.exists() {
            static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let tmp = pack.with_extension(format!("img.tmp-{}-{seq}", std::process::id()));
            let _ = fs::remove_file(&tmp);
            if let Err(e) = compiler(req, &tmp) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            if let Err(e) = fs::rename(&tmp, &pack) {
                let _ = fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
        let meta = fs::metadata(&pack)?;
        let hash = sha256_file(&pack)?;
        let mtl4a = match (&req.metal_tt_gpu, &req.ios_build) {
            (Some(gpu), Some(ios)) => {
                let p = self.mtl4a_path_with_opts(
                    &req.title_id,
                    &req.shader_chain,
                    req.fp16_relax,
                    gpu,
                    ios,
                )?;
                p.exists().then_some(p)
            }
            _ => None,
        };
        Ok(BuildJobResult {
            title_id: req.title_id.to_ascii_uppercase(),
            shader_chain: req.shader_chain.clone(),
            pack_path: pack,
            pack_size: meta.len(),
            pack_sha256: hash,
            mtl4a_path: mtl4a,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_builds_verifies_and_reuses_pack() {
        let root =
            std::env::temp_dir().join(format!("ibuilder-forge-worker-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let worker = BuildWorker::new(&root);
        let req = BuildJobRequest {
            title_id: "0100abcd00001000".into(),
            shader_chain: "1c374d88f11f".into(),
            metal_tt_gpu: Some("a17pro".into()),
            ios_build: Some("23A341".into()),
            fp16_relax: false,
        };

        let mut runs = 0usize;
        let res1 = worker
            .run_or_reuse(&req, false, |_r, out| {
                runs += 1;
                fs::write(out, b"compiled-shader-pack")?;
                Ok(())
            })
            .unwrap();
        assert_eq!(runs, 1);
        assert_eq!(res1.pack_size, 20);
        assert!(res1.mtl4a_path.is_none());

        // Second call reuses the built pack without re-invoking compiler.
        let res2 = worker
            .run_or_reuse(&req, false, |_r, _out| {
                runs += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(runs, 1);
        assert_eq!(res1.pack_sha256, res2.pack_sha256);

        // Toggling fp16_relax uses a distinct pack path and does not reuse the non-fp16 pack.
        let req_fp16 = BuildJobRequest {
            fp16_relax: true,
            ..req.clone()
        };
        let res_fp16 = worker
            .run_or_reuse(&req_fp16, false, |_r, out| {
                runs += 1;
                fs::write(out, b"compiled-shader-pack-fp16")?;
                Ok(())
            })
            .unwrap();
        assert_eq!(runs, 2);
        assert_ne!(res1.pack_path, res_fp16.pack_path);
        assert!(res_fp16.pack_path.ends_with("b-1c374d88f11f-fp16.img"));
        assert_ne!(res1.pack_sha256, res_fp16.pack_sha256);

        // Second fp16_relax call reuses the fp16 pack.
        let res_fp16_2 = worker
            .run_or_reuse(&req_fp16, false, |_r, _out| {
                runs += 1;
                Ok(())
            })
            .unwrap();
        assert_eq!(runs, 2);
        assert_eq!(res_fp16.pack_sha256, res_fp16_2.pack_sha256);

        // Invalid title_id and path-traversal tokens rejected.
        let bad = BuildJobRequest {
            title_id: "../evil".into(),
            ..req.clone()
        };
        assert!(worker.run_or_reuse(&bad, false, |_, _| Ok(())).is_err());
        let bad_chain = BuildJobRequest {
            shader_chain: "../evil".into(),
            ..req.clone()
        };
        assert!(
            worker
                .run_or_reuse(&bad_chain, false, |_, _| Ok(()))
                .is_err()
        );
        let bad_gpu = BuildJobRequest {
            metal_tt_gpu: Some("../gpu".into()),
            ..req
        };
        assert!(worker.run_or_reuse(&bad_gpu, false, |_, _| Ok(())).is_err());

        let _ = fs::remove_dir_all(&root);
    }
}
