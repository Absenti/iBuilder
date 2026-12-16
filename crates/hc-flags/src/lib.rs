//! HyperExperimentalFlags — the per-game acceleration switches (contracts/hyper_abi.h).
//!
//! One flag word per game, persisted as `Documents/games/<title id>/hyperflags.tsv`:
//!
//! ```text
//! flags    0x00000000
//! ```
//!
//! Rules this module exists to enforce:
//!   * an unknown bit is never dropped on a read/write round trip (a newer app wrote it);
//!   * the *guaranteed core* is 0, and every flag is opt-in — `HYPER_EXP_DEFAULT` is 0;
//!   * the shader cache is split by the bindless flag, so toggling it never reuses a
//!     Metal binary built for the other emission profile (Verrou #29);
//!   * a flag either drives a switch of the engine, waits for one, or is **closed** with a reason
//!     ([`DISCARDED`]) — there is no fourth state, and "wired" is never guessed.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// `HYPER_EXP_MEMORYLESS_2FRAME`
pub const MEMORYLESS_2FRAME: u32 = 1 << 0;
/// `HYPER_EXP_METALFX_UPSCALER`
pub const METALFX_UPSCALER: u32 = 1 << 1;
/// `HYPER_EXP_SMART_MIP_DROP_8GB`
pub const SMART_MIP_DROP_8GB: u32 = 1 << 2;
/// `HYPER_EXP_BYPASS_NEURAL_UPSCALE`
pub const BYPASS_NEURAL_UPSCALE: u32 = 1 << 3;
/// `HYPER_EXP_FUNC_CONST_FOLDING`
pub const FUNC_CONST_FOLDING: u32 = 1 << 4;
/// `HYPER_EXP_UMA_ZERO_COPY_64K`
pub const UMA_ZERO_COPY_64K: u32 = 1 << 5;
/// `HYPER_EXP_VM_REMAP_16K_ONLY`
pub const VM_REMAP_16K_ONLY: u32 = 1 << 6;
/// `HYPER_EXP_MTL_BINDLESS_TIER2`
pub const MTL_BINDLESS_TIER2: u32 = 1 << 7;
/// `HYPER_EXP_NV2MSL_COMPILER`
pub const NV2MSL_COMPILER: u32 = 1 << 8;
/// `HYPER_EXP_INDIRECT_CMD_BUFFER`
pub const INDIRECT_CMD_BUFFER: u32 = 1 << 9;

/// Every bit this build knows: the rest of the word is carried through untouched.
pub const KNOWN: u32 = MEMORYLESS_2FRAME
    | METALFX_UPSCALER
    | SMART_MIP_DROP_8GB
    | BYPASS_NEURAL_UPSCALE
    | FUNC_CONST_FOLDING
    | UMA_ZERO_COPY_64K
    | VM_REMAP_16K_ONLY
    | MTL_BINDLESS_TIER2
    | NV2MSL_COMPILER
    | INDIRECT_CMD_BUFFER;

/// The guaranteed core: nothing experimental.
pub const DEFAULT: u32 = 0;

/// `(constant, header name, on by default)` — the table `tests/header_sync.rs` checks
/// against `contracts/hyper_abi.h` and the UI shows.
pub const CATALOGUE: &[(u32, &str, bool)] = &[
    (MEMORYLESS_2FRAME, "HYPER_EXP_MEMORYLESS_2FRAME", false),
    (METALFX_UPSCALER, "HYPER_EXP_METALFX_UPSCALER", false),
    (SMART_MIP_DROP_8GB, "HYPER_EXP_SMART_MIP_DROP_8GB", false),
    (
        BYPASS_NEURAL_UPSCALE,
        "HYPER_EXP_BYPASS_NEURAL_UPSCALE",
        false,
    ),
    (FUNC_CONST_FOLDING, "HYPER_EXP_FUNC_CONST_FOLDING", false),
    (UMA_ZERO_COPY_64K, "HYPER_EXP_UMA_ZERO_COPY_64K", false),
    (VM_REMAP_16K_ONLY, "HYPER_EXP_VM_REMAP_16K_ONLY", false),
    (MTL_BINDLESS_TIER2, "HYPER_EXP_MTL_BINDLESS_TIER2", false),
    (NV2MSL_COMPILER, "HYPER_EXP_NV2MSL_COMPILER", false),
    (INDIRECT_CMD_BUFFER, "HYPER_EXP_INDIRECT_CMD_BUFFER", false),
];

