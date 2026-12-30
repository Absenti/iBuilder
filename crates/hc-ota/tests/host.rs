//! Packs moteur (IBHOST02, qui portent la clé de leur éditeur), éditeurs de confiance, passerelle de compatibilité, emplacements, historique, retour arrière.
//!
//! Aucun réseau, aucune horloge: les dates sont des entiers, les clés sont jetables (générées ici, jamais dans le dépôt),
//! et tout vit dans un dossier temporaire. Les dylibs de la plupart des tests sont synthétiques (un vrai Mach-O arm64 minimal
//! avec arbre d'exports, plateforme et jeton de chaîne); le test de bout en bout lit la vraie dylib de `dist/host/`.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use hc_ota::host::manifest::{AbiInfo, AppRange, EngineInfo, FORMAT, HOST_FILE, HostFile};
use hc_ota::host::slots::{ACTIVE_FILE, MARKER_FILE};
use hc_ota::host::{
    AppContract, BUNDLED, Gate, HostError, HostManifest, HostSigner, InstallRequest, Platform,
    Store, TrustList, check_pack, fingerprint, framework_id, inspect, pack,
};
use hc_ota::{Error, hex::hex_lower, sha256};

// ---- fixtures ---------------------------------------------------------------------------------------------------------------------

struct Tmp(PathBuf);
impl Tmp {
    fn new(tag: &str) -> Tmp {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("hc-ota-host-{tag}-{}-{n}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
    fn p(&self) -> &Path {
        &self.0
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Une graine jetable (le dépôt ne contient aucune clé de moteur).
fn throwaway(tag: u8) -> [u8; 32] {
    let mut s = [0u8; 32];
    for (i, b) in s.iter_mut().enumerate() {
        *b = (i as u8)
            .wrapping_mul(37)
            .wrapping_add(tag)
            .wrapping_add(11);
    }
    s
}

const CHAIN: &str = "aaaaaaaaaaaa";
const OTHER_CHAIN: &str = "bbbbbbbbbbbb";

fn uleb2(v: usize) -> [u8; 2] {
    assert!(v < 16384);
    [0x80 | (v & 0x7f) as u8, (v >> 7) as u8]
}

/// Un Mach-O arm64 `MH_DYLIB` minimal: `LC_BUILD_VERSION`, `LC_DYLD_EXPORTS_TRIE` (un arbre plat: un fils par symbole), puis une
/// zone de chaînes avec la chaîne de shaders, et `salt` pour obtenir des octets (donc un SHA-256) différents.
fn synth_dylib(platform: u32, symbols: &[&str], chain: &str, salt: u32) -> Vec<u8> {
    // trie: root(term 0, N children) then N terminal nodes
    let mut labels: Vec<Vec<u8>> = symbols
        .iter()
        .map(|s| format!("_{s}\0").into_bytes())
        .collect();
    labels.sort();
    let root_len = 1 + 1 + labels.iter().map(|l| l.len() + 2).sum::<usize>();
    let mut trie = vec![0u8, labels.len() as u8];
    for (i, l) in labels.iter().enumerate() {
        trie.extend_from_slice(l);
        trie.extend_from_slice(&uleb2(root_len + 4 * i));
    }
    assert_eq!(trie.len(), root_len);
    for _ in &labels {
        trie.extend_from_slice(&[2, 0, 0, 0]);
    }
    let cmds_len = 24 + 16;
    let trie_off = 32 + cmds_len;
    let mut b = Vec::new();
    for v in [0xfeed_facfu32, 0x0100_000c, 0, 6, 2, cmds_len as u32, 0, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0x32u32, 24, platform, 0x001a_0000, 0x001b_0200, 0] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0x8000_0033u32, 16, trie_off as u32, trie.len() as u32] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&trie);
    b.extend_from_slice(b"\0\0\0\0");
    b.extend_from_slice(chain.as_bytes());
    b.extend_from_slice(b"\0");
    b.extend_from_slice(&salt.to_le_bytes());
    b.extend_from_slice(&vec![0xAB; 256]);
    b
}

fn contract_symbols(platform: Platform) -> Vec<String> {
    AppContract::new(CHAIN, 0, platform).required
}

fn good_dylib(salt: u32) -> Vec<u8> {
    let syms = contract_symbols(Platform::Ios);
    let refs: Vec<&str> = syms.iter().map(String::as_str).collect();
    synth_dylib(2, &refs, CHAIN, salt)
}

fn manifest_for(
    host: &[u8],
    chain: &str,
    platform: &str,
    symbols: Vec<String>,
    version: u32,
) -> HostManifest {
    HostManifest {
        format: FORMAT.into(),
        title: format!("Moteur d'essai r{version}"),
        version,
        created: "2026-11-29".into(),
        platform: platform.into(),
        engine: EngineInfo {
            base: "nxnative a3663659".into(),
            series: "NX2Apple 54 + engine-patches".into(),
            label: format!("r{version}"),
        },
        host: HostFile {
            file: HOST_FILE.into(),
            size: host.len() as u64,
            sha256: hex_lower(&sha256(host)),
        },
        chain: chain.into(),
        abi: AbiInfo {
            app_abi: 1,
            hyper_abi: 1,
            symbols,
        },
        app: AppRange {
            min_build: 0,
            max_build: 0,
        },
    }
}

fn good_manifest(host: &[u8], version: u32) -> HostManifest {
    manifest_for(host, CHAIN, "ios", contract_symbols(Platform::Ios), version)
}

/// L'éditeur de `World` (la graine `throwaway(1)`), de confiance sous le nom « Moi »: la liste de presque tous les tests.
fn trust() -> TrustList {
    trust_of(&[(1, "Moi")])
}

/// Une liste où les éditeurs de graines `throwaway(tag)` sont de confiance.
fn trust_of(who: &[(u8, &str)]) -> TrustList {
    let mut t = TrustList::empty();
    for (tag, name) in who {
        t.add(name, &hex_lower(&hc_ota::public_key(&throwaway(*tag))), 1)
            .unwrap();
    }
    t
}

fn app() -> AppContract {
    AppContract::new(CHAIN, 202_611_291_200, Platform::Ios)
}

/// Un signeur de test: ajoute 8 octets à la dylib (ce qui change son empreinte, comme une vraie signature) et note ses appels.
struct FakeSigner {
    calls: RefCell<Vec<String>>,
    fail: Option<String>,
}
impl FakeSigner {
    fn ok() -> FakeSigner {
        FakeSigner {
            calls: RefCell::new(Vec::new()),
            fail: None,
        }
    }
    fn refusing(m: &str) -> FakeSigner {
        FakeSigner {
            calls: RefCell::new(Vec::new()),
            fail: Some(m.into()),
        }
    }
}
impl HostSigner for FakeSigner {
    fn sign(&self, dir: &Path, exe: &str) -> Result<String, String> {
        self.calls.borrow_mut().push(format!(
            "{}/{exe}",
            dir.file_name().unwrap().to_string_lossy()
        ));
        if let Some(m) = &self.fail {
            return Err(m.clone());
        }
        let p = dir.join(exe);
        let mut b = fs::read(&p).unwrap();
        b.extend_from_slice(b"SIGNED!!");
        fs::write(&p, b).unwrap();
        Ok("fake(test)".into())
    }
}

struct World {
    tmp: Tmp,
    seed: [u8; 32],
    docs: PathBuf,
}

impl World {
    fn new(tag: &str) -> World {
        let tmp = Tmp::new(tag);
        let docs = tmp.p().join("Documents");
        fs::create_dir_all(&docs).unwrap();
        World {
            tmp,
            seed: throwaway(1),
            docs,
        }
    }
    fn store(&self) -> Store {
        Store::new(&self.docs)
    }
    fn pubkey(&self) -> [u8; 32] {
        hc_ota::public_key(&self.seed)
    }
    fn make_pack(&self, name: &str, host: &[u8], m: &HostManifest) -> PathBuf {
        let p = self.tmp.p().join(name);
        pack::write_pack(&p, m, host, &self.seed).unwrap();
        p
    }
    fn pack_of(&self, salt: u32) -> (PathBuf, String) {
        let host = good_dylib(salt);
        let m = good_manifest(&host, salt + 1);
        let sha = m.host.sha256.clone();
        (self.make_pack(&format!("p{salt}.ibhost"), &host, &m), sha)
    }
    fn install_with(
        &self,
        pack: &Path,
        signer: &dyn HostSigner,
        activate: bool,
        now: u64,
    ) -> Result<hc_ota::host::Installed, HostError> {
        self.install_trusting(pack, &trust(), signer, activate, now)
    }
    fn install_trusting(
        &self,
        pack: &Path,
        trust: &TrustList,
        signer: &dyn HostSigner,
        activate: bool,
        now: u64,
    ) -> Result<hc_ota::host::Installed, HostError> {
        self.store().install(&InstallRequest {
            pack,
            trust,
            app: &app(),
            signer,
            now,
            activate,
            busy: None,
        })
    }
    fn install(&self, salt: u32, now: u64) -> String {
        let (p, sha) = self.pack_of(salt);
        self.install_with(&p, &FakeSigner::ok(), true, now).unwrap();
        sha
    }
    /// Ce que le démarrage de l'étape 5 écrit avant le dlopen (le format de boot.rs).
    fn boot_marker(&self, host: &str, ended: Option<&str>) {
        let dir = self.docs.join("engine");
        fs::create_dir_all(&dir).unwrap();
        let mut t = format!("host={host}\npid=1\n");
        if let Some(e) = ended {
            t.push_str(&format!("ended={e}\n"));
        }
        fs::write(dir.join(MARKER_FILE), t).unwrap();
    }
    fn entry(&self, sha: &str) -> hc_ota::host::ViewEntry {
        self.store()
            .view(&app(), &trust())
            .entries
            .into_iter()
            .find(|e| e.id == sha)
            .unwrap_or_else(|| panic!("no entry {sha}"))
    }
    fn ids(&self) -> Vec<String> {
        self.store()
            .view(&app(), &trust())
            .entries
            .into_iter()
            .filter(|e| !e.bundled)
            .map(|e| e.id)
            .collect()
    }
    /// Un lancement qui trouve le démarrage précédent de `host` fini avec `code`.
    fn launch(&self, host: &str, code: i32, now: u64) -> hc_ota::host::Reconciled {
        self.boot_marker(host, None);
        self.store().reconcile(code, &app(), &trust(), now)
    }
}

// ---- the pack ---------------------------------------------------------------------------------------------------------------------

#[test]
fn a_good_pack_verifies_and_passes_the_gate() {
    let w = World::new("good");
    let host = good_dylib(1);
    let m = good_manifest(&host, 3);
    let p = w.make_pack("a.ibhost", &host, &m);
    assert!(
        Path::new(&format!("{}.sig", p.display())).exists(),
        "the detached signature is written too"
    );
    let v = pack::verify(&p).unwrap();
    assert_eq!(
        v.publisher,
        w.pubkey(),
        "the pack carries its publisher's key, and the signature was checked with it"
    );
    assert_eq!(v.manifest, m);
    assert_eq!(v.host, host);
    let img = inspect(&v.host).unwrap();
    assert_eq!(img.chain.as_deref(), Some(CHAIN));
    assert_eq!(img.platform_name(), Some("ios"));
    assert_eq!(check_pack(&v.manifest, &img, &app()).unwrap().chain, CHAIN);
}

#[test]
fn a_pack_whose_signature_does_not_match_its_own_key_or_that_has_no_key_is_refused() {
    let w = World::new("sig");
    let host = good_dylib(1);
    let m = good_manifest(&host, 1);
    let p = w.make_pack("a.ibhost", &host, &m);
    let good = fs::read(&p).unwrap();
    assert_eq!(&good[..8], b"IBHOST02");
    assert_eq!(
        &good[48..80],
        &w.pubkey(),
        "the publisher key sits in the header"
    );
    // the key swapped for another publisher's (a pack that claims to be somebody else's): the signature no longer matches the key it carries
    let mut b = good.clone();
    b[48..80].copy_from_slice(&hc_ota::public_key(&throwaway(9)));
    let e = pack::verify_bytes(&b).unwrap_err();
    assert!(matches!(e, Error::Signature { .. }), "{e:?}");
    assert!(e.to_string().contains("clé d'éditeur"), "{e}");
    // one flipped bit of the key
    let mut b = good.clone();
    b[60] ^= 1;
    assert!(matches!(
        pack::verify_bytes(&b),
        Err(Error::Signature { .. })
    ));
    // one flipped bit of the signature
    let mut b = good.clone();
    b[100] ^= 1;
    assert!(matches!(
        pack::verify_bytes(&b),
        Err(Error::Signature { .. })
    ));
    // the signature domain of profile packs (IBOTA001) does not sign an engine
    let mjson = m.to_json().unwrap();
    let foreign = hc_ota::sign_manifest(&w.seed, &mjson);
    let mut b = good.clone();
    b[80..144].copy_from_slice(&foreign);
    assert!(
        matches!(pack::verify_bytes(&b), Err(Error::Signature { .. })),
        "a profile-pack signature must not authenticate code"
    );
    // no signature
    let mut b = good.clone();
    b[80..144].fill(0);
    assert!(matches!(
        pack::verify_bytes(&b),
        Err(Error::Signature { .. })
    ));
    // no key at all
    let mut b = good.clone();
    b[48..80].fill(0);
    let e = pack::verify_bytes(&b).unwrap_err();
    assert!(e.to_string().contains("sans clé d'éditeur"), "{e}");
    // a weak key (the identity point) does not verify anything
    let mut b = good.clone();
    b[48..80].fill(0);
    b[48] = 1;
    assert!(matches!(
        pack::verify_bytes(&b),
        Err(Error::Signature { .. })
    ));
}

#[test]
fn the_previous_format_without_a_publisher_key_is_refused_by_name() {
    let w = World::new("legacy");
    let host = good_dylib(1);
    let p = w.make_pack("a.ibhost", &host, &good_manifest(&host, 1));
    let mut b = fs::read(&p).unwrap();
    b[..8].copy_from_slice(b"IBHOST01");
    let e = pack::verify_bytes(&b).unwrap_err();
    let text = e.to_string();
    assert!(
        text.contains("IBHOST01") && text.contains("sans clé d'éditeur") && text.contains("refusé"),
        "{text}"
    );
    // through the store: refused before the question, nothing written
    let old = w.tmp.p().join("old.ibhost");
    fs::write(&old, &b).unwrap();
    let st = w.store();
    let e = st.assess(&old, &app(), &trust()).unwrap_err();
    assert!(e.to_string().contains("IBHOST01"), "{e}");
    let r = st.install(&InstallRequest {
        pack: &old,
        trust: &trust(),
        app: &app(),
        signer: &FakeSigner::ok(),
        now: 1,
        activate: true,
        busy: None,
    });
    assert!(r.unwrap_err().to_string().contains("IBHOST01"));
    assert!(!w.docs.join("engine").exists());
}

#[test]
fn a_tampered_dylib_a_tampered_manifest_and_a_truncated_pack_are_refused() {
    let w = World::new("tamper");
    let host = good_dylib(1);
    let m = good_manifest(&host, 1);
    let p = w.make_pack("a.ibhost", &host, &m);
    let good = fs::read(&p).unwrap();
    // one flipped byte in the dylib: the manifest's sha256 no longer matches (the manifest is signed, the dylib is not part of the signature)
    let mut b = good.clone();
    let last = b.len() - 1;
    b[last] ^= 1;
    assert!(
        matches!(pack::verify_bytes(&b), Err(Error::Hash { .. })),
        "{:?}",
        pack::verify_bytes(&b).err()
    );
    // a dylib swapped for another of the same length (with a consistent header): still the hash
    let mut b = good.clone();
    let n = b.len();
    b[n - 40] ^= 0x55;
    assert!(matches!(pack::verify_bytes(&b), Err(Error::Hash { .. })));
    // one flipped byte in the manifest: CRC first
    let mut b = good.clone();
    b[144 + 10] ^= 1;
    assert!(matches!(
        pack::verify_bytes(&b),
        Err(Error::Checksum { .. })
    ));
    // the manifest rewritten consistently (CRC fixed) but not re-signed: the signature
    let mut b = good.clone();
    let mlen = u32::from_le_bytes(b[24..28].try_into().unwrap()) as usize;
    let text = String::from_utf8(b[144..144 + mlen].to_vec())
        .unwrap()
        .replace(CHAIN, OTHER_CHAIN);
    b[144..144 + mlen].copy_from_slice(text.as_bytes());
    let crc = hc_ota::crc32(&b[144..144 + mlen]);
    b[28..32].copy_from_slice(&crc.to_le_bytes());
    let hcrc = hc_ota::crc32(&b[..40]);
    b[40..44].copy_from_slice(&hcrc.to_le_bytes());
    assert!(matches!(
        pack::verify_bytes(&b),
        Err(Error::Signature { .. })
    ));
    // truncated
    assert!(matches!(
        pack::verify_bytes(&good[..good.len() - 10]),
        Err(Error::Checksum { .. } | Error::Truncated { .. } | Error::BadField(_))
    ));
    assert!(pack::verify_bytes(&good[..50]).is_err());
    // trailing garbage
    let mut b = good.clone();
    b.push(0);
    assert!(pack::verify_bytes(&b).is_err());
}

#[test]
fn the_manifest_rules_refuse_nonsense() {
    let host = good_dylib(1);
    let ok = good_manifest(&host, 1);
    assert!(ok.validate().is_ok());
    let mut m = ok.clone();
    m.version = 0;
    assert!(m.validate().is_err());
    let mut m = ok.clone();
    m.chain = "6C53446391CC".into();
    assert!(m.validate().is_err(), "upper case chain");
    let mut m = ok.clone();
    m.abi.symbols.push("../evil".into());
    assert!(m.validate().is_err());
    let mut m = ok.clone();
    m.host.file = "../../host.dylib".into();
    assert!(m.validate().is_err());
    let mut m = ok.clone();
    m.app = AppRange {
        min_build: 10,
        max_build: 5,
    };
    assert!(m.validate().is_err());
    let mut m = ok.clone();
    m.platform = "mac".into();
    assert!(m.validate().is_err());
}

// ---- the gate ---------------------------------------------------------------------------------------------------------------------

fn gate_of(host: &[u8], m: &HostManifest, app: &AppContract) -> Result<(), Gate> {
    let img = inspect(host).unwrap();
    check_pack(m, &img, app).map(|_| ())
}

#[test]
fn a_chain_that_differs_from_the_apps_needs_an_app_update() {
    let host = synth_dylib(
        2,
        &contract_symbols(Platform::Ios)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        OTHER_CHAIN,
        0,
    );
    let m = manifest_for(
        &host,
        OTHER_CHAIN,
        "ios",
        contract_symbols(Platform::Ios),
        1,
    );
    let err = gate_of(&host, &m, &app()).unwrap_err();
    assert_eq!(
        err,
        Gate::ChainMismatch {
            host: OTHER_CHAIN.into(),
            app: CHAIN.into()
        }
    );
    assert!(err.to_string().contains("mise à jour de l'app"), "{err}");
}

#[test]
fn the_manifest_cannot_lie_about_the_chain_the_dylib_carries() {
    let host = good_dylib(1); // carries CHAIN
    let m = manifest_for(
        &host,
        OTHER_CHAIN,
        "ios",
        contract_symbols(Platform::Ios),
        1,
    );
    // the manifest says OTHER: against an app that wants OTHER the manifest alone would pass; the dylib says otherwise
    let wants_other = AppContract::new(OTHER_CHAIN, 1, Platform::Ios);
    assert_eq!(
        gate_of(&host, &m, &wants_other).unwrap_err(),
        Gate::ChainDisagrees {
            manifest: OTHER_CHAIN.into(),
            dylib: Some(CHAIN.into())
        }
    );
    // a dylib with no chain token at all
    let none = synth_dylib(
        2,
        &contract_symbols(Platform::Ios)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        "not-a-chain",
        0,
    );
    assert!(matches!(
        gate_of(&none, &good_manifest(&none, 1), &app()),
        Err(Gate::ChainDisagrees { dylib: None, .. })
    ));
}

#[test]
fn a_missing_symbol_is_named_and_a_false_claim_is_caught_in_the_dylib() {
    let all = contract_symbols(Platform::Ios);
    // the dylib lacks dm_gfx_suspend; the manifest (honestly) does not claim it
    let without: Vec<&str> = all
        .iter()
        .filter(|s| *s != "dm_gfx_suspend")
        .map(String::as_str)
        .collect();
    let host = synth_dylib(2, &without, CHAIN, 0);
    let claimed: Vec<String> = without.iter().map(|s| s.to_string()).collect();
    let m = manifest_for(&host, CHAIN, "ios", claimed, 1);
    let err = gate_of(&host, &m, &app()).unwrap_err();
    assert_eq!(err, Gate::MissingSymbols(vec!["dm_gfx_suspend".into()]));
    assert!(err.to_string().contains("dm_gfx_suspend"));
    // the manifest claims all of them, the dylib does not export one: the dylib is the authority
    let m = manifest_for(&host, CHAIN, "ios", all.clone(), 1);
    assert_eq!(
        gate_of(&host, &m, &app()).unwrap_err(),
        Gate::ClaimedButNotExported(vec!["dm_gfx_suspend".into()])
    );
    // an exported symbol the manifest forgot to declare is not enough either (the contract is the declaration)
    let host = good_dylib(0);
    let short: Vec<String> = all
        .iter()
        .filter(|s| *s != "dm_audio_suspend")
        .cloned()
        .collect();
    let m = manifest_for(&host, CHAIN, "ios", short, 1);
    assert_eq!(
        gate_of(&host, &m, &app()).unwrap_err(),
        Gate::MissingSymbols(vec!["dm_audio_suspend".into()])
    );
}

#[test]
fn the_app_build_range_the_abi_and_the_platform_are_enforced() {
    let host = good_dylib(1);
    let mut m = good_manifest(&host, 1);
    m.app = AppRange {
        min_build: 202_701_010_000,
        max_build: 0,
    };
    assert!(matches!(
        gate_of(&host, &m, &app()),
        Err(Gate::BuildOutOfRange {
            min: 202_701_010_000,
            ..
        })
    ));
    m.app = AppRange {
        min_build: 0,
        max_build: 202_601_010_000,
    };
    let e = gate_of(&host, &m, &app()).unwrap_err();
    assert!(
        matches!(
            e,
            Gate::BuildOutOfRange {
                max: 202_601_010_000,
                ..
            }
        ),
        "{e}"
    );
    m.app = AppRange {
        min_build: 202_611_291_200,
        max_build: 202_611_291_200,
    };
    assert!(
        gate_of(&host, &m, &app()).is_ok(),
        "both bounds are inclusive"
    );
    let mut m = good_manifest(&host, 1);
    m.abi.app_abi = 2;
    assert!(matches!(
        gate_of(&host, &m, &app()),
        Err(Gate::AbiMismatch { host: 2, app: 1 })
    ));
    let mut m = good_manifest(&host, 1);
    m.abi.hyper_abi = 7;
    assert!(matches!(
        gate_of(&host, &m, &app()),
        Err(Gate::HyperAbiMismatch { .. })
    ));
    // an iOS dylib on a simulator app, and a manifest that says "sim" about an iOS dylib
    let sim = AppContract::new(CHAIN, 1, Platform::Simulator);
    assert!(matches!(
        gate_of(&host, &good_manifest(&host, 1), &sim),
        Err(Gate::PlatformMismatch { .. })
    ));
    let m = manifest_for(&host, CHAIN, "sim", contract_symbols(Platform::Ios), 1);
    assert!(matches!(
        gate_of(&host, &m, &sim),
        Err(Gate::ImagePlatform { .. })
    ));
}

#[test]
fn nothing_is_written_when_the_gate_or_the_pack_refuses() {
    let w = World::new("nowrite");
    let host = good_dylib(1);
    let wrong = manifest_for(&host, CHAIN, "ios", contract_symbols(Platform::Ios), 1);
    let p = w.make_pack("a.ibhost", &host, &wrong);
    let other_app = AppContract::new(OTHER_CHAIN, 1, Platform::Ios);
    let signer = FakeSigner::ok();
    let r = w.store().install(&InstallRequest {
        pack: &p,
        trust: &trust(),
        app: &other_app,
        signer: &signer,
        now: 5,
        activate: true,
        busy: None,
    });
    assert!(
        matches!(r, Err(HostError::Gate(Gate::ChainMismatch { .. }))),
        "{r:?}"
    );
    assert!(
        signer.calls.borrow().is_empty(),
        "a refused pack is never signed"
    );
    assert!(
        !w.docs.join("engine").exists(),
        "not even the engine folder is created"
    );
    // an unknown publisher: refused, with the reason, and nothing written (the question comes first)
    let r = w.store().install(&InstallRequest {
        pack: &p,
        trust: &TrustList::empty(),
        app: &app(),
        signer: &signer,
        now: 5,
        activate: true,
        busy: None,
    });
    assert!(matches!(r, Err(HostError::Untrusted(_))), "{r:?}");
    assert!(r.unwrap_err().to_string().contains("éditeur inconnu"));
    assert!(signer.calls.borrow().is_empty());
    assert!(!w.docs.join("engine").exists());
    // a pack whose key was tampered with: the signature
    let mut b = fs::read(&p).unwrap();
    b[48..80].copy_from_slice(&hc_ota::public_key(&throwaway(7)));
    let q = w.tmp.p().join("forged.ibhost");
    fs::write(&q, b).unwrap();
    let r = w.store().install(&InstallRequest {
        pack: &q,
        trust: &trust_of(&[(1, "Moi"), (7, "Autre")]),
        app: &app(),
        signer: &signer,
        now: 5,
        activate: true,
        busy: None,
    });
    assert!(
        matches!(r, Err(HostError::Pack(Error::Signature { .. }))),
        "even a trusted key does not make a forged pack pass: {r:?}"
    );
    assert!(!w.docs.join("engine").exists());
}

#[test]
fn without_a_certificate_the_install_is_refused_and_leaves_nothing() {
    let w = World::new("nocert");
    let (p, _) = w.pack_of(1);
    let signer = FakeSigner::refusing(
        "aucun certificat dans le Keychain de cette app : importe ton .p12 (Réglages › Avancé › Certificat)",
    );
    let r = w.install_with(&p, &signer, true, 5);
    let e = r.unwrap_err();
    assert!(matches!(e, HostError::Signer(_)));
    assert!(e.to_string().contains("certificat"), "{e}");
    assert_eq!(signer.calls.borrow().len(), 1);
    let eng = w.docs.join("engine");
    assert!(
        !eng.join(ACTIVE_FILE).exists() && !eng.join("hosts").exists(),
        "no slot, no pointer"
    );
    let staged = eng.join("staging");
    assert!(
        !staged.exists() || fs::read_dir(staged).unwrap().next().is_none(),
        "the staging folder is emptied"
    );
    assert_eq!(w.store().active(), BUNDLED);
}

// ---- slots ------------------------------------------------------------------------------------------------------------------------

#[test]
fn an_install_signs_the_slot_activates_it_as_pending_and_keeps_the_bundled_host() {
    let w = World::new("install");
    let signer = FakeSigner::ok();
    let (p, sha) = w.pack_of(1);
    let r = w.install_with(&p, &signer, true, 100).unwrap();
    assert_eq!(
        (r.sha.as_str(), r.activated, r.sign_mode.as_str()),
        (sha.as_str(), true, "fake(test)")
    );
    assert_eq!(signer.calls.borrow().len(), 1);
    let st = w.store();
    assert_eq!(st.active(), sha);
    let file = st.host_path(&sha);
    let bytes = fs::read(&file).unwrap();
    assert!(
        bytes.ends_with(b"SIGNED!!"),
        "the file in the slot is the signed one"
    );
    assert!(st.slot_dir(&sha).join("slot.json").exists());
    let e = w.entry(&sha);
    assert_eq!(
        (e.status.as_str(), e.size, e.pinned),
        ("active", bytes.len() as u64, false)
    );
    let view = st.view(&app(), &trust());
    assert_eq!(
        view.entries.last().unwrap().id,
        BUNDLED,
        "the bundled host is always listed, last"
    );
    assert!(view.disk_bytes >= bytes.len() as u64);
    // installing the same pack again is refused with a reason that says what to do
    let again = w
        .install_with(&p, &signer, true, 101)
        .unwrap_err()
        .to_string();
    assert!(again.contains("déjà"), "{again}");
    // the resolved path is the slot's, the framework identity moves with it
    let r = st.resolve(&app(), &trust(), 200);
    assert_eq!(r.path.as_deref(), Some(file.as_path()));
    assert_ne!(
        framework_id("base0123456789ab", r.sha.as_deref()),
        framework_id("base0123456789ab", None)
    );
    assert_eq!(
        framework_id("base0123456789ab", None),
        "base0123456789ab",
        "the bundled host keeps the app's own id"
    );
}

#[test]
fn the_history_keeps_the_host_an_install_replaces() {
    let w = World::new("history");
    let a = w.install(1, 100);
    let b = w.install(2, 200);
    let c = w.install(3, 300);
    assert_eq!(
        w.ids(),
        [c.clone(), b.clone(), a.clone()],
        "newest first, nothing deleted at install"
    );
    for s in [&a, &b, &c] {
        assert!(w.store().host_path(s).is_file(), "{s}");
    }
    assert_eq!(w.store().active(), c);
    assert_eq!(w.entry(&a).status, "pending");
    assert_eq!(w.entry(&c).status, "active");
}

#[test]
fn the_n_bound_removes_the_oldest_only_after_the_new_one_is_confirmed() {
    let w = World::new("bound");
    w.store().set_max_kept(2, 1).unwrap();
    let a = w.install(1, 100);
    w.launch(&a, 0, 110); // confirmed
    let b = w.install(2, 200);
    w.launch(&b, 1, 210);
    let c = w.install(3, 300);
    // C is on trial: three are kept although N = 2
    assert_eq!(w.ids(), [c.clone(), b.clone(), a.clone()]);
    assert!(w.store().host_path(&a).is_file());
    // one clean game with C: it is confirmed, and only then the oldest goes
    let r = w.launch(&c, 5, 310);
    assert_eq!(r.confirmed.as_deref(), Some(c.as_str()));
    assert_eq!(w.ids(), [c.clone(), b.clone()]);
    assert!(!w.store().slot_dir(&a).exists(), "A's folder is gone");
    assert!(w.store().host_path(&b).is_file());
    // the bundled host is never counted and never removed
    assert_eq!(
        w.store().view(&app(), &trust()).entries.last().unwrap().id,
        BUNDLED
    );
    // N is clamped to 1..=10
    assert_eq!(w.store().set_max_kept(0, 400).unwrap(), 1);
    assert_eq!(w.store().set_max_kept(99, 401).unwrap(), 10);
}

#[test]
fn a_pinned_version_is_never_removed_automatically() {
    let w = World::new("pin");
    w.store().set_max_kept(2, 1).unwrap();
    let a = w.install(1, 100);
    w.launch(&a, 0, 110);
    let b = w.install(2, 200);
    w.launch(&b, 0, 210);
    w.store().pin(&a, true, 215).unwrap();
    assert!(w.entry(&a).pinned);
    let c = w.install(3, 300);
    w.launch(&c, 0, 310); // C confirmed: the oldest REMOVABLE goes, which is B (A is pinned)
    assert_eq!(w.ids(), [c.clone(), a.clone()]);
    assert!(w.store().host_path(&a).is_file() && !w.store().slot_dir(&b).exists());
    // unpinned, A goes at the next confirmation
    w.store().pin(&a, false, 320).unwrap();
    let d = w.install(4, 400);
    w.launch(&d, 0, 410);
    assert_eq!(w.ids(), [d.clone(), c.clone()]);
    // only an installed host can be pinned
    assert!(w.store().pin(BUNDLED, true, 1).is_err());
}

#[test]
fn a_manual_switch_goes_to_an_older_version_and_back() {
    let w = World::new("switch");
    let a = w.install(1, 100);
    w.launch(&a, 0, 110);
    let b = w.install(2, 200);
    assert_eq!(w.store().active(), b);
    let st = w.store();
    st.activate(&a, &app(), &trust(), 210, None).unwrap();
    assert_eq!(st.active(), a);
    assert_eq!(
        fs::read_to_string(w.docs.join("engine").join(ACTIVE_FILE))
            .unwrap()
            .trim(),
        a
    );
    assert_eq!(w.entry(&a).status, "active");
    assert_eq!(
        w.entry(&b).status,
        "pending",
        "B is still on trial, nothing was lost"
    );
    st.activate(BUNDLED, &app(), &trust(), 220, None).unwrap();
    assert_eq!(st.active(), BUNDLED);
    assert_eq!(
        st.resolve(&app(), &trust(), 221).path,
        None,
        "bundled: the app's own host"
    );
    st.activate(&b, &app(), &trust(), 230, None).unwrap();
    assert_eq!(st.active(), b);
    // already active
    assert!(st.activate(&b, &app(), &trust(), 231, None).is_err());
    // unknown
    assert!(
        st.activate(&"0".repeat(64), &app(), &trust(), 232, None)
            .is_err()
    );
    let events: Vec<String> = st
        .view(&app(), &trust())
        .events
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert!(
        events
            .iter()
            .any(|t| t.contains("activé (choix de l'utilisateur)")),
        "{events:?}"
    );
}

#[test]
fn an_older_version_that_no_longer_matches_the_app_is_shown_but_refused() {
    let w = World::new("incompat");
    let a = w.install(1, 100);
    w.launch(&a, 0, 110);
    let b = w.install(2, 200);
    w.launch(&b, 0, 210);
    // the app is updated: its shader chain changed. A and B both carry CHAIN.
    let newer = AppContract::new(OTHER_CHAIN, 202_612_010_000, Platform::Ios);
    let st = w.store();
    let view = st.view(&newer, &trust());
    for id in [&a, &b] {
        let e = view.entries.iter().find(|e| &e.id == id).unwrap();
        assert!(!e.usable, "{id}");
        let why = e.disabled_reason.as_deref().unwrap();
        assert!(
            why.contains("mise à jour de l'app") && why.contains(OTHER_CHAIN),
            "{why}"
        );
    }
    let bundled = view.entries.iter().find(|e| e.bundled).unwrap();
    assert!(
        !bundled.usable || bundled.status != "active",
        "the bundled host is the way out"
    );
    let err = st.activate(&a, &newer, &trust(), 300, None).unwrap_err();
    assert!(
        matches!(err, HostError::Gate(Gate::ChainMismatch { .. })),
        "{err}"
    );
    assert_eq!(st.active(), b, "the active pointer did not move");
    // and the launch notices that the ACTIVE one no longer matches: back to the bundled host, recorded
    let r = st.resolve(&newer, &trust(), 301);
    assert_eq!(r.path, None);
    let rb = r.fell_back.unwrap();
    assert_eq!(
        (rb.kind.as_str(), rb.from.as_str(), rb.to.as_str()),
        ("incompatible", b.as_str(), BUNDLED)
    );
    assert_eq!(st.active(), BUNDLED);
    assert_eq!(
        st.view(&newer, &trust()).last_rollback.unwrap().kind,
        "incompatible"
    );
    // an incompatible host is not blamed: it stays confirmed and comes back with an app that matches
    assert_eq!(w.entry(&b).status, "confirmed");
    st.activate(&b, &app(), &trust(), 302, None).unwrap();
}

#[test]
fn a_build_range_that_excludes_a_stored_version_disables_it_too() {
    let w = World::new("range");
    let host = good_dylib(1);
    let mut m = good_manifest(&host, 1);
    m.app = AppRange {
        min_build: 0,
        max_build: 202_611_300_000,
    };
    let p = w.make_pack("r.ibhost", &host, &m);
    w.install_with(&p, &FakeSigner::ok(), true, 1).unwrap();
    let later = AppContract::new(CHAIN, 202_612_010_000, Platform::Ios);
    let view = w.store().view(&later, &trust());
    let e = view.entries.iter().find(|e| !e.bundled).unwrap();
    assert!(
        e.disabled_reason
            .as_deref()
            .unwrap()
            .contains("202612010000"),
        "{:?}",
        e.disabled_reason
    );
}

#[test]
fn nothing_changes_while_a_build_or_a_game_runs() {
    let w = World::new("busy");
    let a = w.install(1, 100);
    w.launch(&a, 0, 110);
    let b = w.install(2, 200);
    let st = w.store();
    // the run marker of the app (RunJournal.begin writes it, finish removes it)
    fs::write(w.docs.join("gameapp.running"), "game\n").unwrap();
    let (p, _) = w.pack_of(3);
    let e = w
        .install_with(&p, &FakeSigner::ok(), true, 300)
        .unwrap_err();
    assert!(matches!(e, HostError::Busy(_)), "{e}");
    assert!(matches!(
        st.activate(&a, &app(), &trust(), 301, None),
        Err(HostError::Busy(_))
    ));
    assert!(matches!(
        st.activate(BUNDLED, &app(), &trust(), 301, None),
        Err(HostError::Busy(_))
    ));
    assert!(matches!(st.delete(&a, 302, None), Err(HostError::Busy(_))));
    assert_eq!(st.active(), b, "nothing moved");
    assert!(st.host_path(&a).is_file());
    assert_eq!(w.ids().len(), 2, "no third slot");
    // once the run ended, the same calls go through
    fs::remove_file(w.docs.join("gameapp.running")).unwrap();
    st.activate(&a, &app(), &trust(), 303, None).unwrap();
    // and the caller can name a busy reason of its own (a build running in this process)
    let r = st.activate(
        &b,
        &app(),
        &trust(),
        304,
        Some("un build tourne dans cette app"),
    );
    match r {
        Err(HostError::Busy(m)) => assert!(m.contains("un build")),
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        st.delete(&b, 305, Some("un jeu tourne")),
        Err(HostError::Busy(_))
    ));
    let (p, _) = w.pack_of(4);
    let e = w
        .store()
        .install(&InstallRequest {
            pack: &p,
            trust: &trust(),
            app: &app(),
            signer: &FakeSigner::ok(),
            now: 306,
            activate: true,
            busy: Some("un build tourne"),
        })
        .unwrap_err();
    assert!(matches!(e, HostError::Busy(_)));
}

#[test]
fn deleting_frees_the_disk_and_never_touches_the_active_or_the_bundled_host() {
    let w = World::new("delete");
    let a = w.install(1, 100);
    let b = w.install(2, 200);
    let st = w.store();
    let before = st.disk_bytes();
    assert!(before > 0);
    assert!(
        matches!(st.delete(&b, 300, None), Err(HostError::Refused(_))),
        "B is active"
    );
    assert!(matches!(
        st.delete(BUNDLED, 300, None),
        Err(HostError::Refused(_))
    ));
    let freed = st.delete(&a, 301, None).unwrap();
    assert!(freed > 0);
    assert!(!st.slot_dir(&a).exists());
    assert_eq!(w.ids(), std::slice::from_ref(&b));
    assert!(st.disk_bytes() < before);
    assert!(st.delete(&a, 302, None).is_err(), "already gone");
}

// ---- the crash-marker state machine ----------------------------------------------------------------------------------------------

#[test]
fn one_clean_end_confirms_a_pending_host() {
    let w = World::new("confirm");
    let a = w.install(1, 100);
    assert_eq!(w.entry(&a).status, "active");
    // the pending host started a game that ended by the player's own quit (verdict 1)
    let r = w.launch(&a, 1, 200);
    assert_eq!(r.confirmed.as_deref(), Some(a.as_str()));
    assert!(r.rollback.is_none());
    let st = w.store();
    let view = st.view(&app(), &trust());
    let e = view.entries.iter().find(|e| e.id == a).unwrap();
    assert_eq!(e.status, "active", "still the active one");
    assert_eq!(e.abnormal, 0);
    assert!(w.docs.join("engine").join("boot.marker.last").exists());
    assert!(
        !w.docs.join("engine").join(MARKER_FILE).exists(),
        "the marker is consumed"
    );
    // confirmed is a state of its own: switch away and look
    st.activate(BUNDLED, &app(), &trust(), 210, None).unwrap();
    assert_eq!(w.entry(&a).status, "confirmed");
}

#[test]
fn two_abnormal_ends_in_a_row_roll_back_to_the_previous_confirmed_host() {
    let w = World::new("rollback");
    let a = w.install(1, 100);
    w.launch(&a, 0, 110); // A confirmed
    let b = w.install(2, 200); // B pending, active
    assert_eq!(w.store().active(), b);
    // first abnormal end (killed or unknown, verdict 4): nothing yet
    let r = w.launch(&b, 4, 210);
    assert!(r.rollback.is_none());
    assert_eq!(w.store().active(), b);
    assert_eq!(w.entry(&b).abnormal, 1);
    // second one, still no clean game in between: back to A
    let r = w.launch(&b, 3, 220);
    let rb = r.rollback.expect("rolled back");
    assert_eq!(
        (rb.from.as_str(), rb.to.as_str(), rb.kind.as_str()),
        (b.as_str(), a.as_str(), "crash")
    );
    assert!(rb.reason.contains("2 fins anormales"), "{}", rb.reason);
    let st = w.store();
    assert_eq!(st.active(), a);
    let e = w.entry(&b);
    assert_eq!((e.status.as_str(), e.usable), ("rolled_back", true));
    assert!(e.status_reason.contains("fins anormales"));
    // a game built with B is known by its stamp, one built with A or by the bundled engine is not
    let set_aside = |sha: Option<&str>| st.is_rolled_back("base", &framework_id("base", sha));
    assert!(set_aside(Some(&b)));
    assert!(!set_aside(Some(&a)) && !set_aside(None));
    // it is recorded in the history the card shows
    let view = st.view(&app(), &trust());
    assert_eq!(view.last_rollback.as_ref().unwrap().to, a);
    assert!(
        view.events
            .iter()
            .any(|ev| ev.text.contains("retour arrière automatique")),
        "{:?}",
        view.events
    );
    // an activation whose history cannot be written (disk full) leaves the pointer alone: the host would run without the counter that rolls it back
    let hold = |flag: &str| {
        let state = w.docs.join("engine/state.json");
        assert!(
            Command::new("chflags")
                .arg(flag)
                .arg(state)
                .status()
                .unwrap()
                .success()
        );
    };
    hold("uchg");
    let refused = st.activate(&b, &app(), &trust(), 225, None);
    hold("nouchg");
    assert!(refused.is_err());
    assert_eq!(st.active(), a);
    // a rolled back host can be tried again on purpose: it is pending again with a fresh counter
    st.activate(&b, &app(), &trust(), 230, None).unwrap();
    assert_eq!(w.entry(&b).status, "active");
    assert_eq!(w.entry(&b).abnormal, 0);
    // but the same pack is not silently reinstalled once rolled back and removed from use
    let r = w.launch(&b, 4, 240);
    assert!(r.rollback.is_none());
}

#[test]
fn a_clean_end_between_two_abnormal_ones_resets_the_count() {
    let w = World::new("reset");
    let a = w.install(1, 100);
    w.launch(&a, 4, 110);
    assert_eq!(w.entry(&a).abnormal, 1);
    let r = w.launch(&a, 0, 120); // a clean game: confirmed, counter at 0
    assert_eq!(r.confirmed.as_deref(), Some(a.as_str()));
    assert_eq!(w.entry(&a).abnormal, 0);
    // later abnormal ends no longer roll a CONFIRMED host back (a heavy game killed by Jetsam is not the host's fault)
    for t in 0..3 {
        let r = w.launch(&a, 4, 130 + t);
        assert!(r.rollback.is_none());
    }
    assert_eq!(w.store().active(), a);
    assert_eq!(w.entry(&a).status, "active");
    let events: Vec<String> = w
        .store()
        .view(&app(), &trust())
        .events
        .into_iter()
        .map(|e| e.text)
        .collect();
    assert!(
        events.iter().any(|t| t.contains("fin anormale")),
        "{events:?}"
    );
}

#[test]
fn the_rollback_goes_to_the_confirmed_one_not_to_a_pending_one_and_else_to_the_bundled_host() {
    let w = World::new("target");
    let a = w.install(1, 100);
    w.launch(&a, 0, 110); // A confirmed
    let b = w.install(2, 200); // B never confirmed
    let c = w.install(3, 300); // C on trial
    w.launch(&c, 4, 310);
    let rb = w.launch(&c, 4, 320).rollback.unwrap();
    assert_eq!(rb.to, a, "A is the last CONFIRMED one; B was only pending");
    assert_eq!(w.entry(&b).status, "pending");
    // with nothing confirmed at all, the bundled host is the way back
    let w2 = World::new("target2");
    let x = w2.install(1, 100);
    w2.launch(&x, 4, 110);
    let rb = w2.launch(&x, 4, 120).rollback.unwrap();
    assert_eq!(rb.to, BUNDLED);
    assert_eq!(w2.store().active(), BUNDLED);
    assert_eq!(w2.store().resolve(&app(), &trust(), 121).path, None);
}

#[test]
fn a_host_that_cannot_even_load_is_rolled_back_at_once() {
    let w = World::new("hard");
    let a = w.install(1, 100);
    w.launch(&a, 0, 110);
    let b = w.install(2, 200);
    w.boot_marker(&b, Some("dlopen-failed"));
    let r = w.store().reconcile(-1, &app(), &trust(), 210);
    let rb = r.rollback.expect("one failed load is enough");
    assert_eq!(rb.to, a);
    assert!(rb.reason.contains("démarrer"), "{}", rb.reason);
    // a boot that returned is a clean end whatever the verdict says
    let c = w.install(3, 300);
    w.boot_marker(&c, Some("returned"));
    let r = w.store().reconcile(4, &app(), &trust(), 310);
    assert_eq!(r.confirmed.as_deref(), Some(c.as_str()));
}

#[test]
fn inconclusive_endings_and_the_bundled_host_change_nothing() {
    let w = World::new("incon");
    let a = w.install(1, 100);
    // verdict 2 (no clean exit) and "no verdict": neither confirms nor counts
    for code in [2, -1] {
        let r = w.launch(&a, code, 110);
        assert!(r.confirmed.is_none() && r.rollback.is_none());
        assert_eq!((w.entry(&a).abnormal, w.store().active()), (0, a.clone()));
    }
    assert_eq!(
        w.store()
            .view(&app(), &trust())
            .entries
            .iter()
            .find(|e| e.id == a)
            .unwrap()
            .status,
        "active"
    );
    // a marker written by the bundled host: nothing to judge
    w.boot_marker(BUNDLED, None);
    let r = w.store().reconcile(4, &app(), &trust(), 120);
    assert!(r.rollback.is_none());
    // no marker at all (a build-only run): nothing
    assert_eq!(
        w.store().reconcile(4, &app(), &trust(), 130),
        Default::default()
    );
    // a marker naming a host that is not in the history any more
    let r = w.launch(&"f".repeat(64), 4, 140);
    assert!(r.rollback.is_none() && r.note.contains("n'est plus"));
}

#[test]
fn a_damaged_or_missing_slot_file_sends_the_launch_back_to_a_good_host() {
    let w = World::new("corrupt");
    let a = w.install(1, 100);
    w.launch(&a, 0, 110);
    let b = w.install(2, 200);
    let st = w.store();
    assert_eq!(
        st.resolve(&app(), &trust(), 210).sha.as_deref(),
        Some(b.as_str())
    );
    // a byte flips on disk
    let p = st.host_path(&b);
    let mut bytes = fs::read(&p).unwrap();
    bytes[40] ^= 0xff;
    fs::write(&p, bytes).unwrap();
    let r = st.resolve(&app(), &trust(), 220);
    assert_eq!(
        r.sha.as_deref(),
        Some(a.as_str()),
        "the last confirmed host takes over"
    );
    let rb = r.fell_back.unwrap();
    assert_eq!(rb.kind, "corrupt");
    assert!(rb.reason.contains("empreinte"), "{}", rb.reason);
    assert_eq!(w.entry(&b).status, "rolled_back");
    // the confirmed one disappears too: the bundled host
    fs::remove_file(st.host_path(&a)).unwrap();
    let r = st.resolve(&app(), &trust(), 230);
    assert_eq!(r.path, None);
    assert_eq!(st.active(), BUNDLED);
    // a pointer to nothing
    fs::write(
        w.docs.join("engine").join(ACTIVE_FILE),
        format!("{}\n", "e".repeat(64)),
    )
    .unwrap();
    assert_eq!(st.resolve(&app(), &trust(), 240).path, None);
    assert_eq!(st.active(), BUNDLED);
    // an unreadable history never blocks the app (with a pointer that makes the launch read it)
    fs::write(
        w.docs.join("engine").join(ACTIVE_FILE),
        format!("{}\n", "d".repeat(64)),
    )
    .unwrap();
    fs::write(w.docs.join("engine").join("state.json"), b"{ nope").unwrap();
    assert_eq!(w.store().resolve(&app(), &trust(), 250).path, None);
    assert!(w.docs.join("engine").join("state.json.bad").exists());
}

// ---- end to end with the real host ------------------------------------------------------------------------------------------------

fn real_host(name: &str) -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../dist/host")
        .join(name);
    let from_env = std::env::var_os("IBUILDER_REAL_HOST").map(PathBuf::from);
    from_env
        .filter(|p| p.is_file())
        .or_else(|| root.is_file().then_some(root))
}

