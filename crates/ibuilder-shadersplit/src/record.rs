//! Which readers a split needed, so that a newer split re-reads only the games it reads differently (the pipeline's targeted re-split; no Python counterpart).
//!
//! [`SPLIT_REV`](crate::SPLIT_REV) is the GLOBAL revision: a change that can alter every game's output (the merge, the record cut, the generic scan) bumps it, and every library built on
//! the phone is split again. A change to one reader bumps that reader's revision in [`READERS`] instead. The split writes a record (`SplitOptions::record`):
//!   * `revs`: the revision of every reader this build has;
//!   * `uses`: the readers the game needed: a top-level file the reader recognises ([`classify`]: its magic, its layout, its name), or a shader label that carries the reader's tag;
//!   * `unknown`: the files no reader recognised, as `<extension>#<first four bytes in hex>` (at most [`MAGICS_PER_EXT`] per extension, then `<extension>#*`), so that a reader added later
//!     can tell whether it would read one of them ([`Reader::claims`]).
//!
//! A library is split again when the global revision differs, when a reader it uses has another revision now, or when a reader whose revision moved claims one of its unknown kinds.
//! A library from before records existed is taken to have [`LEGACY`]'s revisions, and its game's files are classified again ([`probe`]) to know what it uses.
//! Limits: a file is classified by what it is at the top of the RomFS; a container nested in another one (a SARC in a zstd file) is seen only through the labels of the shaders it gave. A
//! reader that may read files it does not recognise at the top must say so in its claims, or its change must bump the global revision.

use crate::image::walk_root;
use crate::scan::FileRef;
use crate::source::Source;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// One reader family: its name in the record, its revision, the kinds of unknown files it would read (`.ext`, or `#<hex prefix of the first bytes>`), and the tags its shader labels carry
pub struct Reader {
    pub name: &'static str,
    pub rev: u32,
    pub claims: &'static [&'static str],
    pub tags: &'static [&'static str],
}

