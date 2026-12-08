//! Cross-module `exlaunch` layout and AArch64 branch/veneer relocation helper (`xmod`).
//!
//! Computes canonical Switch module virtual addresses (`rtld`, `main`, `subsdk0`..`subsdk9`,
//! `sdk`), resolves direct `B`/`BL` within +/-128 MiB, and synthesizes 16-byte `LDR X16` +
//! `BR X16` veneers when targets span beyond +/-128 MiB.

use crate::error::{ModsError, Result};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSpec {
    pub name: String,
    pub image_size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedModule {
    pub name: String,
    pub base_va: u64,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleLayout {
    pub modules: Vec<PlacedModule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchResolution {
    /// Direct 32-bit AArch64 `B` or `BL` instruction encoded at `src_va`.
    Direct { insn: u32 },
    /// 16-byte long-branch veneer at `veneer_va` + direct `B`/`BL` at `src_va` targeting `veneer_va`.
    Veneer {
        branch_insn: u32,
        veneer_va: u64,
        veneer_bytes: [u8; 16],
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleWrite {
    pub module: String,
    pub offset: u64,
    pub bytes: Vec<u8>,
}

pub fn module_order_key(name: &str) -> (u8, u32, &str) {
    let lower = name.to_ascii_lowercase();
    if lower == "rtld" {
        (0, 0, name)
    } else if lower == "main" {
        (1, 0, name)
    } else if let Some(rest) = lower.strip_prefix("subsdk") {
        if !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(idx) = rest.parse::<u32>()
        {
            return (2, idx, name);
        }
        (4, 0, name)
    } else if lower == "sdk" {
        (3, 0, name)
    } else {
        (4, 0, name)
    }
}

fn align_up_4k(v: u64) -> Result<u64> {
    v.checked_add(0xFFF)
        .map(|x| x & !0xFFF)
        .ok_or_else(|| ModsError::Mod("xmod address/size overflow during 4K alignment".into()))
}

impl ModuleLayout {
    pub fn compute(base_va: u64, mut specs: Vec<ModuleSpec>) -> Result<Self> {
        let mut seen = BTreeSet::new();
        for s in &specs {
            let key = s.name.to_ascii_lowercase();
            if !seen.insert(key) {
                return Err(ModsError::Mod(format!(
                    "duplicate module name in layout: {}",
                    s.name
                )));
            }
        }
        specs.sort_by(|a, b| module_order_key(&a.name).cmp(&module_order_key(&b.name)));
        let mut cur = align_up_4k(base_va)?;
        let mut modules = Vec::with_capacity(specs.len());
        for s in specs {
            let sz = align_up_4k(s.image_size.max(0x1000))?;
            let next = cur
                .checked_add(sz)
                .ok_or_else(|| ModsError::Mod("xmod virtual address layout overflow".into()))?;
            modules.push(PlacedModule {
                name: s.name,
                base_va: cur,
                size: sz,
            });
            cur = next;
        }
        Ok(Self { modules })
    }

    pub fn va_of(&self, module: &str, offset: u64) -> Option<u64> {
        self.modules
            .iter()
            .find(|m| m.name.eq_ignore_ascii_case(module))
            .and_then(|m| {
                if offset < m.size {
                    m.base_va.checked_add(offset)
                } else {
                    None
                }
            })
    }
}

fn encode_direct_branch(src_va: u64, dst_va: u64, link: bool) -> Option<u32> {
    if !src_va.is_multiple_of(4) || !dst_va.is_multiple_of(4) {
        return None;
    }
    let delta = (dst_va as i128) - (src_va as i128);
    if !(-0x800_0000..=0x7FF_FFFC).contains(&delta) {
        return None;
    }
    let imm26 = ((delta >> 2) as u32) & 0x03FF_FFFF;
    let op = if link { 0x9400_0000 } else { 0x1400_0000 };
    Some(op | imm26)
}

fn spans_overlap(a_start: u64, a_len: u64, b_start: u64, b_len: u64) -> Result<bool> {
    let a_end = a_start
        .checked_add(a_len)
        .ok_or_else(|| ModsError::Mod("xmod address overflow".into()))?;
    let b_end = b_start
        .checked_add(b_len)
        .ok_or_else(|| ModsError::Mod("xmod address overflow".into()))?;
    Ok(a_start < b_end && b_start < a_end)
}

/// Resolve a cross-module branch from `src_va` to `dst_va`, emitting a 16-byte `X16` veneer at
/// `veneer_va` (8-byte aligned) if the target is outside +/-128 MiB.
///
/// The veneer always uses `BR X16` (`0xD61F_0200`) because `branch_insn` at `src_va` already
/// encodes `BL` when `link == true` (setting `X30 = src_va + 4`); using `BLR X16` would
/// overwrite `X30` with `veneer_va + 8` (the `.quad dst_va` literal).
pub fn resolve_branch(
    src_va: u64,
    dst_va: u64,
    link: bool,
    veneer_va: u64,
) -> Result<BranchResolution> {
    if !src_va.is_multiple_of(4) || !dst_va.is_multiple_of(4) || !veneer_va.is_multiple_of(4) {
        return Err(ModsError::Mod(
            "xmod branch addresses must be 4-byte aligned".into(),
        ));
    }
    if let Some(insn) = encode_direct_branch(src_va, dst_va, link) {
        return Ok(BranchResolution::Direct { insn });
    }
    if !veneer_va.is_multiple_of(8) {
        return Err(ModsError::Mod(format!(
            "xmod veneer at {veneer_va:#x} must be 8-byte aligned for LDR X16, #8"
        )));
    }
    if spans_overlap(src_va, 4, veneer_va, 16)? {
        return Err(ModsError::Mod(format!(
            "xmod veneer [{veneer_va:#x}, {:#x}) overlaps branch site [{src_va:#x}, {:#x})",
            veneer_va + 16,
            src_va + 4
        )));
    }
    let branch_insn = encode_direct_branch(src_va, veneer_va, link).ok_or_else(|| {
        ModsError::Mod(format!(
            "veneer at {veneer_va:#x} is out of +/-128 MiB range from {src_va:#x}"
        ))
    })?;
    let mut veneer_bytes = [0u8; 16];
    // LDR X16, #8 (0x58000050); BR X16 (0xD61F0200); .quad dst_va
    let ldr_x16: u32 = 0x5800_0050;
    let br_x16: u32 = 0xD61F_0200;
    veneer_bytes[0..4].copy_from_slice(&ldr_x16.to_le_bytes());
    veneer_bytes[4..8].copy_from_slice(&br_x16.to_le_bytes());
    veneer_bytes[8..16].copy_from_slice(&dst_va.to_le_bytes());
    Ok(BranchResolution::Veneer {
        branch_insn,
        veneer_va,
        veneer_bytes,
    })
}

/// Validate that no two writes in the same module overlap.
pub fn validate_non_overlapping(writes: &[ModuleWrite]) -> Result<()> {
    let mut by_mod: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    for w in writes {
        if w.bytes.is_empty() {
            continue;
        }
        let end = w
            .offset
            .checked_add(w.bytes.len() as u64)
            .ok_or_else(|| ModsError::Mod("xmod write offset overflow".into()))?;
        by_mod
            .entry(w.module.to_ascii_lowercase())
            .or_default()
            .push((w.offset, end));
    }
    for (m, mut spans) in by_mod {
        spans.sort_unstable();
        for pair in spans.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(ModsError::Mod(format!(
                    "overlapping writes in {m}: [{:#x}, {:#x}) and [{:#x}, {:#x})",
                    pair[0].0, pair[0].1, pair[1].0, pair[1].1
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_module_order_and_4k_alignment() {
        let layout = ModuleLayout::compute(
            0x71_0000_0000,
            vec![
                ModuleSpec {
                    name: "sdk".into(),
                    image_size: 0x1000,
                },
                ModuleSpec {
                    name: "subsdk10".into(),
                    image_size: 0x1200,
                },
                ModuleSpec {
                    name: "subsdk2".into(),
                    image_size: 0x2000,
                },
                ModuleSpec {
                    name: "main".into(),
                    image_size: 0x3500,
                },
                ModuleSpec {
                    name: "rtld".into(),
                    image_size: 0x800,
                },
            ],
        )
        .unwrap();
        let names: Vec<&str> = layout.modules.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, vec!["rtld", "main", "subsdk2", "subsdk10", "sdk"]);
        assert_eq!(layout.modules[0].base_va, 0x71_0000_0000);
        assert_eq!(layout.modules[0].size, 0x1000);
        assert_eq!(layout.modules[1].base_va, 0x71_0000_1000);
        assert_eq!(layout.modules[1].size, 0x4000);
        assert_eq!(layout.va_of("subsdk2", 0x100), Some(0x71_0000_5100));
        // Out-of-bounds offset must not alias into next module
        assert_eq!(layout.va_of("main", 0x4000), None);
        // Non-numeric subsdk suffix goes after sdk
        assert!(module_order_key("subsdk+1") > module_order_key("sdk"));
        // Duplicate modules rejected
        assert!(
            ModuleLayout::compute(
                0x1000,
                vec![
                    ModuleSpec {
                        name: "main".into(),
                        image_size: 0x1000
                    },
                    ModuleSpec {
                        name: "MAIN".into(),
                        image_size: 0x1000
                    },
                ]
            )
            .is_err()
        );
    }

    #[test]
    fn direct_branch_boundaries_and_long_veneer() {
        match resolve_branch(0x1000_0000, 0x1000_0000 + 0x7FF_FFFC, false, 0x1000_0100).unwrap() {
            BranchResolution::Direct { insn } => assert_eq!(insn, 0x15FF_FFFF),
            other => panic!("expected direct, got {other:?}"),
        }
        match resolve_branch(0x1000_0000, 0x1000_0000 - 0x800_0000, true, 0x1000_0100).unwrap() {
            BranchResolution::Direct { insn } => assert_eq!(insn, 0x9600_0000),
            other => panic!("expected direct, got {other:?}"),
        }
        // Beyond +128 MiB -> veneer always emits BR X16 (never BLR X16 which would clobber LR)
        match resolve_branch(0x1000_0000, 0x2000_0000, true, 0x1000_0100).unwrap() {
            BranchResolution::Veneer {
                branch_insn,
                veneer_va,
                veneer_bytes,
            } => {
                assert_eq!(veneer_va, 0x1000_0100);
                assert_eq!(branch_insn, 0x9400_0040); // BL +0x100
                assert_eq!(&veneer_bytes[0..4], &0x5800_0050u32.to_le_bytes());
                assert_eq!(&veneer_bytes[4..8], &0xD61F_0200u32.to_le_bytes());
                assert_eq!(&veneer_bytes[8..16], &0x2000_0000u64.to_le_bytes());
            }
            other => panic!("expected veneer, got {other:?}"),
        }
        // Overlap or unaligned veneer rejected
        assert!(resolve_branch(0x1000_0000, 0x2000_0000, true, 0x1000_0000).is_err());
        assert!(resolve_branch(0x1000_0000, 0x2000_0000, true, 0x1000_0104).is_err());
    }

    #[test]
    fn detects_overlapping_writes() {
        let ok = vec![
            ModuleWrite {
                module: "main".into(),
                offset: 0x100,
                bytes: vec![0; 4],
            },
            ModuleWrite {
                module: "main".into(),
                offset: 0x104,
                bytes: vec![0; 4],
            },
            ModuleWrite {
                module: "sdk".into(),
                offset: 0x100,
                bytes: vec![0; 8],
            },
        ];
        assert!(validate_non_overlapping(&ok).is_ok());

        let bad = vec![
            ModuleWrite {
                module: "main".into(),
                offset: 0x100,
                bytes: vec![0; 8],
            },
            ModuleWrite {
                module: "MAIN".into(),
                offset: 0x104,
                bytes: vec![0; 4],
            },
        ];
        assert!(validate_non_overlapping(&bad).is_err());
    }
}
