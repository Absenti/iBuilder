//! Ce que le binaire dit de lui-même: plateforme, symboles exportés, identifiant de chaîne de shaders. La passerelle
//! ([`super::gate`]) relit ces faits dans la dylib au lieu de croire le manifeste.
//!
//! * **plateforme**: `LC_BUILD_VERSION` (2 = iOS, 7 = simulateur iOS);
//! * **exports**: l'arbre d'exports de dyld (`LC_DYLD_EXPORTS_TRIE`, ou `LC_DYLD_INFO[_ONLY]`), parcouru avec un budget de
//!   nœuds (un arbre hostile ne peut pas boucler ni exploser);
//! * **chaîne de shaders**: le premier jeton de 12 chiffres hexadécimaux minuscules qui soit à lui seul une chaîne imprimable
//!   (ce que fait `scripts/bundle-data.sh` pour l'app).
//!
//! Seul le Mach-O arm64 mince est lu: un binaire universel, 32 bits ou autre que `MH_DYLIB` est refusé par son nom.

use std::collections::{BTreeSet, HashSet};

const MH_MAGIC_64: u32 = 0xfeed_facf;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_CIGAM: u32 = 0xbebafeca;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;
const MH_DYLIB: u32 = 6;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const LC_BUILD_VERSION: u32 = 0x32;
const LC_DYLD_INFO: u32 = 0x22;
const LC_DYLD_INFO_ONLY: u32 = 0x8000_0022;
const LC_DYLD_EXPORTS_TRIE: u32 = 0x8000_0033;

/// Plateformes de `LC_BUILD_VERSION` que l'app connaît.
pub const PLATFORM_IOS: u32 = 2;
pub const PLATFORM_IOS_SIMULATOR: u32 = 7;

/// Budget de nœuds de l'arbre d'exports (l'hôte en a ~3 500 symboles, un peu plus de nœuds).
const MAX_NODES: usize = 1_000_000;
const MAX_SYMBOL: usize = 4096;
/// Tous les noms ensemble: la borne des nœuds et celle d'un nom laissent quelques Ko d'arbre écrire des centaines de Mo (des fils partagés font un nom par chemin), et ce parcours se fait avant qu'on demande si l'éditeur est de confiance.
const MAX_NAMES: usize = 16 << 20;

/// Les faits lus dans une dylib.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostImage {
    pub size: u64,
    /// `LC_BUILD_VERSION.platform`, 0 si la commande manque.
    pub platform: u32,
    /// Symboles exportés, sans le `_` de tête du C.
    pub exports: BTreeSet<String>,
    /// Le premier jeton de 12 chiffres hexadécimaux isolé (l'identifiant de chaîne de shaders), s'il y en a un.
    pub chain: Option<String>,
    /// Le fichier porte déjà `LC_CODE_SIGNATURE`.
    pub signed: bool,
}

impl HostImage {
    /// `ios` / `sim` pour la plateforme du binaire; `None` si inconnue.
    pub fn platform_name(&self) -> Option<&'static str> {
        match self.platform {
            PLATFORM_IOS => Some("ios"),
            PLATFORM_IOS_SIMULATOR => Some("sim"),
            _ => None,
        }
    }
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o.checked_add(4)?)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn uleb(b: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *b.get(*pos)?;
        *pos += 1;
        if shift >= 64 {
            return None;
        }
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
        shift += 7;
    }
}