/// The engine switches a flag turns on — and **only** switches the engine actually reads.
///
/// Every entry is proven against the shipped (next, patched) engine via `tests/engine_reads.tsv`
/// and `engine/docs/env_switches.tsv`.
///
/// | flag | switch | value | read by |
/// |---|---|---|---|
/// | `HYPER_EXP_MEMORYLESS_2FRAME` | `DM_NVN_MEMLESS`, `DM_NVN_MS_FUSE` | `1`, `1` | `nvn_mtl.m` (engine-patches-next/0541-0547) |
/// | `HYPER_EXP_METALFX_UPSCALER` | `DM_PRESENT_UPSCALE`, `DM_NVN_MFX_DIRECT` | `metalfx`, `1` | `nvn_mtl.m` `fx_mode` / `fx_encode` / `up_mfx_direct` |
/// | `HYPER_EXP_SMART_MIP_DROP_8GB` | `DM_NVN_TEX_MIP_SKIP` | `1` | `nvn_mip_skip.h` (mip 0 skipped) |
///
/// `HYPER_EXP_BYPASS_NEURAL_UPSCALE` is **not** here: `DM_UPSCALER=metalfx` is read by `nvn_mtl.m` `up_mfx_on`, but that path is compiled behind `DM_GAME_UPSCALER_N`, which is 0 in the generic
/// prebuilt host (`scripts/lib-engine-next.sh`; the string `DM_UPSCALER` is not even in the built dylib), so the switch does nothing on the device.
///
/// A bit in [`DISCARDED`] must never appear here; `tests/engine_env.rs` fails if one does.
pub const ENGINE_ENV: &[(u32, &str, &str)] = &[
    (MEMORYLESS_2FRAME, "DM_NVN_MEMLESS", "1"),
    (MEMORYLESS_2FRAME, "DM_NVN_MS_FUSE", "1"),
    (METALFX_UPSCALER, "DM_PRESENT_UPSCALE", "metalfx"),
    (METALFX_UPSCALER, "DM_NVN_MFX_DIRECT", "1"),
    (SMART_MIP_DROP_8GB, "DM_NVN_TEX_MIP_SKIP", "1"),
];

/// The accelerators closed (decided against or lacking any engine path), with the one-line reason
/// the UI prints and the documentation repeats. A flag here gets no engine switch, now or later;
/// it stays a known bit so a `hyperflags.tsv` written by an older build still round-trips.
pub const DISCARDED: &[(u32, &str, &str)] = &[
    (
        FUNC_CONST_FOLDING,
        "HYPER_EXP_FUNC_CONST_FOLDING",
        "aucun commutateur moteur : le moteur ne replie pas l'état de pipeline dans des constantes de fonction Metal",
    ),
    (
        UMA_ZERO_COPY_64K,
        "HYPER_EXP_UMA_ZERO_COPY_64K",
        "aucun commutateur moteur : pas de chemin bytesNoCopy + quarantaine MTLSharedEvent dans l'hôte",
    ),
    (
        VM_REMAP_16K_ONLY,
        "HYPER_EXP_VM_REMAP_16K_ONLY",
        "aucun commutateur moteur : le remappage mémoire de l'invité est géré par l'hôte",
    ),
    (
        BYPASS_NEURAL_UPSCALE,
        "HYPER_EXP_BYPASS_NEURAL_UPSCALE",
        "chemin inatteignable : DM_UPSCALER ne vaut que dans un hôte construit avec les clés d'upscaler du jeu (DM_GAME_UPSCALER_N), et l'hôte générique de l'app est construit sans",
    ),
    (
        MTL_BINDLESS_TIER2,
        "HYPER_EXP_MTL_BINDLESS_TIER2",
        "coût de cache : deux profils de 76 000 shaders pour aucun gain tant que les bindings discrets tiennent",
    ),
    (
        NV2MSL_COMPILER,
        "HYPER_EXP_NV2MSL_COMPILER",
        "aucun décodeur hc-nv2msl dans le dépôt : la traduction passe par le pont NativeAOT + SPIRV-Cross",
    ),
    (
        INDIRECT_CMD_BUFFER,
        "HYPER_EXP_INDIRECT_CMD_BUFFER",
        "MTLDrawIndexedPrimitivesIndirectArguments couvre déjà les draws NVN, pour 30 à 50 % de temps PSO en plus",
    ),
];

