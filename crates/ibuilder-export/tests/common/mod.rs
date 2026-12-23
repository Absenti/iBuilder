//! Shared helpers: a synthetic app bundle and a synthetic built game, plus a minimal zip reader (central directory,
//! zip64 included) so the tests do not depend on `unzip`.
#![allow(dead_code)]
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn tmp(name: &str) -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(ibuilder_testkit::temp_dir);
    let d = base.join(format!("ibuilder-export-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn p32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn p64(v: &mut Vec<u8>, x: u64) {
    v.extend_from_slice(&x.to_le_bytes());
}
fn name16(s: &str) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..s.len()].copy_from_slice(s.as_bytes());
    b
}

/// A minimal arm64 Mach-O (`filetype` 2 executable or 6 dylib): __TEXT with one section, __LINKEDIT, LC_ID_DYLIB for a dylib.
pub fn macho(filetype: u32, id: Option<&str>, seed: u8) -> Vec<u8> {
    let sect_off = 0x2000u32;
    let mut cmds: Vec<u8> = Vec::new();
    let mut ncmds = 0;
    p32(&mut cmds, 0x19);
    p32(&mut cmds, 72 + 80);
    cmds.extend_from_slice(&name16("__TEXT"));
    for x in [0u64, 0x4000, 0, 0x2000] {
        p64(&mut cmds, x);
    }
    p32(&mut cmds, 5);
    p32(&mut cmds, 5);
    p32(&mut cmds, 1);
    p32(&mut cmds, 0);
    cmds.extend_from_slice(&name16("__text"));
    cmds.extend_from_slice(&name16("__TEXT"));
    p64(&mut cmds, 0x1000);
    p64(&mut cmds, 0x10);
    p32(&mut cmds, sect_off);
    for _ in 0..7 {
        p32(&mut cmds, 0);
    }
    ncmds += 1;
    p32(&mut cmds, 0x19);
    p32(&mut cmds, 72);
    cmds.extend_from_slice(&name16("__LINKEDIT"));
    for x in [0x4000u64, 0x4000, 0x2000, 0x100] {
        p64(&mut cmds, x);
    }
    for _ in 0..4 {
        p32(&mut cmds, 0);
    }
    ncmds += 1;
    if let Some(id) = id {
        let mut n = id.as_bytes().to_vec();
        n.push(0);
        while n.len() % 8 != 0 {
            n.push(0);
        }
        p32(&mut cmds, 0xD);
        p32(&mut cmds, 24 + n.len() as u32);
        p32(&mut cmds, 24);
        p32(&mut cmds, 0);
        p32(&mut cmds, 0x10000);
        p32(&mut cmds, 0x10000);
        cmds.extend_from_slice(&n);
        ncmds += 1;
    }
    let mut f = Vec::new();
    p32(&mut f, 0xFEED_FACF);
    p32(&mut f, 0x0100_000C);
    p32(&mut f, 0);
    p32(&mut f, filetype);
    p32(&mut f, ncmds);
    p32(&mut f, cmds.len() as u32);
    p32(&mut f, 0x0010_0085);
    p32(&mut f, 0);
    f.extend_from_slice(&cmds);
    f.resize(0x4100, 0);
    for (i, b) in f.iter_mut().enumerate().skip(sect_off as usize) {
        *b = (i * 7 + seed as usize) as u8;
    }
    f
}