/// Lit une dylib arm64. Les erreurs sont des phrases françaises, prêtes pour l'écran.
pub fn inspect(b: &[u8]) -> Result<HostImage, String> {
    let magic = u32_at(b, 0).ok_or("fichier trop court pour être un Mach-O")?;
    if magic == FAT_MAGIC || magic == FAT_CIGAM {
        return Err("binaire universel (fat): l'app attend une dylib arm64 mince".into());
    }
    if magic != MH_MAGIC_64 {
        return Err(format!(
            "pas un Mach-O 64 bits little-endian (magie {magic:#010x})"
        ));
    }
    let cputype = u32_at(b, 4).ok_or("en-tête Mach-O tronqué")?;
    if cputype != CPU_TYPE_ARM64 {
        return Err(format!("architecture {cputype:#x}: l'app attend arm64"));
    }
    if u32_at(b, 12) != Some(MH_DYLIB) {
        return Err("ce Mach-O n'est pas une bibliothèque dynamique (MH_DYLIB)".into());
    }
    let ncmds = u32_at(b, 16).ok_or("en-tête Mach-O tronqué")? as usize;
    let sizeofcmds = u32_at(b, 20).ok_or("en-tête Mach-O tronqué")? as usize;
    let end = 32usize
        .checked_add(sizeofcmds)
        .filter(|&e| e <= b.len())
        .ok_or("commandes de chargement hors du fichier")?;
    if ncmds > 4096 {
        return Err(format!("{ncmds} commandes de chargement: refusé"));
    }

    let mut platform = 0u32;
    let mut trie: Option<(usize, usize)> = None;
    let mut signed = false;
    let mut at = 32usize;
    for _ in 0..ncmds {
        let cmd = u32_at(b, at).ok_or("commande de chargement tronquée")?;
        let size = u32_at(b, at + 4).ok_or("commande de chargement tronquée")? as usize;
        if size < 8 || !size.is_multiple_of(4) || at + size > end {
            return Err("commande de chargement mal formée".into());
        }
        match cmd {
            LC_BUILD_VERSION => {
                platform = u32_at(b, at + 8).ok_or("LC_BUILD_VERSION tronquée")?;
            }
            LC_DYLD_EXPORTS_TRIE => {
                let off = u32_at(b, at + 8).ok_or("LC_DYLD_EXPORTS_TRIE tronquée")? as usize;
                let len = u32_at(b, at + 12).ok_or("LC_DYLD_EXPORTS_TRIE tronquée")? as usize;
                trie = Some((off, len));
            }
            LC_DYLD_INFO | LC_DYLD_INFO_ONLY if trie.is_none() => {
                let off = u32_at(b, at + 40).ok_or("LC_DYLD_INFO tronquée")? as usize;
                let len = u32_at(b, at + 44).ok_or("LC_DYLD_INFO tronquée")? as usize;
                if len > 0 {
                    trie = Some((off, len));
                }
            }
            LC_CODE_SIGNATURE => signed = true,
            _ => {}
        }
        at += size;
    }
    let (toff, tlen) = trie.ok_or("aucun arbre d'exports: la dylib n'exporte rien")?;
    let tend = toff
        .checked_add(tlen)
        .filter(|&e| e <= b.len())
        .ok_or("arbre d'exports hors du fichier")?;
    let exports = walk_trie(&b[toff..tend])?;
    Ok(HostImage {
        size: b.len() as u64,
        platform,
        exports,
        chain: first_chain_token(b),
        signed,
    })
}

/// One DFS stack entry for [`walk_trie`]: `Copy` (24 bytes, zero heap ownership), indexing the
/// edge label directly in the trie slice rather than cloning a `String` per pending sibling.
#[derive(Clone, Copy)]
enum TrieFrame {
    Enter {
        node: usize,
        label_start: usize,
        parent_len: u16,
        label_len: u16,
    },
    Leave {
        node: usize,
        parent_len: u16,
    },
}

fn walk_trie(t: &[u8]) -> Result<BTreeSet<String>, String> {
    walk_trie_measured(t).0
}