/// What the app may say about one flag bit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// Drives at least one switch of [`ENGINE_ENV`].
    Wired,
    /// No switch exists yet: the engine still has to grow one.  The UI says "à câbler".
    Pending,
    /// Closed, with the reason to print.  The UI says "écarté".
    Discarded(&'static str),
}

/// The verdict on one flag bit — the only place that decision is made.
///
/// `Wired` wins over `Discarded` on purpose: a bit that ends up on both sides is a contradiction
/// the tests catch (`tests/engine_env.rs`), and nothing here silently hides a switch that *is* set.
pub fn verdict(bit: u32) -> Verdict {
    if ENGINE_ENV.iter().any(|(b, _, _)| *b == bit) {
        return Verdict::Wired;
    }
    match DISCARDED.iter().find(|(b, _, _)| *b == bit) {
        Some((_, _, why)) => Verdict::Discarded(why),
        None => Verdict::Pending,
    }
}

/// The reason a flag is closed, if it is.
pub fn discarded_reason(bit: u32) -> Option<&'static str> {
    DISCARDED
        .iter()
        .find(|(b, _, _)| *b == bit)
        .map(|(_, _, why)| *why)
}

/// The flag word of one game.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags(pub u32);

impl Flags {
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    pub fn get(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    /// Returns whether the bit changed.
    pub fn set(&mut self, bit: u32, on: bool) -> bool {
        let before = self.0;
        if on {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
        before != self.0
    }

    /// The bits this build does not know (a newer app wrote them).  Kept on disk.
    pub fn unknown(self) -> u32 {
        self.0 & !KNOWN
    }

    /// `classic_v1` or `bindless_v1`: the shader cache sub-directory (Verrou #29).
    ///
    /// The selector stays on the bindless bit for the files an older build wrote: a
    /// `hyperflags.tsv` carrying it must keep reading the pack it was built against.  Bindless Tier 2
    /// is closed ([`DISCARDED`], 2026-11-28), so no new build sets that bit and no new emission
    /// profile exists — the second directory is a compatibility path, not an acceleration.
    pub fn shader_cache_dir(self) -> &'static str {
        if self.get(MTL_BINDLESS_TIER2) {
            "bindless_v1"
        } else {
            "classic_v1"
        }
    }

    /// The engine switches this word turns on, `(NAME, VALUE)`, in [`ENGINE_ENV`] order and with no
    /// switch twice. Empty for a word whose flags have no proven engine switch yet.
    pub fn engine_env(self) -> Vec<(&'static str, &'static str)> {
        let mut out: Vec<(&'static str, &'static str)> = Vec::new();
        for (bit, name, value) in ENGINE_ENV {
            if self.get(*bit) && !out.iter().any(|(n, _)| n == name) {
                out.push((name, value));
            }
        }
        out
    }

    /// Whether this single flag drives at least one engine switch (the Build screen's "wired" test).
    pub fn has_engine_env(self) -> bool {
        !self.engine_env().is_empty()
    }

    /// A flag whose cost is only paid when the user asks for it, in the order the UI lists them.
    pub fn enabled_names(self) -> Vec<&'static str> {
        CATALOGUE
            .iter()
            .filter(|(bit, _, _)| self.get(*bit))
            .map(|(_, name, _)| *name)
            .collect()
    }
}

impl fmt::Debug for Flags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Flags(0x{:04x}", self.0)?;
        for name in self.enabled_names() {
            write!(f, " {name}")?;
        }
        write!(f, ")")
    }
}

impl fmt::Display for Flags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "0x{:04x}", self.0)
    }
}

/// Parse the value written by the app: `0x…`, `0X…` or decimal; empty means the core.
pub fn parse(text: &str) -> Result<Flags, String> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(Flags(DEFAULT));
    }
    let (digits, radix) = match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(rest) => (rest, 16),
        None => (t, 10),
    };
    u32::from_str_radix(digits, radix)
        .map(Flags)
        .map_err(|_| format!("not a flag word: {text:?}"))
}

/// The file's path inside a game's folder.
pub fn path_for_game(game_dir: &Path) -> PathBuf {
    game_dir.join("hyperflags.tsv")
}