pub fn write(p: impl AsRef<Path>, data: impl AsRef<[u8]>) {
    let p = p.as_ref();
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

pub fn set_mode(p: impl AsRef<Path>, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
}

pub const TID: &str = "0100DFA027504000";

pub struct Fixture {
    pub root: PathBuf,
    pub app: PathBuf,
    pub docs: PathBuf,
    pub out: PathBuf,
    pub pack: PathBuf,
}

const APP_INFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>HyperCore</string>
<key>CFBundleIdentifier</key><string>dev.ibuilder.app</string>
<key>CFBundleDisplayName</key><string>iBuilderNX</string>
<key>CFBundleName</key><string>iBuilderNX</string>
<key>CFBundleVersion</key><string>202611290000</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>MinimumOSVersion</key><string>17.0</string>
<key>UIFileSharingEnabled</key><true/>
<key>UIBackgroundModes</key><array><string>processing</string></array>
<key>BGTaskSchedulerPermittedIdentifiers</key><array><string>dev.ibuilder.app.build.*</string></array>
<key>CFBundleDocumentTypes</key><array><dict><key>CFBundleTypeName</key><string>Switch</string></dict></array>
</dict></plist>"#;

/// An app bundle (executable, host, two frameworks, bundle data) and a built game in a Documents folder.
pub fn fixture(name: &str, romfs: &str) -> Fixture {
    let root = tmp(name);
    let app = root.join("HyperCore.app");
    let docs = root.join("Documents");
    let out = docs.join("Exports");
    write(app.join("Info.plist"), APP_INFO);
    write(app.join("HyperCore"), macho(2, None, 1));
    set_mode(app.join("HyperCore"), 0o755);
    write(
        app.join("host-prebuilt.dylib"),
        macho(6, Some("host-prebuilt.dylib"), 2),
    );
    write(app.join("PkgInfo"), "APPL????");
    write(
        app.join("HyperBuild.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>app_build</key><string>B1</string><key>framework_id</key><string>ab12</string></dict></plist>"#,
    );
    write(app.join("dm/games/0100/game.tsv"), "k\tv\n");
    for (fw, seed) in [("OpenSSL", 3u8), ("RyujinxShaderBridge", 4)] {
        write(
            app.join(format!("Frameworks/{fw}.framework/{fw}")),
            macho(6, Some(&format!("@rpath/{fw}.framework/{fw}")), seed),
        );
        write(
            app.join(format!("Frameworks/{fw}.framework/Info.plist")),
            format!(
                r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>org.test.{fw}</string><key>CFBundleExecutable</key><string>{fw}</string></dict></plist>"#
            ),
        );
        write(
            app.join(format!(
                "Frameworks/{fw}.framework/_CodeSignature/CodeResources"
            )),
            "stale seal",
        );
    }
    write(app.join("_CodeSignature/CodeResources"), "stale seal");
    write(app.join("embedded.mobileprovision"), "profile");

    write(
        docs.join("DmGameProbe.framework/DmGameProbe"),
        macho(6, Some("DmGameProbe"), 9),
    );
    write(
        docs.join("DmGameProbe.framework/Info.plist"),
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleExecutable</key><string>DmGameProbe</string><key>CFBundleIdentifier</key><string>dev.nxpocket.DmGameProbe</string></dict></plist>"#,
    );
    write(
        docs.join("gameapp.framework"),
        "app_build=B1\nframework_id=ab12\ngame=Grizzy.nsp\nbuilt=2026-11-29T00:00:00Z\ncontent=\nsignature=adhoc-export\n",
    );
    write(docs.join("profile.tsv"), "profile\n");
    write(
        docs.join("profile-derived").join(TID).join("derived.tsv"),
        "d\n",
    );
    write(
        docs.join("games").join(TID).join("name.txt"),
        "Grizzy and the Lemmings - Crazy Party\n",
    );
    write(docs.join("games").join(TID).join("game.tsv"), "g\n");
    write(
        docs.join("games").join(TID).join("icon.jpg"),
        [0xFF, 0xD8, 0xFF, 0xE0],
    );
    write(docs.join("games").join(TID).join("hyperflags.tsv"), "0x0\n");
    write(
        docs.join("games").join(TID).join("save/GameData.bin"),
        "MY SAVE",
    );
    write(
        docs.join("games").join(TID).join("rewrite-cache/x"),
        "cache",
    );
    for m in ["main", "subsdk0", "sdk"] {
        write(
            docs.join("extract/flat").join(format!("{m}.patched.bin")),
            vec![m.len() as u8; 5000],
        );
        write(
            docs.join("extract/flat").join(format!("{m}.fixups.tsv")),
            "f\n",
        );
    }
    let pack = docs.join("shaders/classic_v1").join(TID);
    write(pack.join("b-6c53446391cc.img"), vec![7u8; 70_000]);
    // the RomFS image
    match romfs {
        "full" => {
            let mut v = b"DMROMFS1".to_vec();
            v.extend_from_slice(&[0u8; 24]);
            v.extend_from_slice(&[1u8; 4000]);
            write(docs.join("extract/RomFS.img"), v);
        }
        _ => {
            // DMROMFS2: header, a hole, the index at the end (a sparse file)
            let idx_off = 1_000_000u64;
            let idx = vec![9u8; 240];
            let mut head = b"DMROMFS2".to_vec();
            head.extend_from_slice(&idx_off.to_le_bytes());
            head.extend_from_slice(&(idx.len() as u64).to_le_bytes());
            head.extend_from_slice(&10u64.to_le_bytes());
            let p = docs.join("extract/RomFS.img");
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let f = fs::File::create(&p).unwrap();
            f.set_len(idx_off + idx.len() as u64).unwrap();
            use std::os::unix::fs::FileExt;
            f.write_all_at(&idx, idx_off).unwrap();
            f.write_all_at(&head, 0).unwrap();
            write(docs.join("extract/RomFS.img.src"), b"DMSRC002....");
        }
    }
    Fixture {
        root,
        app,
        docs,
        out,
        pack,
    }
}

// ---- a zip reader ---------------------------------------------------------------------------------------------------

pub struct ZipEntry {
    pub name: String,
    pub method: u16,
    pub crc: u32,
    pub csize: u64,
    pub usize_: u64,
    pub offset: u64,
    pub mode: u32,
}

pub struct Zip {
    pub data: Vec<u8>,
    pub entries: BTreeMap<String, ZipEntry>,
    pub order: Vec<String>,
}

fn le16(d: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(d[o..o + 2].try_into().unwrap())
}
fn le32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}
fn le64(d: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
}

impl Zip {
    pub fn open(path: &Path) -> Zip {
        Zip::parse(fs::read(path).unwrap())
    }

    pub fn parse(data: Vec<u8>) -> Zip {
        let eocd = (0..=data.len() - 22)
            .rev()
            .find(|&i| &data[i..i + 4] == b"PK\x05\x06")
            .expect("no end of central directory");
        let mut count = le16(&data, eocd + 10) as u64;
        let mut cd_off = le32(&data, eocd + 16) as u64;
        if cd_off == 0xFFFF_FFFF || count == 0xFFFF {
            let loc = eocd - 20;
            assert_eq!(&data[loc..loc + 4], b"PK\x06\x07", "zip64 locator");
            let e64 = le64(&data, loc + 8) as usize;
            assert_eq!(&data[e64..e64 + 4], b"PK\x06\x06");
            count = le64(&data, e64 + 32);
            cd_off = le64(&data, e64 + 48);
        }
        let mut entries = BTreeMap::new();
        let mut order = Vec::new();
        let mut p = cd_off as usize;
        for _ in 0..count {
            assert_eq!(&data[p..p + 4], b"PK\x01\x02");
            let method = le16(&data, p + 10);
            let crc = le32(&data, p + 16);
            let mut csize = le32(&data, p + 20) as u64;
            let mut usize_ = le32(&data, p + 24) as u64;
            let nlen = le16(&data, p + 28) as usize;
            let xlen = le16(&data, p + 30) as usize;
            let clen = le16(&data, p + 32) as usize;
            let ext = le32(&data, p + 38);
            let mut offset = le32(&data, p + 42) as u64;
            let name = String::from_utf8(data[p + 46..p + 46 + nlen].to_vec()).unwrap();
            let mut x = p + 46 + nlen;
            let xend = x + xlen;
            while x + 4 <= xend {
                let id = le16(&data, x);
                let sz = le16(&data, x + 2) as usize;
                if id == 1 {
                    let mut q = x + 4;
                    if usize_ == 0xFFFF_FFFF {
                        usize_ = le64(&data, q);
                        q += 8;
                    }
                    if csize == 0xFFFF_FFFF {
                        csize = le64(&data, q);
                        q += 8;
                    }
                    if offset == 0xFFFF_FFFF {
                        offset = le64(&data, q);
                    }
                }
                x += 4 + sz;
            }
            order.push(name.clone());
            entries.insert(
                name.clone(),
                ZipEntry {
                    name,
                    method,
                    crc,
                    csize,
                    usize_,
                    offset,
                    mode: ext >> 16,
                },
            );
            p += 46 + nlen + xlen + clen;
        }
        Zip {
            data,
            entries,
            order,
        }
    }

    pub fn read(&self, name: &str) -> Vec<u8> {
        let e = self
            .entries
            .get(name)
            .unwrap_or_else(|| panic!("no entry {name}"));
        let o = e.offset as usize;
        assert_eq!(&self.data[o..o + 4], b"PK\x03\x04");
        let start = o + 30 + le16(&self.data, o + 26) as usize + le16(&self.data, o + 28) as usize;
        let raw = &self.data[start..start + e.csize as usize];
        let out = match e.method {
            0 => raw.to_vec(),
            8 => {
                let mut v = Vec::new();
                flate2::read::DeflateDecoder::new(raw)
                    .read_to_end(&mut v)
                    .unwrap();
                v
            }
            m => panic!("method {m}"),
        };
        assert_eq!(out.len() as u64, e.usize_, "{name}: size");
        assert_eq!(crc32fast::hash(&out), e.crc, "{name}: crc");
        out
    }

    pub fn names(&self) -> Vec<&str> {
        self.order.iter().map(String::as_str).collect()
    }
}