/// Signe sur place, ad hoc, avec `ibuilder-sign`: le même mouvement que le signeur de l'app (zsign), sans certificat.
struct AdhocSigner;
impl HostSigner for AdhocSigner {
    fn sign(&self, dir: &Path, exe: &str) -> Result<String, String> {
        ibuilder_sign::sign_file(&dir.join(exe), Some("dev.ibuilder.app.host"))
            .map_err(|e| e.to_string())?;
        Ok("adhoc(ibuilder-sign)".into())
    }
}

#[test]
fn end_to_end_with_the_real_ios_host() {
    let Some(path) = real_host("host-prebuilt-loadable-ios.dylib") else {
        eprintln!("dist/host/host-prebuilt-loadable-ios.dylib absent: end-to-end skipped");
        return;
    };
    let bytes = fs::read(&path).unwrap();
    let img = inspect(&bytes).unwrap();
    // facts read from the dylib itself
    assert_eq!(img.platform_name(), Some("ios"));
    // the chain is the dylib's own (a local host is rebuilt on whatever chain the engine is at): a 12-hex-digit id, which the app below carries
    let chain = img.chain.clone().expect("the host's shader chain");
    assert!(
        chain.len() == 12 && chain.bytes().all(|b| b.is_ascii_hexdigit()),
        "the host's chain: {chain}"
    );
    assert!(
        img.exports.contains("dm_host_probe_boot") && img.exports.len() > 3000,
        "{}",
        img.exports.len()
    );

    let w = World::new("real");
    let app = AppContract::new(&chain, 202_611_291_200, Platform::Ios);
    let missing: Vec<String> = app
        .required
        .iter()
        .filter(|r| !img.exports.contains(*r))
        .cloned()
        .collect();
    // an older host (before engine-patches/0550) lacks dm_romfs_set_fs_ops: the gate must say so, by name, on the real file
    let (contract, symbols) = if missing.is_empty() {
        (app.clone(), app.required.clone())
    } else {
        let host = bytes.clone();
        let m = manifest_for(&host, &chain, "ios", app.required.clone(), 1);
        let p = w.make_pack("incomplete.ibhost", &host, &m);
        let r = w.store().install(&InstallRequest {
            pack: &p,
            trust: &trust(),
            app: &app,
            signer: &AdhocSigner,
            now: 1,
            activate: true,
            busy: None,
        });
        assert!(
            matches!(&r, Err(HostError::Gate(Gate::ClaimedButNotExported(s))) if *s == missing),
            "{r:?}"
        );
        assert!(!w.docs.join("engine").exists());
        // the same host for an app generation that does not resolve those symbols
        let mut c = app.clone();
        c.required.retain(|r| !missing.contains(r));
        let syms = c.required.clone();
        (c, syms)
    };

    let m = manifest_for(&bytes, &chain, "ios", symbols, 7);
    let p = w.make_pack("real.ibhost", &bytes, &m);
    // verification + gate in the library, then the install signs the real Mach-O in place
    let r = w
        .store()
        .install(&InstallRequest {
            pack: &p,
            trust: &trust(),
            app: &contract,
            signer: &AdhocSigner,
            now: 42,
            activate: true,
            busy: None,
        })
        .unwrap();
    assert_eq!(r.sha, hex_lower(&sha256(&bytes)));
    let slot = w.store().host_path(&r.sha);
    let info = ibuilder_sign::verify_file(&slot).unwrap();
    assert!(
        info.flag_adhoc && info.matches && info.pages_ok == info.n_code,
        "{info:?}"
    );
    let signed = fs::read(&slot).unwrap();
    assert!(signed.len() > bytes.len(), "a signature was added");
    let simg = inspect(&signed).unwrap();
    assert!(
        simg.signed && simg.chain == img.chain && simg.exports == img.exports,
        "signing kept every export and the chain"
    );
    // resolve hands back the slot, with its (signed) hash checked
    let res = w.store().resolve(&contract, &trust(), 50);
    assert_eq!(res.path.as_deref(), Some(slot.as_path()));
    // the state machine on the real slot: a clean game confirms it
    let c = w.launch(&r.sha, 1, 60);
    assert_eq!(c.confirmed.as_deref(), Some(r.sha.as_str()));
    // bundled fallback
    w.store()
        .activate(BUNDLED, &contract, &trust(), 70, None)
        .unwrap();
    assert_eq!(w.store().resolve(&contract, &trust(), 71).path, None);
}