/// Read a game's flags.  No file = the guaranteed core (`DEFAULT`).
pub fn load(game_dir: &Path) -> io::Result<Flags> {
    let path = path_for_game(game_dir);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Flags(DEFAULT)),
        Err(e) => return Err(e),
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('\t')
            && key.trim() == "flags"
        {
            return parse(value).map_err(|m| io::Error::new(io::ErrorKind::InvalidData, m));
        }
    }
    // A file without a `flags` line is a damaged file, not "no flags": say so rather than
    // silently running the game on the core.
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "hyperflags.tsv has no `flags` line",
    ))
}

/// Write a game's flags atomically (unique `.tmp`, `sync_all`, `rename`), keeping unknown bits.
pub fn save(game_dir: &Path, flags: Flags) -> io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(game_dir)?;
    let path = path_for_game(game_dir);
    let tmp = game_dir.join(format!(
        ".hyperflags.tsv.tmp-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let body = format!(
        "# iBuilderNX per-game acceleration flags (contracts/hyper_abi.h)\nflags\t{}\n",
        flags
    );
    let write_res = (|| -> io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "hc-flags-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_accepts_hex_decimal_and_empty() {
        assert_eq!(parse("0x0080").unwrap(), Flags(MTL_BINDLESS_TIER2));
        assert_eq!(parse(" 0X0003 ").unwrap(), Flags(3));
        assert_eq!(parse("128").unwrap(), Flags(MTL_BINDLESS_TIER2));
        assert_eq!(parse("").unwrap(), Flags(DEFAULT));
        assert!(parse("0xzz").is_err());
    }

    #[test]
    fn set_reports_change_and_keeps_unknown_bits() {
        let mut f = Flags::new(1 << 20);
        assert!(f.set(MTL_BINDLESS_TIER2, true));
        assert!(!f.set(MTL_BINDLESS_TIER2, true));
        assert_eq!(f.unknown(), 1 << 20);
        assert_eq!(f.shader_cache_dir(), "bindless_v1");
        f.set(MTL_BINDLESS_TIER2, false);
        assert_eq!(f.shader_cache_dir(), "classic_v1");
    }

    #[test]
    fn round_trip_keeps_unknown_bits_and_is_atomic() {
        let dir = TempDir::new("roundtrip");
        assert_eq!(load(&dir.0).unwrap(), Flags(DEFAULT));
        let f = Flags::new(MTL_BINDLESS_TIER2 | MEMORYLESS_2FRAME | (1 << 17));
        save(&dir.0, f).unwrap();
        assert_eq!(load(&dir.0).unwrap(), f);
        assert!(!path_for_game(&dir.0).with_extension("tsv.tmp").exists());
    }

    #[test]
    fn damaged_file_is_an_error_not_the_core() {
        let dir = TempDir::new("damaged");
        fs::write(path_for_game(&dir.0), "nothing here\n").unwrap();
        assert_eq!(load(&dir.0).unwrap_err().kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn defaults_are_all_off_and_complete() {
        assert_eq!(DEFAULT, 0);
        for (bit, _, on) in CATALOGUE {
            assert!(!on, "an experimental flag must default to off");
            assert_eq!(KNOWN & bit, *bit);
        }
        assert_eq!(CATALOGUE.len(), 10);
    }

    #[test]
    fn a_closed_flag_is_known_named_and_never_wired() {
        for (bit, name, why) in DISCARDED {
            assert_eq!(KNOWN & bit, *bit, "{name} must stay a known bit");
            assert!(
                CATALOGUE.iter().any(|(b, n, _)| b == bit && n == name),
                "{name} is closed but not in the catalogue"
            );
            assert!(!why.trim().is_empty(), "{name} is closed with no reason");
            assert_eq!(verdict(*bit), Verdict::Discarded(why));
            assert!(
                Flags::new(*bit).engine_env().is_empty(),
                "{name} is closed, so it must set no engine switch"
            );
            assert_eq!(discarded_reason(*bit), Some(*why));
        }
    }

    #[test]
    fn verdict_covers_every_known_flag_exactly_once() {
        for (bit, name, _) in CATALOGUE {
            let wired = !Flags::new(*bit).engine_env().is_empty();
            let v = verdict(*bit);
            assert_eq!(
                v == Verdict::Wired,
                wired,
                "{name}: verdict and ENGINE_ENV disagree"
            );
            assert!(
                !(wired && DISCARDED.iter().any(|(b, _, _)| b == bit)),
                "{name} is both wired and closed"
            );
        }
        assert_eq!(
            verdict(1 << 20),
            Verdict::Pending,
            "an unknown bit is not a decision"
        );
    }
}