/// The reader families and their revisions. Bump a reader's `rev` when a change can alter what it finds; add a family with rev 1 (a library recorded without it
/// is at 0). The history of each is this file's git log and docs/SHADER-SPLIT-PORT-*.md.
///
/// Bumping `generic` splits every library again: a change of it waits for a bump of [`crate::split::SPLIT_REV`], or is left to the next one. So a library of a
/// game without TT DATs whose main has loose control sections (9f834e41), or of a game whose RomFS has a zstd file of several frames (6aaf73ba), keeps its
/// tables until it is split again for another reason.
pub const READERS: &[Reader] = &[
    Reader {
        name: "apf",
        rev: 2, // 2: entries may lie after the directory, a span read once, empty entries skipped only when both lengths are 0 (2b67b381)
        claims: &["#46505556"],
        tags: &[],
    },
    // agl BAHS files (5df3dbe8: a validated binary array drops stray descriptors); they ship in SARC / Yaz0 / zstd packs, whose kinds it claims
    Reader {
        name: "bahs",
        rev: 3, // 2: agl's .sharcfb (no control section) left out, big-endian SARC archives (2b67b381); 3: SARC archives whose empty member sits past the end
        claims: &["#42414853", "#53415243", "#59617a30", "#28b52ffd"],
        tags: &["#BAHS@"],
    },
    // Tactics Ogre: Reborn's scrambled Data/Shaders/Shader.dat, read with main's XOR tables (2b67b381)
    Reader {
        name: "bl",
        rev: 1,
        claims: &[],
        tags: &["Shaders/Shader.dat#"],
    },
    // Jade Engine BPAK shader archives (100a5f2)
    Reader {
        name: "bpak",
        rev: 1,
        claims: &["#4250414b"],
        tags: &["#BPAK@"],
    },
    Reader {
        name: "casc",
        rev: 1,
        claims: &[".psv"],
        tags: &[],
    },
    // Bethesda's Creation Engine BSA v105 archives: their .fxp shader packs (2b67b381)
    Reader {
        name: "bethesda",
        rev: 2, // 2: Switch 2 NVN2 FXP records, BSA trailing zero padding (12809b7d)
        claims: &["#42534100"],
        tags: &["#FXP@"],
    },
    // the compression wrappers of codecs.rs: only a library that has files of these kinds is split again
    Reader {
        name: "codecs",
        rev: 1,
        claims: &[
            "#59617930",
            "#4d494f30",
            "#fd377a58",
            "#ff060000",
            "#4c5a324b",
            ".br",
            ".brotli",
            ".prs",
        ],
        tags: &[],
    },
    // CryEngine CPCK v10 shader caches (.fxcb inside .pak ZIPs or loose, c0c465fa)
    Reader {
        name: "cpck",
        rev: 1,
        claims: &["#4350434b", ".fxcb"],
        tags: &["#CPCK"],
    },
    // CRI CPK archives (cpk.py), new in this port's nxnative sync
    Reader {
        name: "cpk",
        rev: 2, // 2: Unity bundles and serialized files in its entries (ca4ffed4)
        claims: &["#43504b20"],
        tags: &[],
    },
    Reader {
        name: "cra",
        rev: 3, // 2: member sizes and bounds checked before decoding (715a9403); 3: NARC BOM \xfe\xff guard (c0c465fa)
        claims: &["#4352412e", "#4e415243"],
        tags: &[],
    },
    // Diablo III's packages (d3cpk.py), new in this port's nxnative sync
    Reader {
        name: "d3cpk",
        rev: 1,
        claims: &["#d4c3b2a1"],
        tags: &["#D3@"],
    },
    // TT Games / Double Eleven .DATNX archives (datnx.py, 2b67b381): raw & LZHAM members
    Reader {
        name: "datnx",
        rev: 2, // 2: LZHAM members decoded via ibuilder-lzham
        claims: &[".datnx"],
        tags: &[],
    },
    // DrinkBox's SHADERS containers (shaders.dat.nx, df20cc25)
    Reader {
        name: "dbx",
        rev: 1,
        claims: &["#53484144"],
        tags: &["#SHDR#"],
    },
    // Diesel Switch bundles (PAYDAY 2: bundle_db.blb + *_h.bundle + *_N.bundle, 12809b7d)
    Reader {
        name: "diesel",
        rev: 1,
        claims: &[".blb"],
        tags: &[],
    },
    // Bandai Namco DRP v4 archives (100a5f2) and YS\x0e\x7f Oodle pack variant (c0c465fa)
    Reader {
        name: "drp",
        rev: 2, // 2: YS\x0e\x7f pack variant with Oodle (c0c465fa)
        claims: &[".drp", "#59530e7f"],
        tags: &[],
    },
    // Koei Tecmo's GxArchivedFile (gdat.rs). No claim: a library made before this reader is found through `generic-late`
    Reader {
        name: "gdat",
        rev: 1,
        claims: &[],
        tags: &["#GDAT@"],
    },
    // EA's BIG4 / EASF / chunk containers / NXSHADER (easf.rs, nxnative cb6eb28b): BIG4, EASF, NXSH(ADER), chun(kzip/zstd/lzma/kref)
    Reader {
        name: "ea",
        rev: 3, // 2: RefPack (2) and LZMA (5) blocks; 3: the peek reads them too
        claims: &["#42494734", "#45415346", "#4e585348", "#6368756e"],
        tags: &["#NXSHADER"],
    },
    Reader {
        name: "falcom",
        rev: 1,
        claims: &[".pkg", ".pka", "#0dcff77f"],
        tags: &[],
    },
    // Ubisoft's Anvil / Scimitar forges (forge.rs: 48781edc, c22289c0, 5e907fb8) and Anvil's loose ShaderDataNVN.bin
    Reader {
        name: "forge",
        rev: 3, // 2: Oodle blocks; 3: block v2 with u32 chunk sizes in v27 LZO forges (4a226034)
        claims: &["#7363696d", ".forge", "#47505543"],
        tags: &["#GPUCODEONLY@", "#SCIMITAR:"],
    },
    // FromSoftware Switch 2 DCX (DFLT/KRAK) + BND4 + CGSB shader bundles (ELDEN RING Tarnished Edition, 12809b7d)
    Reader {
        name: "fromsoft",
        rev: 2, // 2: its vertex shaders are padded for the pixel shaders they may be drawn with (`SINGLE_STAGE`)
        claims: &["#44435800"],
        tags: &["#CGSB@"],
    },
    // Frostbite's superbundle tables: every .toc starts with the toc magic (the .cas files they name are taken with them)
    Reader {
        name: "frostbite",
        rev: 3, // 2: Oodle Leviathan blocks (0x19); 3: nxnative 9f59267e (a54b63a0 + b6191ae3): the `Sprout` platform folder beside `NX` (EA SPORTS FC 26), Frostbite 2018 `.sb` superbundles (big-endian manifests, 4-byte cas ids: Plants vs. Zombies: Battle for Neighborville)
        claims: &["#00d1ce01"],
        tags: &[],
    },
    // everything no other family names: the blind scan of plain files and main, BNSH, BAHS, GLSLC, SARC, Yaz0, zstd and the other readers of scan_blob
    Reader {
        name: "generic",
        // stays at 1: 4a226034's ROUL movie enhancement files, Retro RFRM chunks walked by structure and their NVN2 chunks for an NVN2 target come with SPLIT_REV 10,
        // which splits every library again anyway (bumping generic would also mark every library without a record stale)
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // what a split left out without a word when a library was made (`left_out_before`): GDAT archives, sead's NVN1 primitive programs, one of the two NDSR packs of an NDVE file. A
    // family of its own, because `generic` 2 would split every library again. The `-late` of its name has `split_verdict` ask the games that use `generic` (every one), and only
    // those that hold such a file are split again
    Reader {
        name: "generic-late",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // Monster Boy .glslcobj paired graphics stages (100a5f2)
    Reader {
        name: "glslcobj",
        rev: 1,
        claims: &[".glslcobj"],
        tags: &[],
    },
    // W4 Games Godot 4 Switch PCK v3 archives (.nvn.cache zstd shaders, c0c465fa)
    Reader {
        name: "godot-pck",
        rev: 1,
        claims: &["#47445043", ".pck"],
        tags: &[],
    },
    // Halley asset packs (Wargroove, 100a5f2)
    Reader {
        name: "halley",
        rev: 1,
        claims: &["#48414c4c"],
        tags: &[],
    },
    // Level-5 HBH1 / NXGL single-stage files (100a5f2)
    Reader {
        name: "hbh1",
        rev: 1,
        claims: &["#48424831"],
        tags: &["#HBH1@"],
    },
    // Godot Switch HVP6 archives (.zfx LZO1X effects, 100a5f2)
    Reader {
        name: "hvp",
        rev: 1,
        claims: &[".hvp"],
        tags: &["#HVP@"],
    },
    // id Tech 6/7 IDCL v12 archives (100a5f2)
    Reader {
        name: "idcl",
        rev: 1,
        claims: &["#4944434c"],
        tags: &[],
    },
    // id Tech 6 RES v5 (.index/.pindex + .resources/.patch, DOOM 2016, c0c465fa)
    Reader {
        name: "idtech-res",
        rev: 1,
        claims: &["#05534552", ".index", ".pindex"],
        tags: &[],
    },
    // Alchemy IGA v13 archives (100a5f2)
    Reader {
        name: "iga",
        rev: 1,
        claims: &["#4947411a"],
        tags: &[],
    },
    Reader {
        name: "ipk",
        rev: 4, // 4: directory-first UbiArt IPK v5 entries (dc860a5eb)
        claims: &["#50ec12ba"],
        tags: &[],
    },
    // Keen / Kaiko's KPKl and bKPK archives (keen_pak.rs, 99250a1a). Darksiders Warmastered Edition's is in `main`, which no record tells of: the packs its engine keeps beside it (`.oppc`)
    // are what a library made before is known by
    Reader {
        name: "keen-pak",
        rev: 1,
        claims: &[".oppc"],
        tags: &["#KPK@"],
    },
    // Kha / Kinc Haxe base64 shaders embedded in main (CrossCode, c0c465fa)
    Reader {
        name: "kha",
        rev: 1,
        claims: &[],
        tags: &["#KHA@"],
    },
    Reader {
        name: "kit",
        rev: 1,
        claims: &[".kit"],
        tags: &[],
    },
    Reader {
        name: "kpka",
        rev: 2, // 2: 4th SDF layout (Kunitsu-Gami NVN2) and stage disambiguation (12809b7d)
        claims: &["#4b504b41"],
        tags: &[],
    },
    // the RE Engine SDF layout `kpka` did not know before nxnative 76392a5e (Street Fighter 6): given to a library with a KPKA archive and no shader from an SDF file of several entries
    // (`add_labels`). A family of its own, because `kpka` 3 would split every RE Engine game again
    Reader {
        name: "kpka-late",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // Team Ninja databin / patchbin tdpack streams (100a5f2)
    Reader {
        name: "ktgl-databin",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // Team Ninja .lnk archives (DEAD OR ALIVE Xtreme 3 Scarlet, ktgl_lnk_shaders)
    Reader {
        name: "ktgl-lnk",
        rev: 1,
        claims: &[".lnk"],
        tags: &[],
    },
    // Liquid Engine (Frostpunk) .idx/.str/.dat archives (100a5f2)
    Reader {
        name: "liquid",
        rev: 1,
        claims: &[".idx"],
        tags: &["#LIQUID@"],
    },
    Reader {
        name: "lspk",
        rev: 1,
        claims: &[".pak"],
        tags: &["#BSHD#"],
    },
    // Metalhead's PhyreEngine archives (metaltech.rs, b51de5c6: Super Mega Baseball 3), no shader found before. The files hold a raw deflate stream, so nothing at their start tells them
    Reader {
        name: "metaltech",
        rev: 1,
        claims: &[".mt"],
        tags: &[],
    },
    // MT Framework ARC v7 / v9 and SPK packages, headed or contiguous (c931e584)
    Reader {
        name: "mtarc",
        rev: 1,
        claims: &["#41524300"],
        tags: &["#MTSPK@"],
    },
    Reader {
        name: "mvgl",
        rev: 2, // 2: <stem>_vp.shad / <stem>_fp.shad pairing and Media.Vision NXSH header kind (100a5f2)
        claims: &["#4d444231", ".mvgl", ".shad"],
        tags: &["#NXSH@"],
    },
    // Next Level Games .dict + .data / .patch archives (Luigi's Mansion 3, Mario Strikers: Battle League) and NLG1/HSOG (Luigi's Mansion 2 HD, c0c465fa)
    Reader {
        name: "nlg",
        rev: 2, // 2: NLG1 / HSOG shaders (c0c465fa)
        claims: &["#5824f3a9", ".dict"],
        tags: &["#NLG"],
    },
    // Level-5 NNDXDHSC single-stage NVN/NVN2 shaders (.vsb/.fsb/.gsb/.esb/.csb, c0c465fa)
    Reader {
        name: "nndxdhsc",
        rev: 1,
        claims: &["#4e4e4458"],
        tags: &["#NNDXDHSC"],
    },
    // Sega Fenrir's HSPK packages and NSGZ records (f90ba1de); the records are found in main too
    Reader {
        name: "nsgz",
        rev: 1,
        claims: &["#4853504b"],
        tags: &["#NSGZ@"],
    },
    // NXCX texture archives searched in chunks (0ec204f5)
    Reader {
        name: "nxcx",
        rev: 1,
        claims: &["#4e584358"],
        tags: &[],
    },
    Reader {
        name: "nxsd",
        rev: 1,
        claims: &["#4e585344"],
        tags: &["#NXSD@"],
    },
    // Super Evil Megacorp's PAK2 v1.1 archives: RSC0 resources holding whole GLSLC outputs (2b67b381)
    Reader {
        name: "pak2",
        rev: 2, // 2: 8-byte PAK2 v1.1 magic + zero high count word, u64 count (12809b7d)
        claims: &["#50414b32"],
        tags: &["#RSC0@"],
    },
    // Ryu Ga Gotoku PARC v2 archives and embedded SLLZ streams (100a5f2)
    Reader {
        name: "parc",
        rev: 2, // 2: 9f59267e sync
        claims: &["#50415243"],
        tags: &["#SLLZ@"],
    },
    Reader {
        name: "pdat",
        rev: 1,
        claims: &["#50444154"],
        tags: &["#PMAP@"],
    },
    Reader {
        name: "phyre",
        rev: 4, // 4: length-prefixed stage records past +8 (Thumper cache/shaders.nx, f2b414c1d)
        claims: &["#52594850", "#5650414b", "#52465820", ".phyre"], // RYHP, VPAK, Remedy's RFX (read since SPLIT_REV 10, which split every library again)
        tags: &["#PHYRE@"],
    },
    // Kylotonn's PPKG v2 packages: their .PFX effects (2b67b381)
    Reader {
        name: "ppkg",
        rev: 1,
        claims: &["#504b5047"],
        tags: &["#PFX@"],
    },
    // RAGE WAD v1 out.wad.nx, VFP GLSLC arrays (19c5379d)
    Reader {
        name: "rage-wad",
        rev: 1,
        claims: &["#57414401"],
        tags: &["#VFP@"],
    },
    // REDengine 3 RDHS material caches and FZLC static caches (a4c82979)
    Reader {
        name: "redengine",
        rev: 3, // 2: REDengine 4 NVN2 caches (2b67b381); 3: REDengine 3 Switch 2 RDHS v5 caches + HCXT/POTATO70/CC3W/CS3W/CSPW skips (100a5f2)
        claims: &["#465a4c43", ".cache"],
        tags: &["#RDHS5@"],
    },
    // RenderDragon's bgfx v5 material files with NVN payloads (2b67b381)
    Reader {
        name: "renderdragon",
        rev: 1,
        claims: &["#1ada110a"],
        tags: &[],
    },
    Reader {
        name: "rpf6",
        rev: 2, // 2: Ounce Switch 2 key_from_immediates + NVN2 rgxd (100a5f2)
        claims: &["#52504636"],
        tags: &[],
    },
    // Glacier RPKG v2 base archives (Hitman / Switch 2 NVN2 MATE materials)
    Reader {
        name: "rpkg",
        rev: 2, // 2: Glacier's quad vertex programs in main (`glslc::glacier_embedded`, scanned when main names `.rpkg`)
        claims: &["#324b5052"],
        tags: &[".MATE"],
    },
    // Saber Interactive Switch shader caches inside ZIPs (100a5f2)
    Reader {
        name: "saber",
        rev: 2, // 2: index entries with hash suffixes, no +12 == 1 check, `nx64_*.sdc` (4a226034)
        claims: &[],
        tags: &["#SDC@"],
    },
    // Blind Squirrel's shadercache.nx (BioShock Remastered, BioShock 2 Remastered; bd3fc779): no magic, zlib blocks
    Reader {
        name: "shadercache-nx",
        rev: 1,
        claims: &[".nx"],
        tags: &["#NXBLK@"],
    },
    // GIANTS SHARC v11, raw LZMA1 members (f3950c50)
    Reader {
        name: "sharc",
        rev: 1,
        claims: &["#52414853"],
        tags: &[],
    },
    // Super Smash Bros. Ultimate's data.arc (smash_arc.rs): its magic; the extension is MT Framework's ARC archives' too
    Reader {
        name: "smash-arc",
        rev: 2, // 2: 9f59267e sync
        claims: &["#10325476"],
        tags: &[],
    },
    Reader {
        name: "snowdrop",
        rev: 4, // 3: SDF v23 BERG\x17 raw LZ4 cache blocks (100a5f2); 4: WEST v43 + NVN2 single pass
        claims: &["#42455247"],
        tags: &["#SNOWDROP@"],
    },
    // Spelunky 2's ChaCha-hashed archive embedded in main (spelunky_assets.py, 2b67b381)
    Reader {
        name: "spelunky",
        rev: 1,
        claims: &[],
        tags: &["#spel2:/Data/ShadersNX/"],
    },
    // Telltale .ttarch2 ZCTT / NCTT archives (c714bb92)
    Reader {
        name: "telltale",
        rev: 1,
        claims: &["#5a435454", "#4e435454"],
        tags: &["#TTFX@"],
    },
    // Foundation Engine Tiger archives (.000.tiger, 100a5f2)
    Reader {
        name: "tiger",
        rev: 1,
        claims: &[".tiger"],
        tags: &["#TIGER@"],
    },
    // Game Freak's Trinity packs (trinity.rs): data.trpfs ('ONEPACK') and its descriptor data.trpfd
    Reader {
        name: "trinity",
        rev: 3, // 2: Oodle Mermaid entries; 3: packs with no file the descriptor lists are skipped (4a226034)
        claims: &["#4f4e4550", ".trpfs", ".trpfd"],
        tags: &[".trpfs#"],
    },
    // TT Games' CC4 DATs have no magic at their start: a DAT is classified by its index. No claim: a `.dat#...` kind no reader recognised is not one (a claim of `.dat` would split
    // every library with any unknown .dat again)
    Reader {
        name: "ttdat",
        rev: 6, // 2: OODL chunks; 3: layout -11 and RFPK compression (100a5f2); 4: layout -12 (12809b7d); 5: LZ2K, ZIPX, ZLIB and LZMA chunks; 6: duplicate CC4 hashes (4a226034)
        claims: &[],
        tags: &[],
    },
    Reader {
        name: "ue3",
        rev: 6, // 3..5: wide/compact/Oodle; 6: wrapped .xxx/.upk, compact v2, 727/78 LZ4 + DNBC (100a5f2)
        claims: &["#424d5347", "#c1832a9e"],
        tags: &["#UE3@"],
    },
    Reader {
        name: "unity",
        rev: 4, // 2: the Unity 2017.2 Shader layout (de4ca24d); 3: 2020.1 / 5.5 compute / 5.6 trees, compute variants of other renderers left out (2b67b381); 4: Switch 2 NVN2 0x94-byte header (12809b7d)
        claims: &["#556e6974"],
        tags: &[],
    },
    // what `unity` left out until 2026-12-23 (`unity_bundle::left_out_before`): bundles over 1 GiB unpacked (Ori and the Blind Forest) and four Unity layouts (Fe, Boomerang Fu,
    // Richman 4 Fun, LANGRISSER I & II). A family of its own, because `unity` 5 would split every Unity game again and no record says that a file was left out
    Reader {
        name: "unity-late",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // whole bundles under an XOR mask of 4 bytes (`unity::xor_mask`, 94a35a61: RichMan 10's 374 `.bytes` files), given beside `unity`: only a game that holds one is split again. A claim
    // of their first bytes would also split the games whose unknown kinds were too many to write down
    Reader {
        name: "unity-late-xor",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    Reader {
        name: "unreal-pak",
        rev: 10, // 5: Oodle / LZ5; 6: v5/v6 + compact v6, deleted entries, encrypted IoStore key_guid, Oodle {u64,u32} framing (100a5f2); 7: LSLG RT modules, LZ4 sage_record, .ini skip (12809b7d); 8: Gzip and Zstd IoStore blocks; 9: UE4-mesh sage_record frequency table (9f59267e); 10: Switch 2 LSLG records inline and as ray hit groups, ray shaders left out of the choice of that table, two more forms of RTCore metadata
        claims: &[".pak", ".ushaderbytecode", ".utoc", ".ucas"],
        tags: &["#UE"],
    },
    // the Unreal shader archives an add-on brings in its own paks and IoStore containers, not read until split.rs had its add-on pass: given for such a container in a DLC root
    // (`classify_files`). A family of its own, because a new revision of `unreal-pak` splits every Unreal game again. The `-late` of its name has `split_verdict` ask the games that use `unreal-pak`
    Reader {
        name: "unreal-pak-late",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // Virtuos VBF archives (vbf.py), refused before
    Reader {
        name: "vbf",
        rev: 1,
        claims: &["#5352594b"],
        tags: &[],
    },
    // Visual Concepts' numbered ZIP stores beside a `0A` index, and the same entries in main (visual_concepts.py, 2b67b381)
    Reader {
        name: "vc",
        rev: 2, // 2: Oodle legacy LZNA (method 27)
        claims: &["#bfb300aa"],
        tags: &["#VC@"],
    },
    // Cornfox & Bros.' VFS2 archives (ba82ccb9)
    Reader {
        name: "vfs2",
        rev: 1,
        claims: &["#56465332"],
        tags: &[],
    },
    // Level-5 VFS3 archives (100a5f2)
    Reader {
        name: "vfs3",
        rev: 1,
        claims: &["#56465333"],
        tags: &[],
    },
    // Their early form (Ni no Kuni: Wrath of the White Witch), no shader found before
    Reader {
        name: "vfs3-early",
        rev: 2, // 2: 9f59267e sync (wide 40-byte records)
        claims: &["#56465333"],
        tags: &[],
    },
    Reader {
        name: "zip",
        rev: 6, // 3: ZIP64, BZip2 (12), LZMA (14); 4: Saber padded stored members & .sdc caches (100a5f2); 5: CryEngine empty Deflate placeholders & backslash names (c0c465fa); 6: `nx64_*.sdc` (4a226034)
        claims: &["#504b0304", "#565a4950"],
        tags: &[],
    },
    // XNB files behind their length and a zlib stream (Owlboy's effects, 98ef88f5). Not `zxnb` 3: Tribute Games' libraries stay as they are
    Reader {
        name: "xnz",
        rev: 1,
        claims: &[".xnz"],
        tags: &[],
    },
    // Yacht Club Games' YCD v8 packs (`.pak.yc`, Mina the Hollower; 4a226034)
    Reader {
        name: "ycd",
        rev: 1,
        claims: &["#59434400", ".yc"],
        tags: &[],
    },
    // Saber's Switch 2 shader caches (`saber::is_switch2`, a868b5c0: SnowRunner), given beside `zip`: their names and their NVN2 records were not read. `saber` is at the same revision, as
    // its Switch games read as before
    Reader {
        name: "zip-late-ounce",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // ZIP archives with Oodle members (method 15, 734849b4: Kingdom Come: Deliverance), given beside `zip`. No library was ever made of such a game, as the split ended there: the name is for
    // the next revision, and has a split that stopped there start its jobs again (`split::memo_version`)
    Reader {
        name: "zip-oodle",
        rev: 1,
        claims: &[],
        tags: &[],
    },
    // Tribute Games' raw-DEFLATE XNB (.zxnb) effects with MonoGame MGFX version 10 (3bcf8213, 551228c9)
    Reader {
        name: "zxnb",
        rev: 2, // 2: XNB LZX (ContentCompressedLzx)
        claims: &[".zxnb"],
        tags: &[],
    },
];

/// The revisions a library split before records existed (SPLIT_REV 3, no `split-revs` row) is taken to have
pub const LEGACY: &[(&str, u32)] = &[
    ("apf", 1),
    ("generic", 1),
    ("ipk", 1),
    ("kit", 1),
    ("kpka", 1),
    ("phyre", 1),
    ("snowdrop", 1),
    ("ue3", 1),
    ("unity", 1),
    ("zip", 1),
];

/// how many first-byte kinds of one extension the record keeps before it says `<ext>#*`
pub const MAGICS_PER_EXT: usize = 8;

/// `apf=1 falcom=1 ...`: this build's revisions, sorted by name
pub fn revisions() -> String {
    let m: BTreeMap<&str, u32> = READERS.iter().map(|r| (r.name, r.rev)).collect();
    m.iter()
        .map(|(n, r)| format!("{n}={r}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What one split needed: the reader families it used and the kinds of the files no reader recognised
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub uses: BTreeSet<String>,
    /// extension → first-byte kinds (`None`: more than [`MAGICS_PER_EXT`])
    pub unknown: BTreeMap<String, Option<BTreeSet<String>>>,
}

impl Record {
    pub fn add_unknown(&mut self, ext: &str, magic: &str) {
        let e = self
            .unknown
            .entry(ext.to_string())
            .or_insert_with(|| Some(BTreeSet::new()));
        if let Some(set) = e {
            set.insert(magic.to_string());
            if set.len() > MAGICS_PER_EXT {
                *e = None;
            }
        }
    }

    /// the families whose tags this shader label carries
    pub fn add_label(&mut self, label: &str) {
        if label.contains(crate::readers::TAG) {
            return; // a reader installed over the air: it has its own row, and its labels may look like any other's
        }
        for r in READERS {
            if r.tags.iter().any(|t| has_tag(label, t)) {
                self.uses.insert(r.name.to_string());
            }
        }
    }

    /// the families that only the labels of the whole library tell
    pub fn add_labels<'a>(&mut self, labels: impl IntoIterator<Item = &'a str>) {
        let mut several = false;
        for l in labels {
            self.add_label(l);
            several |= sdf_of_several(l);
        }
        // No shader from a second SDF entry: the layout of the game's SDF files was not known. (Those of one entry could be read all the same: Kunitsu-Gami's layout reads them alike)
        if self.uses.contains("kpka") && !several {
            self.uses.insert("kpka-late".into());
        }
    }

    pub fn merge(&mut self, o: &Record) {
        self.uses.extend(o.uses.iter().cloned());
        for (e, kinds) in &o.unknown {
            match kinds {
                None => {
                    self.unknown.insert(e.clone(), None);
                }
                Some(k) => {
                    for m in k {
                        self.add_unknown(e, m);
                    }
                }
            }
        }
    }

    /// the `unknown` row: `<ext>#<magic>` words, sorted
    pub fn unknown_text(&self) -> String {
        let mut v = Vec::new();
        for (e, kinds) in &self.unknown {
            match kinds {
                None => v.push(format!("{e}#*")),
                Some(k) => v.extend(k.iter().map(|m| format!("{e}#{m}"))),
            }
        }
        v.join(" ")
    }

    /// The record file: `revs`, `uses` and `unknown` rows (tab-separated), this build's revisions
    pub fn text(&self) -> String {
        format!(
            "revs\t{}\nuses\t{}\nunknown\t{}\n",
            revisions(),
            self.uses.iter().cloned().collect::<Vec<_>>().join(" "),
            self.unknown_text()
        )
    }
}

/// `<file>#SDF#var<i>` with i > 0: a shader of an RE Engine definition of several entries (jobs.rs)
fn sdf_of_several(label: &str) -> bool {
    label.rsplit_once("#SDF#var").is_some_and(|(_, i)| i != "0")
}

/// `#UE` must not match the Unreal Engine 3 reader's `#UE3@`
fn has_tag(label: &str, tag: &str) -> bool {
    if tag != "#UE" {
        return label.contains(tag);
    }
    label
        .match_indices("#UE")
        .any(|(i, _)| !label[i + 3..].starts_with("3@"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// `os.path.splitext`'s extension of the last path component, lower case (`""` when there is none)
fn ext_of(rel: &str) -> String {
    let base = rel.rsplit('/').next().unwrap_or(rel);
    let trimmed = base.trim_start_matches('.');
    match trimmed.rfind('.') {
        Some(i) => trimmed[i..].to_ascii_lowercase(),
        None => String::new(),
    }
}

/// A file of a CASC folder: `build_key.txt`, a manifest, an archive `<chunk>-<archive>.data`
fn casc_name(lower: &str) -> bool {
    let base = lower.rsplit('/').next().unwrap_or(lower);
    base == "build_key.txt"
        || base.ends_with(".psv")
        || (base.len() == 16 && base.ends_with(".data") && base.as_bytes()[2] == b'-')
}

/// What a top-level file is to the split: `Ok(families)` the readers that take it, `Err((ext, magic))` none (an unknown kind)
pub fn classify_source(rel: &str, src: &dyn Source) -> Result<Vec<&'static str>, (String, String)> {
    let len = src.len();
    let head = src.read(0, 0x100).unwrap_or_default();
    let h = |a: usize, b: usize| head.get(a..b.min(head.len())).unwrap_or(&[]);
    let lower = rel.to_ascii_lowercase();
    let mut out: Vec<&'static str> = Vec::new();
    let h4 = h(0, 4);
    if crate::gdat::is_gdat(h(0, 12)) {
        out.push("gdat");
    } else if crate::easf::recognizes(h(0, 8)) {
        out.push("ea");
    } else if h4 == crate::cpk::CPK_MAGIC && lower.ends_with(".cpk") {
        out.push("cpk");
    } else if lower.ends_with(".cpk") && crate::cpk::is_d3cpk(h(0, 8)) {
        out.push("d3cpk");
    } else if h(0, 8) == crate::smash_arc::MAGIC.as_slice() {
        out.push("smash-arc");
    } else if h(0, 8) == crate::trinity::MAGIC.as_slice() || lower.ends_with(".trpfd") {
        out.push("trinity");
    } else if lower.ends_with(".drp") || h4 == b"YS\x0e\x7f" {
        out.push("drp");
    } else if h4 == b"CPCK" || lower.ends_with(".fxcb") {
        out.push("cpck");
    } else if h4 == b"GDPC" && lower.ends_with(".pck") {
        out.push("godot-pck");
    } else if h4 == crate::idtech_res::MAGIC
        && (lower.ends_with(".index") || lower.ends_with(".pindex"))
    {
        out.push("idtech-res");
    } else if h(0, 8) == crate::nvn::NNDXDHSC {
        out.push("nndxdhsc");
    } else if lower.ends_with(".glslcobj") {
        out.push("glslcobj");
    } else if lower.ends_with(".tiger") {
        out.push("tiger");
    } else if h(0, 8) == crate::iga::MAGIC {
        out.push("iga");
    } else if h(0, 8) == crate::ycd::MAGIC && lower.ends_with(".pak.yc") {
        out.push("ycd");
    } else if h4 == b"PARC" && crate::parc::archive_endian(h(0, 12)).is_some() {
        out.push("parc");
    } else if h(0, 16) == crate::bpak::BPAK_SHADER {
        out.push("bpak");
    } else if h(0, 8) == crate::halley_pack::MAGIC {
        out.push("halley");
    } else if h(0, 8) == crate::idcl::MAGIC {
        out.push("idcl");
    } else if lower.ends_with(".idx") && h(0, 3) == crate::liquid::MAGIC {
        out.push("liquid");
    } else if lower.ends_with(".hvp") && h(0, 8) == crate::hvp::HVP6 {
        out.push("hvp");
    } else if h(0, 12) == crate::vfs3::HEADER {
        out.push("vfs3");
    } else if crate::vfs3_early::is_early(h(0, 12)) {
        out.push("vfs3-early");
    } else if h4 == crate::nvn::HBH1 {
        out.push("hbh1");
    } else if h(0, 16) == crate::ktgl::KTGL_DATABIN
        && matches!(lower.rsplit('/').next(), Some("databin" | "patchbin"))
    {
        out.push("ktgl-databin");
    } else if crate::ktgl::is_ktgl_lnk(&head, &lower) {
        out.push("ktgl-lnk");
    } else if crate::keen_pak::MAGICS.iter().any(|m| h4 == *m) {
        out.push("keen-pak");
    } else if h4 == crate::nxsd::MAGIC {
        out.push("nxsd");
    } else if h4 == crate::nlg::NLG_MAGIC {
        out.push("nlg");
    } else if h(0, 9) == crate::forge::MAGIC || h(0, 12) == crate::forge::ANVIL_CODE {
        out.push("forge");
    } else if h4 == crate::vfs2::MAGIC {
        out.push("vfs2");
    } else if h(0, 8) == crate::dbx::MAGIC {
        out.push("dbx");
    } else if h4 == b"HSPK" {
        out.push("nsgz");
    } else if lower.ends_with(".mt")
        || (rel.ends_with(".mt.index") && crate::metaltech::index_of(src).is_some())
    {
        out.push("metaltech");
    } else if lower.ends_with(".zxnb") {
        out.push("zxnb");
    } else if lower.ends_with(".xnz") {
        out.push("xnz");
    } else if lower.ends_with(".nx")
        && crate::archive::shadercache_nx_framing_by(len, &mut |o, n| {
            src.read(o, n).unwrap_or_default()
        })
        .is_some()
    {
        out.push("shadercache-nx");
    } else if h4 == [0x50, 0xec, 0x12, 0xba] {
        out.push("ipk");
    } else if h4 == crate::apf::MAGIC {
        out.push("apf");
    } else if h4 == crate::telltale::TTCZ || h4 == crate::telltale::TTCN {
        out.push("telltale");
    } else if h4 == crate::sharc::MAGIC {
        out.push("sharc");
    } else if h4 == crate::redengine::FZLC
        || !matches!(
            crate::redengine::cache_kind(src, h(0, 16), rel),
            Ok(crate::redengine::CacheKind::No)
        )
        || (lower.ends_with(".archive") && h(0, 8) == b"RDAR\x0c\0\0\0")
        || (lower.ends_with(".bundle") && h(0, 8) == b"POTATO70")
        || (lower.ends_with(".cache") && matches!(h4, b"CC3W" | b"CS3W"))
        || (lower.ends_with(".w3speech") && matches!(h4, b"CPSW" | b"CSPW"))
    {
        out.push("redengine");
    } else if h(0, 8) == crate::bethesda::BSA105 {
        out.push("bethesda");
    } else if h(0, 8) == crate::ppkg::PPKG2 {
        out.push("ppkg");
    } else if h(0, 8) == crate::pak2::PAK2 && h(12, 16) == [0, 0, 0, 0] {
        out.push("pak2");
    } else if h4 == b"DCX\0"
        && (lower.ends_with(".shaderbnd.dcx") || lower.ends_with(".shaderbdlebnd.dcx"))
    {
        out.push("fromsoft");
    } else if lower.rsplit('/').next() == Some("bundle_db.blb") {
        out.push("diesel");
    } else if h(0, 8) == crate::renderdragon::RENDERDRAGON_MATERIAL {
        out.push("renderdragon");
    } else if lower.rsplit('/').next() == Some("0a") && h4 == crate::vc::INDEX {
        out.push("vc");
    } else if lower.ends_with("data/shaders/shader.dat") {
        out.push("bl");
    } else if h4 == crate::rage_wad::MAGIC
        && lower.rsplit('/').next() == Some(crate::rage_wad::NAME)
    {
        out.push("rage-wad");
    } else if crate::nxcx::is_nxcx(h(0, 16)) {
        out.push("nxcx");
    } else if h4 == b"SRYK" {
        out.push("vbf");
    } else if h4 == crate::archive::MTARC {
        out.push("mtarc");
    } else if h4 == b"BAHS" {
        out.push("bahs");
    } else if h4 == b"BERG" {
        out.push("snowdrop");
    } else if h4 == b"BMSG" || h4 == [0xc1, 0x83, 0x2a, 0x9e] {
        out.push("ue3");
    } else if h4 == crate::frostbite::TOC_MAGIC {
        out.push("frostbite");
    } else if h4 == crate::falcom::PKA_MAGIC {
        out.push("falcom");
    } else if h4 == crate::mvgl::MAGIC {
        out.push("mvgl");
    } else if h4 == b"KPKA" && lower.ends_with(".pak") {
        out.push("kpka");
    } else if lower.ends_with(".pak")
        && len >= 8
        && src
            .read(len - 8, 8)
            .is_ok_and(|t| t.len() == 8 && &t[4..] == crate::lspk::MAGIC)
    {
        out.push("lspk");
    } else if h4 == crate::pdat::MAGIC {
        out.push("pdat");
    } else if h4 == crate::rpf6::MAGIC && len >= 16 {
        out.push("rpf6");
    } else if h(0, 5) == crate::rpkg::MAGIC.as_slice() {
        out.push("rpkg");
    } else if h4 == crate::cra::MAGIC || h(0, 6) == b"NARC\xfe\xff" {
        out.push("cra");
    } else if casc_name(&lower) {
        out.push("casc");
    } else if (lower.ends_with(".pak") && crate::uepak::probe(src).is_some())
        || (lower.ends_with(".utoc") && h(0, 16) == crate::uestore::TOC_MAGIC.as_slice())
    {
        out.push("unreal-pak");
    } else if lower.ends_with(".kit") {
        out.push("kit");
        out.push("phyre"); // Unravel TWO's KIT shards hold Phyre effects
    } else if h4 == b"PK\x03\x04" || h4 == b"VZIP" {
        out.push("zip");
        let entries = crate::jobs::zip_entries(src).unwrap_or_default();
        if entries.iter().any(|e| crate::saber::is_switch2(&e.name)) {
            out.push("zip-late-ounce");
        }
        if entries
            .iter()
            .any(|e| e.method == crate::jobs::OODLE_METHOD)
        {
            out.push("zip-oodle");
        }
    } else if h4 == b"RYHP"
        || h(0, 8) == b"VPAK\x03\x00\x01\x00"
        || h(0, 8) == b"RFX \x09\x00\x00\x00"
        || h(8, 12) == crate::ctl::GFX_MAGIC.as_slice()
        || crate::scan::length_prefixed_code_src(src)
    {
        out.push("phyre");
    } else if head.windows(8).any(|w| w == b"UnityFS\0")
        || (h(8, 11) == [0, 0, 0] && crate::unity::is_serialized(h(0, 48), len))
    {
        out.push("unity");
        if crate::unity_bundle::left_out_before(rel, src) {
            out.push("unity-late");
        }
    } else if crate::unity::xor_mask(h(0, 128), len).is_some() {
        out.push("unity");
        out.push("unity-late-xor");
    } else if h4 == [0, 0, 0, 0]
        && len >= 8 + 0x50
        && matches!(crate::falcom::falcom_pkg(src), Ok(Some(_)))
    {
        out.push("falcom");
    }
    // a TT Games DAT is found by the index its first word points at (`ttdat.index_header`: one it recognises and cannot read is still taken by its reader)
    if lower.ends_with(".dat") && !matches!(crate::ttdat::index_header(src), Ok(None)) {
        out.push("ttdat");
    }
    if lower.ends_with(".datnx") && !matches!(crate::datnx::entries(rel, src), Ok(None)) {
        out.push("datnx");
    }
    if out.is_empty() {
        Err((ext_of(rel), hex(h4)))
    } else {
        Ok(out)
    }
}

/// Does this file start like one that an earlier split left shaders out of without a word: a GDAT archive, sead's NVN1 primitive programs, an NDVE file with a first NDSR pack
/// (only the second one's length was read)
fn left_out_before(src: &dyn Source) -> bool {
    let head = src.read(0, 0x58).unwrap_or_default();
    crate::gdat::is_gdat(&head)
        || crate::nvn::sead_prim_nvn1_head(&head)
        || (head.starts_with(b"NDVE") && crate::bytes::u32le(&head, 8).is_ok_and(|n| n != 0))
}

/// [`classify_source`] of every file, into a record (an unreadable file counts as an unknown kind `<ext>#`). The reads are spread over a few threads: a RomFS image of 186,583
/// files (Ocarina of Time, 26 GB) costs one random read each, about 11 s on one thread on an M1 Pro
pub fn classify_files(files: &[FileRef]) -> Record {
    fn one(files: &[FileRef]) -> Record {
        let mut r = Record::default();
        for f in files {
            match f.loc.open() {
                Ok(src) => {
                    if left_out_before(&src) {
                        r.uses.insert("generic-late".into());
                    }
                    match classify_source(&f.rel, &src) {
                        Ok(fams) => {
                            // root 0 is the game's own (a later version's root, in a split that has one, only adds a name a verdict asks about)
                            if f.root > 0 && fams.contains(&"unreal-pak") {
                                r.uses.insert("unreal-pak-late".into());
                            }
                            r.uses.extend(fams.into_iter().map(String::from));
                        }
                        Err((e, m)) => {
                            r.uses.insert("generic".into());
                            r.add_unknown(&e, &m);
                        }
                    }
                }
                Err(_) => r.add_unknown(&ext_of(&f.rel), ""),
            }
        }
        r
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 8);
    if files.len() < 4096 || threads == 1 {
        return one(files);
    }
    let parts: Vec<Record> = std::thread::scope(|sc| {
        let hs: Vec<_> = files
            .chunks(files.len().div_ceil(threads))
            .map(|c| sc.spawn(move || one(c)))
            .collect();
        hs.into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let mut r = Record::default();
    for p in &parts {
        r.merge(p);
    }
    r
}

/// For a library split before records existed: its game's files classified again (the RomFS, the DLC roots) and the labels of the shader map it has (column 5)
pub fn probe(romfs: &Path, dlc: &[&Path], shader_map: Option<&Path>) -> Result<Record, String> {
    let mut files = Vec::new();
    for (i, root) in std::iter::once(romfs)
        .chain(dlc.iter().copied())
        .enumerate()
    {
        for e in walk_root(root)? {
            files.push(FileRef {
                root: i,
                rel: e.rel,
                loc: e.loc,
            });
        }
    }
    let mut r = classify_files(&files);
    r.uses.insert("generic".into()); // main is always scanned by the generic readers
    let text = shader_map
        .and_then(|m| std::fs::read_to_string(m).ok())
        .unwrap_or_default();
    r.add_labels(text.lines().filter_map(|l| l.splitn(5, '\t').nth(4)));
    Ok(r)
}

/// `probe`, as the record file's text (the rows the pipeline keeps in `pack.txt`)
pub fn probe_text(
    romfs: &Path,
    dlc: &[&Path],
    shader_map: Option<&Path>,
) -> Result<String, String> {
    probe(romfs, dlc, shader_map).map(|r| r.text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_and_kinds() {
        let mut r = Record::default();
        r.add_label("/a.pak#Game/M.uexp#UE3a0");
        assert!(r.uses.contains("unreal-pak"));
        let mut r = Record::default();
        r.add_label("/Engine/Cache.bin#UE3@1c0");
        assert_eq!(r.uses.iter().collect::<Vec<_>>(), ["ue3"]);
        for i in 0..20 {
            r.add_unknown(".bin", &format!("{i:08x}"));
        }
        r.add_unknown("", "00000000");
        assert_eq!(r.unknown_text(), "#00000000 .bin#*");
        assert!(r.text().starts_with(
            "revs\tapf=2 bahs=3 bethesda=2 bl=1 bpak=1 casc=1 codecs=1 cpck=1 cpk=2 cra=3 d3cpk=1 datnx=2 dbx=1 diesel=1 drp=2 ea=3 falcom=1 forge=3 fromsoft=2 frostbite=3 gdat=1 generic=1 generic-late=1 glslcobj=1 godot-pck=1 halley=1 hbh1=1 hvp=1 idcl=1 idtech-res=1 iga=1 ipk=4 keen-pak=1 kha=1 kit=1 kpka=2 kpka-late=1 ktgl-databin=1 ktgl-lnk=1 liquid=1 lspk=1 metaltech=1 mtarc=1 mvgl=2 nlg=2 nndxdhsc=1 nsgz=1 nxcx=1 nxsd=1 pak2=2 parc=2 pdat=1 phyre=4 ppkg=1 rage-wad=1 redengine=3 renderdragon=1 rpf6=2 rpkg=2 saber=2 shadercache-nx=1 sharc=1 smash-arc=2 snowdrop=4 spelunky=1 telltale=1 tiger=1 trinity=3 ttdat=6 ue3=6 unity=4 unity-late=1 unity-late-xor=1 unreal-pak=10 unreal-pak-late=1 vbf=1 vc=2 vfs2=1 vfs3=1 vfs3-early=2 xnz=1 ycd=1 zip=6 zip-late-ounce=1 zip-oodle=1 zxnb=2"
        ));
        let mut r2 = Record::default();
        r2.add_label("/c.fxcb#CPCKdeadbeef");
        r2.add_label("main#KHA@0x100");
        r2.add_label("/a.vsb#NNDXDHSC");
        assert!(
            r2.uses.contains("cpck") && r2.uses.contains("kha") && r2.uses.contains("nndxdhsc")
        );
        assert_eq!(ext_of("Data/x.Fx.PHYRE"), ".phyre");
        assert_eq!(ext_of("Data/.hidden"), "");
    }

    #[test]
    fn every_legacy_family_exists_and_names_are_unique() {
        let names: BTreeSet<&str> = READERS.iter().map(|r| r.name).collect();
        assert_eq!(names.len(), READERS.len());
        for (n, _) in LEGACY {
            assert!(names.contains(n), "{n}");
        }
    }
}