fn walk_trie_measured(t: &[u8]) -> (Result<BTreeSet<String>, String>, usize) {
    if t.is_empty() {
        return (Ok(BTreeSet::new()), 0);
    }
    let mut out = BTreeSet::new();
    let mut prefix: Vec<u8> = Vec::new();
    let mut peak_prefix_cap = 0usize;
    let mut stack: Vec<TrieFrame> = vec![TrieFrame::Enter {
        node: 0,
        label_start: 0,
        parent_len: 0,
        label_len: 0,
    }];
    // Track only active ancestors on the current DFS path so legitimate shared nodes (DAG) are accepted while true cycles are rejected immediately.
    let mut on_path: HashSet<usize> = HashSet::new();
    let mut pushed = 1usize;
    let mut named = 0usize;
    while let Some(frame) = stack.pop() {
        let (node, parent_len, label_start, label_len) = match frame {
            TrieFrame::Leave { node, parent_len } => {
                on_path.remove(&node);
                prefix.truncate(parent_len as usize);
                continue;
            }
            TrieFrame::Enter {
                node,
                label_start,
                parent_len,
                label_len,
            } => (node, parent_len, label_start, label_len),
        };
        let bad = || "arbre d'exports corrompu".to_string();
        let mut pos = node;
        if pos >= t.len() {
            return (Err(bad()), peak_prefix_cap);
        }
        if !on_path.insert(node) {
            return (
                Err("arbre d'exports trop grand ou cyclique".into()),
                peak_prefix_cap,
            );
        }
        prefix.truncate(parent_len as usize);
        prefix.extend_from_slice(&t[label_start..label_start + label_len as usize]);
        peak_prefix_cap = peak_prefix_cap.max(prefix.capacity());
        let cur_len = prefix.len();
        stack.push(TrieFrame::Leave { node, parent_len });
        let term = match uleb(t, &mut pos) {
            Some(v) => v as usize,
            None => return (Err(bad()), peak_prefix_cap),
        };
        let Some(after_term) = pos.checked_add(term).filter(|&e| e <= t.len()) else {
            return (Err(bad()), peak_prefix_cap);
        };
        if term > 0 {
            let s = String::from_utf8_lossy(&prefix);
            let name = s.strip_prefix('_').unwrap_or(&s);
            if !name.is_empty() && out.insert(name.to_string()) {
                named += name.len();
                if named > MAX_NAMES {
                    return (
                        Err("arbre d'exports trop grand ou cyclique".into()),
                        peak_prefix_cap,
                    );
                }
            }
        }
        let mut pos = after_term;
        let Some(&children_byte) = t.get(pos) else {
            return (Err(bad()), peak_prefix_cap);
        };
        let children = children_byte as usize;
        pos += 1;
        for _ in 0..children {
            let Some(nul) = t[pos.min(t.len())..].iter().position(|&c| c == 0) else {
                return (Err(bad()), peak_prefix_cap);
            };
            let edge_start = pos;
            if nul == 0 {
                return (Err(bad()), peak_prefix_cap);
            }
            pos += nul + 1;
            let child = match uleb(t, &mut pos) {
                Some(v) => v as usize,
                None => return (Err(bad()), peak_prefix_cap),
            };
            if child >= t.len() {
                return (Err(bad()), peak_prefix_cap);
            }
            if cur_len.saturating_add(nul) > MAX_SYMBOL {
                return (Err(bad()), peak_prefix_cap);
            }
            if on_path.contains(&child) {
                return (
                    Err("arbre d'exports trop grand ou cyclique".into()),
                    peak_prefix_cap,
                );
            }
            pushed += 1;
            if pushed > MAX_NODES {
                return (
                    Err("arbre d'exports trop grand ou cyclique".into()),
                    peak_prefix_cap,
                );
            }
            stack.push(TrieFrame::Enter {
                node: child,
                label_start: edge_start,
                parent_len: cur_len as u16,
                label_len: nul as u16,
            });
        }
    }
    (Ok(out), peak_prefix_cap)
}

