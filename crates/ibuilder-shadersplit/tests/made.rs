//! A split of files a test makes, with its record, and what this app says of the library an earlier version made of the same files.

use crate::record::{Real, rows_of};
use ibuilder_pipeline::shaders::{SplitVerdict, split_verdict};
use ibuilder_shadersplit::ctl::{CTL_MAGIC, St};
use ibuilder_shadersplit::{
    NoGate, OodleDecoder, Ruzstd, SplitOptions, SplitStats, split, split_version,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) struct Made {
    root: PathBuf,
    pub stats: SplitStats,
    /// the record, as the library keeps it
    pub rows: BTreeMap<String, String>,
    /// the shader map's (stage, source) columns, by source
    pub found: Vec<(String, String)>,
    pub log: Vec<String>,
}

impl Drop for Made {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// a `main` of 0x100 bytes with nothing in it
pub(crate) fn empty_main() -> Vec<u8> {
    let mut nso = vec![0u8; 0x100];
    nso[..4].copy_from_slice(b"NSO0");
    nso
}

pub(crate) fn split_files(tag: &str, files: &[(&str, Vec<u8>)]) -> Made {
    split_with(tag, files, &empty_main(), None).unwrap()
}

pub(crate) fn split_with(
    tag: &str,
    files: &[(&str, Vec<u8>)],
    main: &[u8],
    oodle: Option<&dyn OodleDecoder>,
) -> Result<Made, String> {
    static N: AtomicUsize = AtomicUsize::new(0); // the tests run side by side
    let root = ibuilder_testkit::temp_dir().join(format!(
        "ibuilder-shadersplit-made-{tag}-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let (romfs, prof) = (root.join("RomFS"), root.join("profile"));
    std::fs::create_dir_all(&romfs).unwrap();
    for (rel, d) in files {
        let p = romfs.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, d).unwrap();
    }
    std::fs::create_dir_all(prof.join("0100TESTTEST0000")).unwrap();
    std::fs::write(
        prof.join("0100TESTTEST0000/game.tsv"),
        "title_id\t0100TESTTEST0000\nshader_groups\t/=data\nshader_note\tmade by the test\n",
    )
    .unwrap();
    let nso = root.join("main");
    std::fs::write(&nso, main).unwrap();
    let (pkg, tables, rec) = (root.join("pkg"), root.join("tables"), root.join("record"));
    let mut o = SplitOptions::single(&romfs, &nso, &pkg, &tables, &prof, "0100TESTTEST0000");
    o.jobs = 2;
    o.oodle = oodle;
    o.record = Some(&rec);
    let log = Mutex::new(Vec::new());
    let r = split(&o, &Ruzstd, &NoGate, &|l| {
        log.lock().unwrap().push(l.to_string())
    });
    let stats = match r {
        Ok(s) => s,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&root);
            return Err(e.to_string());
        }
    };
    let map = std::fs::read_to_string(tables.join("shader_map.tsv")).unwrap();
    let mut found: Vec<(String, String)> = map
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            Some((c.get(2)?.to_string(), c.get(4)?.to_string()))
        })
        .filter(|(stage, _)| stage != "stage") // the column names
        .collect();
    found.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    let rows = rows_of(&std::fs::read_to_string(&rec).unwrap());
    Ok(Made {
        stats,
        rows,
        found,
        log: log.into_inner().unwrap(),
        root,
    })
}

impl Made {
    fn verdict(&self, rows: &BTreeMap<String, String>, map: Option<&Path>) -> SplitVerdict {
        split_verdict(
            Some(&Real),
            rows,
            &split_version(),
            &self.root.join("RomFS"),
            &[] as &[PathBuf],
            map,
        )
    }