#[test]
fn the_real_simulator_host_reads_as_a_simulator_host() {
    let Some(path) = real_host("host-prebuilt-loadable-sim.dylib") else {
        return;
    };
    let img = inspect(&fs::read(path).unwrap()).unwrap();
    assert_eq!(img.platform_name(), Some("sim"));
    assert_eq!(img.chain.as_deref(), Some("6c53446391cc"));
    assert!(
        !img.exports.contains("nvn_live_set"),
        "no nvn_mtl.m on the simulator host (build-host.sh)"
    );
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_hc-ota-host")
}

#[test]
fn the_cli_packs_the_real_host_with_a_key_from_the_environment_and_verifies_it() {
    let Some(path) = real_host("host-prebuilt-loadable-ios.dylib") else {
        return;
    };
    let w = World::new("cli");
    let out = w.tmp.p().join("real.ibhost");
    let seed_hex = hex_lower(&w.seed);
    let r = Command::new(bin())
        .args([
            "pack",
            "--host",
            path.to_str().unwrap(),
            "--key-env",
            "HC_TEST_SEED",
            "--version",
            "3",
            "--title",
            "Moteur de test",
            "--engine-base",
            "nxnative a3663659",
        ])
        .args([
            "--engine-series",
            "NX2Apple 54 + engine-patches",
            "--engine-label",
            "r3",
            "--created",
            "2026-11-29",
            "--allow-incomplete",
            "--out",
            out.to_str().unwrap(),
        ])
        .env("HC_TEST_SEED", &seed_hex)
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    let pubhex = hex_lower(&w.pubkey());
    let v = Command::new(bin())
        .args([
            "verify",
            "--pack",
            out.to_str().unwrap(),
            "--trusted",
            &pubhex,
            "--chain",
            "6c53446391cc",
            "--build",
            "1",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&v.stdout).to_string() + &String::from_utf8_lossy(&v.stderr);
    assert!(
        text.contains("signature valide") && text.contains("6c53446391cc"),
        "{text}"
    );
    // the app that wants another chain: refused by the gate, exit code 1
    let v = Command::new(bin())
        .args([
            "verify",
            "--pack",
            out.to_str().unwrap(),
            "--trusted",
            &pubhex,
            "--chain",
            "ce42b3f44d72",
        ])
        .output()
        .unwrap();
    assert!(!v.status.success());
    assert!(String::from_utf8_lossy(&v.stderr).contains("mise à jour de l'app"));
    // an expected publisher that is not the signer's
    let other = hex_lower(&hc_ota::public_key(&throwaway(5)));
    let v = Command::new(bin())
        .args([
            "verify",
            "--pack",
            out.to_str().unwrap(),
            "--trusted",
            &other,
        ])
        .output()
        .unwrap();
    assert!(!v.status.success());
    // the seed is never accepted on the command line, and `pack` refuses an incomplete host without the flag
    let v = Command::new(bin())
        .args(["pack", "--host", path.to_str().unwrap(), "--key", &seed_hex])
        .output()
        .unwrap();
    assert!(!v.status.success());
}

// ---- trusted publishers (trust on first use) --------------------------------------------------------------------------------------

impl World {
    /// Un pack de la même dylib factice (`salt`), signé par l'éditeur de graine `throwaway(tag)`.
    fn pack_by(&self, tag: u8, salt: u32) -> (PathBuf, String, [u8; 32]) {
        let host = good_dylib(salt);
        let m = good_manifest(&host, salt + 1);
        let p = self.tmp.p().join(format!("by{tag}-{salt}.ibhost"));
        pack::write_pack(&p, &m, &host, &throwaway(tag)).unwrap();
        (p, m.host.sha256, hc_ota::public_key(&throwaway(tag)))
    }
    fn install_by(
        &self,
        p: &Path,
        t: &TrustList,
        now: u64,
    ) -> Result<hc_ota::host::Installed, HostError> {
        self.install_trusting(p, t, &FakeSigner::ok(), true, now)
    }
    fn engine_written(&self) -> bool {
        self.docs.join("engine").exists()
    }
}

/// Ce que fait l'app: « oui » ajoute l'éditeur (nom donné par l'utilisateur) à la liste, puis installe; « non » ne fait rien.
fn ask_and_install(
    w: &World,
    p: &Path,
    t: &mut TrustList,
    name: &str,
    answer_yes: bool,
    now: u64,
) -> Result<Option<String>, HostError> {
    let a = w.store().assess(p, &app(), t)?;
    if !a.trusted {
        if !answer_yes {
            return Ok(None);
        }
        t.add(name, &a.publisher_key, now)
            .expect("the key of the assessment is addable");
    }
    w.install_by(p, t, now).map(|i| Some(i.sha))
}

#[test]
fn an_unknown_publisher_is_asked_about_first_and_a_no_writes_nothing() {
    let w = World::new("tofu-no");
    let (p, sha, key) = w.pack_by(2, 1);
    let a = w.store().assess(&p, &app(), &TrustList::empty()).unwrap();
    assert!(!a.trusted && a.trusted_name.is_empty());
    assert_eq!(a.publisher, fingerprint(&key));
    assert_eq!(a.publisher_key, hex_lower(&key));
    assert!(
        a.publisher_groups.starts_with("ed25519:") && a.publisher_groups.matches(' ').count() == 7,
        "{}",
        a.publisher_groups
    );
    assert!(a.publisher_short.contains('…'));
    assert_eq!(
        (
            a.sha.as_str(),
            a.chain.as_str(),
            a.platform.as_str(),
            a.others_trusted
        ),
        (sha.as_str(), CHAIN, "ios", 0)
    );
    assert!(
        !w.engine_written(),
        "assessing writes nothing, not even the engine folder"
    );
    // the user says no: nothing is written, nothing is installed
    let mut t = TrustList::empty();
    assert_eq!(
        ask_and_install(&w, &p, &mut t, "Eux", false, 5).unwrap(),
        None
    );
    assert!(t.is_empty());
    assert!(!w.engine_written());
    assert!(w.ids().is_empty());
    // the install itself, called without the answer, refuses on its own
    assert!(matches!(
        w.install_by(&p, &t, 6),
        Err(HostError::Untrusted(_))
    ));
    assert!(!w.engine_written());
}

#[test]
fn a_yes_trusts_the_publisher_and_installs_and_a_known_publisher_is_not_asked_again() {
    let w = World::new("tofu-yes");
    let (p1, sha1, key) = w.pack_by(2, 1);
    let mut t = TrustList::empty();
    assert_eq!(
        ask_and_install(&w, &p1, &mut t, "  Mon CI  ", true, 10)
            .unwrap()
            .as_deref(),
        Some(sha1.as_str())
    );
    assert_eq!(t.len(), 1);
    assert_eq!(
        (
            t.publishers()[0].name.as_str(),
            t.publishers()[0].fingerprint.as_str()
        ),
        ("Mon CI", fingerprint(&key).as_str())
    );
    let e = w
        .store()
        .view(&app(), &t)
        .entries
        .into_iter()
        .find(|e| e.id == sha1)
        .unwrap();
    assert_eq!(
        (
            e.publisher.as_str(),
            e.publisher_name.as_str(),
            e.publisher_trusted,
            e.status.as_str()
        ),
        (fingerprint(&key).as_str(), "Mon CI", true, "active")
    );
    // a second pack of the same publisher: known, no question, straight install
    let (p2, sha2, _) = w.pack_by(2, 2);
    let a = w.store().assess(&p2, &app(), &t).unwrap();
    assert!(a.trusted && a.trusted_name == "Mon CI" && a.lookalike.is_empty());
    assert_eq!(
        ask_and_install(&w, &p2, &mut t, "ignoré", false, 20)
            .unwrap()
            .as_deref(),
        Some(sha2.as_str())
    );
    assert_eq!(t.len(), 1, "no second entry");
    assert_eq!(w.ids(), vec![sha2.clone(), sha1.clone()]);
    // the history event names the publisher
    let ev = w
        .store()
        .view(&app(), &t)
        .events
        .into_iter()
        .map(|e| e.text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        ev.contains("Mon CI") && ev.contains(&fingerprint(&key)[..16]),
        "{ev}"
    );
    // the slot remembers who signed it
    let slot =
        fs::read_to_string(w.docs.join("engine/hosts").join(&sha2).join("slot.json")).unwrap();
    assert!(slot.contains(&fingerprint(&key)), "{slot}");
}

#[test]
fn several_publishers_a_second_unknown_one_still_asks_with_a_warning_to_show() {
    let w = World::new("tofu-two");
    let (pa, sha_a, _) = w.pack_by(2, 1);
    let mut t = TrustList::empty();
    ask_and_install(&w, &pa, &mut t, "CI officielle", true, 10).unwrap();
    // another publisher's pack while one is already trusted: still asked, and the assessment carries what the warning needs
    let (pb, sha_b, key_b) = w.pack_by(3, 2);
    let a = w.store().assess(&pb, &app(), &t).unwrap();
    assert!(!a.trusted);
    assert_eq!(
        a.others_trusted, 1,
        "the warning: you already trust someone else, this is NOT them"
    );
    assert!(
        matches!(w.install_by(&pb, &t, 20), Err(HostError::Untrusted(m)) if m.contains("éditeur inconnu"))
    );
    assert!(!w.ids().contains(&sha_b));
    // no: nothing changes; yes: both publishers are trusted and both hosts are installed
    assert_eq!(
        ask_and_install(&w, &pb, &mut t, "Moi", false, 21).unwrap(),
        None
    );
    assert_eq!(t.len(), 1);
    assert_eq!(
        ask_and_install(&w, &pb, &mut t, "Moi", true, 22)
            .unwrap()
            .as_deref(),
        Some(sha_b.as_str())
    );
    assert_eq!(t.len(), 2);
    let view = w.store().view(&app(), &t);
    let name_of = |sha: &str| {
        view.entries
            .iter()
            .find(|e| e.id == sha)
            .unwrap()
            .publisher_name
            .clone()
    };
    assert_eq!(
        (name_of(&sha_a).as_str(), name_of(&sha_b).as_str()),
        ("CI officielle", "Moi")
    );
    assert_eq!(t.find(&fingerprint(&key_b)).unwrap().name, "Moi");
}

#[test]
fn a_removed_publishers_hosts_stay_listed_but_cannot_be_activated_until_trusted_again() {
    let w = World::new("tofu-remove");
    let (pa, sha_a, key_a) = w.pack_by(2, 1);
    let (pb, sha_b, _key_b) = w.pack_by(3, 2);
    let mut t = TrustList::empty();
    ask_and_install(&w, &pa, &mut t, "A", true, 100).unwrap();
    w.launch(&sha_a, 0, 110); // A's host confirmed
    ask_and_install(&w, &pb, &mut t, "B", true, 200).unwrap(); // B's host on trial and active
    let st = w.store();
    assert_eq!(st.active(), sha_b);
    // the user removes publisher B while its host is active
    let mut without_b = t.clone();
    assert!(without_b.remove(&fingerprint(&hc_ota::public_key(&throwaway(3)))));
    let view = st.view(&app(), &without_b);
    let eb = view
        .entries
        .iter()
        .find(|e| e.id == sha_b)
        .expect("still listed");
    assert!(!eb.publisher_trusted && eb.publisher_name.is_empty());
    assert!(
        eb.disabled_reason
            .as_deref()
            .unwrap()
            .contains("n'est pas (ou plus) de confiance"),
        "{:?}",
        eb.disabled_reason
    );
    // the next build / launch no longer loads it: back to the last confirmed trusted host (A), recorded, B not condemned
    let r = st.resolve(&app(), &without_b, 210);
    assert_eq!(r.sha.as_deref(), Some(sha_a.as_str()));
    let rb = r.fell_back.unwrap();
    assert_eq!(
        (rb.kind.as_str(), rb.to.as_str()),
        ("untrusted", sha_a.as_str())
    );
    assert_eq!(
        w.entry(&sha_b).status,
        "pending",
        "an untrusted publisher is no fault of the host: it is not marked rolled back"
    );
    // it cannot be activated again while its publisher is untrusted
    let e = st
        .activate(&sha_b, &app(), &without_b, 220, None)
        .unwrap_err();
    assert!(
        matches!(e, HostError::Untrusted(_)) && e.to_string().contains("de confiance"),
        "{e}"
    );
    assert_eq!(st.active(), sha_a);
    // nobody trusted: only the bundled host can always be used
    let nobody = TrustList::empty();
    assert!(
        st.activate(BUNDLED, &app(), &nobody, 222, None).is_ok(),
        "the bundled host never depends on trust"
    );
    assert_eq!(st.resolve(&app(), &nobody, 223).path, None);
    assert!(matches!(
        st.activate(&sha_a, &app(), &nobody, 224, None),
        Err(HostError::Untrusted(_))
    ));
    // with nobody trusted, the resolve of an active OTA host falls back to the bundled one (and does not condemn it)
    st.activate(&sha_a, &app(), &t, 225, None).unwrap();
    let r = st.resolve(&app(), &nobody, 226);
    assert_eq!(
        (r.path, r.fell_back.map(|f| f.to)),
        (None, Some(BUNDLED.to_string()))
    );
    assert_eq!(w.entry(&sha_a).status, "confirmed");
    // trusted again (the same key, any name): usable and activatable
    let mut again = nobody.clone();
    again.add("A de nouveau", &hex_lower(&key_a), 300).unwrap();
    assert!(
        st.view(&app(), &again)
            .entries
            .iter()
            .find(|e| e.id == sha_a)
            .unwrap()
            .usable
    );
    st.activate(&sha_a, &app(), &again, 301, None).unwrap();
    assert_eq!(
        st.resolve(&app(), &again, 302).sha.as_deref(),
        Some(sha_a.as_str())
    );
    // trust does not gate housekeeping: a removed publisher's host can still be deleted
    assert!(st.delete(&sha_b, 310, None).is_ok());
}

#[test]
fn a_host_kept_without_a_publisher_cannot_be_used() {
    let w = World::new("tofu-legacy-state");
    let a = w.install(1, 100);
    let _b = w.install(2, 200);
    let state = w.docs.join("engine/state.json");
    let text = fs::read_to_string(&state).unwrap();
    let blank = text.replace(
        &format!(
            "\"publisher\": \"{}\"",
            fingerprint(&hc_ota::public_key(&throwaway(1)))
        ),
        "\"publisher\": \"\"",
    );
    assert_ne!(text, blank);
    fs::write(&state, blank).unwrap();
    let e = w
        .store()
        .activate(&a, &app(), &trust(), 300, None)
        .unwrap_err();
    assert!(e.to_string().contains("inconnu"), "{e}");
    assert_eq!(
        w.store().resolve(&app(), &trust(), 301).path,
        None,
        "the active one has no publisher either: bundled"
    );
}

#[test]
fn the_cli_makes_keys_prints_fingerprints_and_packs_with_the_publisher_key() {
    let w = World::new("cli-synth");
    let dylib = w.tmp.p().join("host.dylib");
    fs::write(&dylib, good_dylib(5)).unwrap();
    // genkey: a seed, a public key and its fingerprint
    let g = Command::new(bin()).arg("genkey").output().unwrap();
    assert!(g.status.success());
    let out = String::from_utf8_lossy(&g.stdout).to_string();
    let hexes: Vec<&str> = out
        .split_whitespace()
        .filter(|t| t.len() == 64 && t.bytes().all(|c| c.is_ascii_hexdigit()))
        .collect();
    assert_eq!(hexes.len(), 2, "the seed and the public key: {out}");
    assert!(out.contains("ed25519:"));
    // fingerprint <pubkey> agrees with the library, in three forms
    let pubhex = hex_lower(&w.pubkey());
    let f = Command::new(bin())
        .args(["fingerprint", &pubhex])
        .output()
        .unwrap();
    assert!(f.status.success());
    let ftext = String::from_utf8_lossy(&f.stdout).to_string();
    assert!(ftext.starts_with(&fingerprint(&w.pubkey())), "{ftext}");
    assert!(ftext.contains('…') && ftext.contains("groupes"));
    assert!(
        !Command::new(bin())
            .args(["fingerprint", "abcd"])
            .output()
            .unwrap()
            .status
            .success()
    );
    // pack embeds the publisher key; verify prints it and checks --trusted against it
    let pack_path = w.tmp.p().join("s.ibhost");
    let r = Command::new(bin())
        .args([
            "pack",
            "--host",
            dylib.to_str().unwrap(),
            "--key-env",
            "HC_TEST_SEED2",
            "--version",
            "2",
            "--title",
            "Moteur factice",
            "--engine-base",
            "nxnative",
        ])
        .args([
            "--engine-series",
            "essai",
            "--engine-label",
            "r2",
            "--created",
            "2026-11-29",
            "--out",
            pack_path.to_str().unwrap(),
        ])
        .env("HC_TEST_SEED2", hex_lower(&w.seed))
        .output()
        .unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
    assert!(String::from_utf8_lossy(&r.stdout).contains(&fingerprint(&w.pubkey())));
    assert_eq!(&fs::read(&pack_path).unwrap()[48..80], &w.pubkey());
    let v = Command::new(bin())
        .args([
            "verify",
            "--pack",
            pack_path.to_str().unwrap(),
            "--trusted",
            &fingerprint(&w.pubkey()),
        ])
        .output()
        .unwrap();
    let vt = String::from_utf8_lossy(&v.stdout).to_string();
    assert!(
        v.status.success()
            && vt.contains(&fingerprint(&w.pubkey()))
            && vt.contains("éditeur attendu : oui"),
        "{vt}"
    );
    let v = Command::new(bin())
        .args([
            "verify",
            "--pack",
            pack_path.to_str().unwrap(),
            "--trusted",
            &fingerprint(&hc_ota::public_key(&throwaway(4))),
        ])
        .output()
        .unwrap();
    assert!(
        !v.status.success()
            && String::from_utf8_lossy(&v.stderr).contains("ne lui fais pas confiance")
    );
    // without --trusted it says what the signature does and does not prove
    let v = Command::new(bin())
        .args(["verify", "--pack", pack_path.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(v.status.success() && String::from_utf8_lossy(&v.stdout).contains("pas sa fiabilité"));
    // and the library reads it back through the store like the app does
    let a = w
        .store()
        .assess(&pack_path, &app(), &TrustList::empty())
        .unwrap();
    assert_eq!(a.publisher, fingerprint(&w.pubkey()));
}

/// The contract read against a real export trie (no `dlopen`): a symbol the dylib exports is "exported", one it lacks is not, and the
/// report has exactly the contract's symbols.
#[test]
fn the_host_surface_report_reads_the_export_trie_of_the_dylib() {
    let b = synth_dylib(
        2,
        &["dm_front_set_layer", "mtl_low_latency_set", "dm_not_asked"],
        CHAIN,
        7,
    );
    let img = hc_ota::host::inspect(&b).expect("a dylib");
    let rows = hc_ota::host::surface::report(&img.exports);
    assert_eq!(rows.len(), hc_ota::host::surface::contract().len());
    let exported: Vec<&str> = rows
        .iter()
        .filter(|r| r.exported)
        .map(|r| r.symbol.as_str())
        .collect();
    assert_eq!(exported, vec!["dm_front_set_layer", "mtl_low_latency_set"]);
    assert!(
        rows.iter()
            .any(|r| r.symbol == "dm_front_set_picture_fit" && r.live && !r.exported)
    );
}