/// Le premier jeton `[0-9a-f]{12}` qui est à lui seul une chaîne imprimable (`strings -a`: courses de >= 4 octets
/// imprimables, ici la course entière doit faire exactement 12 chiffres hexadécimaux minuscules).
pub fn first_chain_token(b: &[u8]) -> Option<String> {
    let printable = |c: u8| (0x20..0x7f).contains(&c) || c == b'\t';
    let mut i = 0usize;
    while i < b.len() {
        if !printable(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && printable(b[i]) {
            i += 1;
        }
        if i - start == 12
            && b[start..i]
                .iter()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Some(String::from_utf8_lossy(&b[start..i]).into_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chain_token_is_the_whole_printable_run() {
        let mut b = vec![0u8; 8];
        b.extend_from_slice(b"6c53446391ccd\0"); // 13 chars: not a chain
        b.extend_from_slice(b"\0abcdef012345\0"); // 12 hex: the token
        assert_eq!(first_chain_token(&b).as_deref(), Some("abcdef012345"));
        assert_eq!(
            first_chain_token(b"\0ABCDEF012345\0"),
            None,
            "upper case is not a chain id"
        );
        assert_eq!(
            first_chain_token(b"x6c53446391cc\0"),
            None,
            "a longer run is not the token"
        );
    }

    #[test]
    fn refuses_what_is_not_an_arm64_thin_dylib() {
        assert!(inspect(b"abc").is_err());
        let mut fat = vec![0u8; 64];
        fat[..4].copy_from_slice(&[0xca, 0xfe, 0xba, 0xbe]);
        assert!(inspect(&fat).unwrap_err().contains("universel"));
        let mut x86 = vec![0u8; 64];
        x86[..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
        x86[4..8].copy_from_slice(&0x0100_0007u32.to_le_bytes());
        assert!(inspect(&x86).unwrap_err().contains("arm64"));
    }

    #[test]
    fn a_hostile_trie_cannot_loop() {
        // node 0: no terminal, one child "a" pointing back at node 0
        let trie = [0u8, 1, b'a', 0, 0];
        assert!(
            walk_trie(&trie).is_err(),
            "the label grows until the symbol bound or the node budget stops it"
        );
        // a child offset outside the trie
        let trie = [0u8, 1, b'a', 0, 99];
        assert!(walk_trie(&trie).is_err());
        // an empty edge label is refused
        let trie = [0u8, 1, 0, 4, 0, 0];
        assert!(walk_trie(&trie).is_err());
        // an acyclic 22-layer binary DAG bomb (~178 bytes, 2^22 > MAX_NODES paths) is rejected by the push budget
        let mut dag_bomb = Vec::new();
        let layers = 22usize;
        let encode_uleb = |mut v: usize, out: &mut Vec<u8>| loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        };
        // Precompute each layer's byte offset so forward uleb128 pointers are exact.
        let mut offsets = vec![0usize; layers + 1];
        for _ in 0..3 {
            let mut cur = 0usize;
            for i in 0..layers {
                offsets[i] = cur;
                let mut tmp = Vec::new();
                encode_uleb(offsets[i + 1], &mut tmp);
                cur += 2 + 2 * (2 + tmp.len());
            }
            offsets[layers] = cur;
        }
        for i in 0..layers {
            assert_eq!(dag_bomb.len(), offsets[i]);
            dag_bomb.push(0); // term = 0
            dag_bomb.push(2); // 2 children pointing to the same next layer
            for ch in *b"ab" {
                dag_bomb.push(ch);
                dag_bomb.push(0);
                encode_uleb(offsets[i + 1], &mut dag_bomb);
            }
        }
        assert_eq!(dag_bomb.len(), offsets[layers]);
        dag_bomb.extend_from_slice(&[2, 0, 0, 0]); // terminal leaf, no children
        assert!(
            dag_bomb.len() <= 200,
            "compact bomb size: {}",
            dag_bomb.len()
        );
        let err =
            walk_trie(&dag_bomb).expect_err("acyclic DAG bomb must be rejected by push budget");
        assert!(err.contains("cyclique") || err.contains("grand"), "{err}");
    }

    #[test]
    fn a_legitimate_shared_node_dag_is_accepted() {
        // root -> "_foo_" -> shared, "_bar_" -> shared
        // shared -> "x" -> leaf, "y" -> leaf
        let mut t = vec![0u8, 2];
        t.extend_from_slice(b"_foo_\0");
        let foo_off_at = t.len();
        t.push(0);
        t.extend_from_slice(b"_bar_\0");
        let bar_off_at = t.len();
        t.push(0);
        let shared = t.len() as u8;
        t.extend_from_slice(&[0, 2]);
        t.extend_from_slice(b"x\0");
        let x_off_at = t.len();
        t.push(0);
        t.extend_from_slice(b"y\0");
        let y_off_at = t.len();
        t.push(0);
        let leaf = t.len() as u8;
        t.extend_from_slice(&[2, 0, 0, 0]); // terminal size 2, no children
        t[foo_off_at] = shared;
        t[bar_off_at] = shared;
        t[x_off_at] = leaf;
        t[y_off_at] = leaf;
        let got = walk_trie(&t).unwrap();
        assert_eq!(
            got.into_iter().collect::<Vec<_>>(),
            ["bar_x", "bar_y", "foo_x", "foo_y"]
        );
    }

    /// A 4000-level × 255-child acyclic DAG trie (~5.1 MiB) used to spike RSS to ~1.6 GiB when
    /// each pending sibling frame owned a cloned `String` prefix (O(k^2) bytes on the stack).
    /// With one shared prefix buffer and `Copy` 24-byte frames, pending siblings allocate 0 name
    /// bytes and the push budget rejects the trie with peak prefix capacity <= 2 * MAX_SYMBOL.
    #[test]
    fn deep_wide_dag_keeps_prefix_memory_bounded() {
        fn assert_copy<T: Copy>() {}
        assert_copy::<TrieFrame>();
        assert!(
            std::mem::size_of::<TrieFrame>() <= 24,
            "TrieFrame grew to {} bytes",
            std::mem::size_of::<TrieFrame>()
        );

        let encode_uleb = |mut v: usize, out: &mut Vec<u8>| loop {
            let mut byte = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if v == 0 {
                break;
            }
        };
        let layers = 4000usize;
        let fanout = 255usize;
        let mut offsets = vec![0usize; layers + 1];
        for _ in 0..4 {
            let mut cur = 0usize;
            for i in 0..layers {
                offsets[i] = cur;
                let mut tmp = Vec::new();
                encode_uleb(offsets[i + 1], &mut tmp);
                cur += 2 + fanout * (2 + tmp.len());
            }
            offsets[layers] = cur;
        }
        let mut trie = Vec::with_capacity(offsets[layers] + 4);
        for i in 0..layers {
            assert_eq!(trie.len(), offsets[i]);
            trie.push(0); // term = 0
            trie.push(fanout as u8);
            let mut uleb_bytes = Vec::new();
            encode_uleb(offsets[i + 1], &mut uleb_bytes);
            for ch in 1u8..=255u8 {
                trie.push(ch);
                trie.push(0);
                trie.extend_from_slice(&uleb_bytes);
            }
        }
        assert_eq!(trie.len(), offsets[layers]);
        trie.extend_from_slice(&[2, 0, 0, 0]); // terminal leaf

        let (res, peak_prefix_cap) = walk_trie_measured(&trie);
        let err = res.expect_err("deep wide DAG must hit push budget");
        assert!(err.contains("cyclique") || err.contains("grand"), "{err}");
        assert!(
            peak_prefix_cap <= MAX_SYMBOL * 2,
            "shared prefix buffer grew unexpectedly to {peak_prefix_cap} bytes"
        );
    }

    /// A few KB of trie, one long edge then `layers` layers of two shared children: a name of 4 KB for every path. 2^16 names are 256 MB, and far under the node budget.
    #[test]
    fn a_small_trie_of_long_names_is_refused_by_their_total() {
        let trie = |layers: usize| {
            // the root: one edge of 4 000 bytes to the node right after it (its offset takes two bytes)
            let mut t = vec![0u8, 1];
            t.extend(std::iter::repeat_n(b'n', 4000));
            t.push(0);
            let first = t.len() + 2;
            t.extend_from_slice(&[(first & 0x7f) as u8 | 0x80, (first >> 7) as u8]);
            for _ in 0..layers {
                // no terminal, two children "a" and "b", both the next node
                let next = t.len() + 10;
                let at = [(next & 0x7f) as u8 | 0x80, (next >> 7) as u8];
                t.extend_from_slice(&[0, 2, b'a', 0, at[0], at[1], b'b', 0, at[0], at[1]]);
            }
            t.extend_from_slice(&[2, 0, 0, 0]);
            t
        };
        // under the ceiling: every path is a name
        assert_eq!(walk_trie(&trie(10)).unwrap().len(), 1 << 10);
        let bomb = trie(16);
        assert!(bomb.len() < 5000, "{}", bomb.len());
        let err = walk_trie(&bomb).expect_err("256 MB of names");
        assert!(err.contains("trop grand"), "{err}");
    }

    #[test]
    fn a_small_trie_lists_its_symbols() {
        // root -> "_dm_" -> {"a" terminal, "b" terminal}
        // node0: term 0, 1 child "_dm_" -> off 7
        // node@7: term 0, 2 children: "a"->off 17, "b"->off 21
        let mut t = vec![0u8, 1];
        t.extend_from_slice(b"_dm_\0");
        t.push(7);
        assert_eq!(t.len(), 8);
        // fix: child offset must equal the node's real offset
        t[7] = 8;
        t.extend_from_slice(&[0, 2]); // node @8
        t.extend_from_slice(b"a\0");
        let a_off_at = t.len();
        t.push(0);
        t.extend_from_slice(b"b\0");
        let b_off_at = t.len();
        t.push(0);
        let a_node = t.len() as u8;
        t.extend_from_slice(&[2, 0, 0, 0]); // terminal size 2: flags 0, addr 0; no children
        let b_node = t.len() as u8;
        t.extend_from_slice(&[2, 0, 0, 0]);
        t[a_off_at] = a_node;
        t[b_off_at] = b_node;
        let got = walk_trie(&t).unwrap();
        assert_eq!(got.into_iter().collect::<Vec<_>>(), ["dm_a", "dm_b"]);
    }
}