    /// Is the library that the version before the reader families `new` made of these files split again, and why? `kinds`: the kinds of files that version recognised no reader for;
    /// `map`: its shader map's sources (None: this version's own map)
    pub fn split_again(&self, new: &[&str], kinds: &str, map: Option<&[&str]>) -> Option<String> {
        assert_eq!(self.verdict(&self.rows, None), SplitVerdict::Current);
        let named = |w: &&str| !new.contains(&w.split('=').next().unwrap());
        let keep = |k: &str| {
            let v: Vec<&str> = self.rows[k].split(' ').filter(named).collect();
            v.join(" ")
        };
        let mut before = self.rows.clone();
        before.insert("split-revs".into(), keep("split-revs"));
        before.insert("split-uses".into(), keep("split-uses"));
        if !kinds.is_empty() {
            before.insert("split-unknown".into(), kinds.into());
        }
        assert_ne!(before["split-revs"], self.rows["split-revs"]);
        let own = self.root.join("tables/shader_map.tsv");
        let path = match map {
            None => own,
            Some(sources) => {
                let p = self.root.join("map-before.tsv");
                let text: String = sources
                    .iter()
                    .map(|s| format!("key\t0\tvertex\tdata\t{s}\n"))
                    .collect();
                std::fs::write(&p, text).unwrap();
                p
            }
        };
        match self.verdict(&before, Some(&path)) {
            SplitVerdict::Stale(why) => Some(why),
            SplitVerdict::Kept(kept) => {
                // written down: the game is not asked again
                before.extend(kept);
                assert_eq!(
                    self.verdict(&before, Some(&path)),
                    SplitVerdict::Current,
                    "{before:?}"
                );
                None
            }
            v => panic!("{v:?}"),
        }
    }
}

/// `(stage, source)` pairs, as [`Made::found`] has them
pub(crate) fn sources(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// an NVN2 program of stage `st`: a control section of 0xe0 bytes (its length at +0x30, the code's at +0x44) and 0x100 bytes of code
pub(crate) fn nvn2(seed: u8, st: St) -> (Vec<u8>, Vec<u8>) {
    let (mut ctl, mut code) = (vec![0u8; 0xe0], vec![seed; 0x100]);
    let mut put = |at: usize, v: u32| ctl[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put(4, 0xc9);
    put(0x30, 0xe0);
    put(0x44, 0x100);
    if st == St::Cs {
        for (i, v) in [32, 1, 1].into_iter().enumerate() {
            put(0x58 + 4 * i, v); // the thread group
        }
        ctl[0x56] = 5;
    } else {
        let sph: u32 = if st == St::Vs { 0x461 } else { 0x1461 };
        code[..4].copy_from_slice(&sph.to_le_bytes());
    }
    ctl[..4].copy_from_slice(&CTL_MAGIC);
    (ctl, code)
}

/// a member of a ZIP archive: `packed` is what the archive holds of `data`
pub(crate) struct Member<'a> {
    pub name: &'a str,
    /// the name in the member's own header
    pub local: &'a str,
    pub method: u16,
    pub packed: Vec<u8>,
    pub data: &'a [u8],
}

pub(crate) fn zip(members: &[Member<'_>]) -> Vec<u8> {
    let (mut d, mut dir) = (Vec::new(), Vec::new());
    for m in members {
        let at = d.len() as u32;
        let mut fields = Vec::new(); // from the flags to the unpacked length
        for v in [0, m.method, 0, 0] {
            fields.extend(v.to_le_bytes());
        }
        for v in [
            crc32fast::hash(m.data),
            m.packed.len() as u32,
            m.data.len() as u32,
        ] {
            fields.extend(v.to_le_bytes());
        }
        let version: u16 = if m.method == 15 { 64 } else { 20 };
        d.extend(b"PK\x03\x04");
        d.extend(version.to_le_bytes());
        d.extend(&fields);
        d.extend((m.local.len() as u16).to_le_bytes());
        d.extend([0; 2]);
        d.extend(m.local.as_bytes());
        d.extend(&m.packed);
        dir.extend(b"PK\x01\x02");
        dir.extend([version, version].map(u16::to_le_bytes).concat());
        dir.extend(&fields);
        dir.extend((m.name.len() as u16).to_le_bytes());
        dir.extend([0; 12]);
        dir.extend(at.to_le_bytes());
        dir.extend(m.name.as_bytes());
    }
    let (at, n) = (d.len() as u32, members.len() as u16);
    d.extend(&dir);
    d.extend(b"PK\x05\x06\0\0\0\0");
    d.extend([n, n].map(u16::to_le_bytes).concat());
    d.extend((dir.len() as u32).to_le_bytes());
    d.extend(at.to_le_bytes());
    d.extend([0; 2]);
    d
}
