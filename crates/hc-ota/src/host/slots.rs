//! Les emplacements du moteur, leur historique et le retour arrière.
//!
//! ```text
//! Documents/engine/
//!   hosts/<sha256>/host.dylib     la dylib signée (le nom est le SHA-256 du pack, avant signature)
//!   hosts/<sha256>/slot.json      le manifeste authentifié + ce que la signature a produit
//!   active                        "bundled" ou un sha256: le moteur que le prochain build / la prochaine partie utilise
//!   state.json                    l'historique: une entrée par moteur gardé (le plus récent d'abord), N, le dernier retour arrière
//!   boot.marker                   écrit par l'étape 5 AVANT le dlopen, complété si le démarrage revient
//!   staging/                      brouillon d'une installation (vidé au refus comme au succès)
//! ```
//!
//! Le moteur intégré à l'app n'est jamais un emplacement: c'est lui que l'on retrouve quand plus rien ne convient. Un moteur installé est **`pending`** jusqu'à
//! ce qu'une partie avec lui se termine normalement (**`confirmed`**), ou **`rolled_back`** (avec la raison).
//!
//! ## Machine d'états du démarrage ([`Store::reconcile`])
//!
//! Une partie se termine en général **en tuant le processus**: sa fin est jugée **au lancement suivant**, à partir du marqueur (`host=<sha|bundled>`, plus
//! `ended=` si le démarrage est revenu) et du verdict de `ibuilder_classify_previous_run_exit`:
//!
//! | ce que le lancement trouve | pour le moteur du marqueur |
//! |---|---|
//! | `ended=returned`, ou verdict 0 / 1 / 5 (fin conçue, fin du joueur, sortie du jeu) | fin **propre**: compteur à 0; `pending` → `confirmed` (puis élagage) |
//! | verdict 3 / 4 (faute dans l'invité, tué ou inconnu) | fin **anormale**: compteur +1 |
//! | `ended=returned-error` (le point d'entrée a rendu une erreur) | fin **anormale**: compteur +1, quel que soit le verdict |
//! | `ended=dlopen-failed` / `no-entry-point` | échec **dur**: compteur +2 |
//! | verdict 2 (sans sortie propre) ou aucun verdict | **non concluant**: rien ne change |
//!
//! Un moteur `pending` dont le compteur atteint 2 devient `rolled_back` et l'actif devient le **dernier moteur `confirmed`** compatible, sinon le moteur
//! intégré. Un moteur déjà `confirmed` n'est jamais écarté automatiquement: un jeu lourd peut être tué par Jetsam sans que le moteur y soit pour quelque chose.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::hex::hex_lower;
use crate::install::write_atomic;
use crate::manifest::sha256;

use super::gate::{AppContract, Compat, Gate, check_pack};
use super::macho;
use super::manifest::{HOST_FILE, is_sha256_hex};
use super::pack;
use super::trust::{TrustList, fingerprint, fingerprint_groups, fingerprint_short};

/// L'identifiant du moteur intégré dans le pointeur `active` et dans l'écran.
pub const BUNDLED: &str = "bundled";
pub const ACTIVE_FILE: &str = "active";
pub const STATE_FILE: &str = "state.json";
pub const MARKER_FILE: &str = "boot.marker";
pub const MARKER_LAST: &str = "boot.marker.last";
const RUNNING_MARKER: &str = "gameapp.running";
const DEFAULT_KEPT: u32 = 3;
const MAX_KEPT: u32 = 10;
const MAX_EVENTS: usize = 40;

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

fn sha256_file(path: &Path) -> std::io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

// ---- errors -----------------------------------------------------------------------------------------------------------------------

#[derive(Debug)]
pub enum HostError {
    /// Le pack n'a pas passé la vérification (signature, CRC, empreinte, forme).
    Pack(Error),
    /// La dylib n'est pas une dylib arm64 lisible.
    Image(String),
    /// La passerelle de compatibilité refuse.
    Gate(Gate),
    /// Un build ou une partie tourne: aucun changement de moteur.
    Busy(String),
    /// L'éditeur du moteur n'est pas de confiance (inconnu, ou retiré de la liste): le message dit lequel et que faire.
    Untrusted(String),
    /// La signature de la dylib a échoué (pas de certificat, signeur refusé).
    Signer(String),
    /// Toute autre raison, en français.
    Refused(String),
    Io(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostError::Pack(e) => write!(f, "pack moteur refusé : {e}"),
            HostError::Image(m) => write!(f, "dylib illisible : {m}"),
            HostError::Gate(g) => write!(f, "moteur incompatible : {g}"),
            HostError::Busy(m) => write!(f, "changement de moteur refusé : {m}"),
            HostError::Untrusted(m) => write!(f, "{m}"),
            HostError::Signer(m) => write!(f, "{m}"),
            HostError::Refused(m) => write!(f, "{m}"),
            HostError::Io(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for HostError {}

impl From<Error> for HostError {
    fn from(e: Error) -> Self {
        HostError::Pack(e)
    }
}

fn io(what: &str, e: std::io::Error) -> HostError {
    HostError::Io(format!("{what} : {e}"))
}

// ---- persistent state -------------------------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Pending,
    Confirmed,
    RolledBack,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Confirmed => "confirmed",
            Status::RolledBack => "rolled_back",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Entry {
    pub sha: String,
    pub title: String,
    pub version: u32,
    pub created: String,
    pub engine_base: String,
    pub engine_series: String,
    pub engine_label: String,
    pub compat: Compat,
    pub installed_at: u64,
    pub size: u64,
    /// SHA-256 du fichier tel qu'il est sur le disque, signature comprise: ce que `resolve` revérifie.
    pub signed_sha256: String,
    pub sign_mode: String,
    /// L'empreinte entière de l'éditeur qui a signé le pack (`ed25519:` + SHA-256 de sa clé). Vide: inconnu, donc jamais de confiance.
    pub publisher: String,
    /// Sa clé publique, en hexadécimal.
    pub publisher_key: String,
    pub status: Status,
    pub status_reason: String,
    pub pinned: bool,
    /// Fins anormales consécutives (remis à 0 par une fin propre).
    pub abnormal: u32,
    pub confirmed_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Event {
    pub at: u64,
    pub text: String,
}

/// Un retour arrière: automatique (`crash`, `incompatible`, `corrupt`) ou noté par l'historique.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Rollback {
    pub at: u64,
    pub from: String,
    pub to: String,
    pub kind: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct State {
    format: String,
    max_kept: u32,
    /// Le plus récent d'abord.
    entries: Vec<Entry>,
    last_rollback: Option<Rollback>,
    events: Vec<Event>,
}

impl Default for State {
    fn default() -> Self {
        State {
            format: "ibhosts/1".into(),
            max_kept: DEFAULT_KEPT,
            entries: Vec::new(),
            last_rollback: None,
            events: Vec::new(),
        }
    }
}

impl State {
    fn event(&mut self, at: u64, text: impl Into<String>) {
        self.events.push(Event {
            at,
            text: text.into(),
        });
        if self.events.len() > MAX_EVENTS {
            let drop = self.events.len() - MAX_EVENTS;
            self.events.drain(..drop);
        }
    }
    fn find(&self, sha: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.sha == sha)
    }
}

/// `sha[..8]` sûr: jamais au milieu d'un caractère (l'identifiant vient de l'argument FFI ou de
/// l'historique, il n'est pas garanti ASCII).
fn short(sha: &str) -> &str {
    crate::text::head(sha, 8)
}

/// Temporaire laissé directement dans `Documents/engine` par un `write_atomic` interrompu
/// (`.state.json.tmp.<pid>.<seq>`, `.active.tmp.<pid>.<seq>`, `state.json.tmp-*`, etc.).
fn is_stale_tmp_name(name: &str) -> bool {
    name.contains(".tmp.") || name.contains(".tmp-") || name.ends_with(".tmp")
}

/// L'historique est un fichier de `Documents`: ce qui y est écrit ne vient pas forcément de cette
/// app (un moteur OTA écrit dans le même bac à sable, l'app Fichiers le modifie). Deux champs de
/// `Entry` servent à construire un chemin et à découper du texte, donc ils sont validés ici — une
/// fois, à la lecture — plutôt qu'à chaque écran qui les montre.
fn sanitize_history(st: &mut State) {
    // `sha` nomme `hosts/<sha>/host.dylib`: autre chose que 64 hexadécimaux serait un chemin qui
    // sort de `Documents/engine` (et un id que `activate`/`delete` refusent de toute façon).
    st.entries.retain(|e| is_sha256_hex(&e.sha));
    for e in &mut st.entries {
        // une empreinte inutilisable se lit « éditeur inconnu » (l'entrée reste supprimable et
        // réinstallable) au lieu de faire échouer tout écran qui l'affiche.
        if !crate::host::trust::parse_fingerprint(&e.publisher).is_some_and(|f| f == e.publisher) {
            e.publisher.clear();
        }
    }
}

/// `id` est un nom d'emplacement: un SHA-256 sous la forme que `active` accepte, ou `bundled`. Un
/// appelant qui passe autre chose (un titre, un nom accentué, une chaîne vide) reçoit un refus,
/// jamais une panique et jamais un chemin construit avec.
fn ensure_known_id(id: &str) -> Result<(), HostError> {
    if id == BUNDLED || is_sha256_hex(id) {
        return Ok(());
    }
    Err(HostError::Refused(
        "identifiant de moteur inconnu : un SHA-256 (64 chiffres hexadécimaux) ou « bundled » est attendu".into(),
    ))
}

/// Pourquoi l'éditeur d'un moteur déjà gardé ne permet pas de l'utiliser (`None`: il est de confiance).
fn distrust_reason(e: &Entry, trust: &TrustList) -> Option<String> {
    if e.publisher.is_empty() {
        return Some("l'éditeur de ce moteur est inconnu (installé sans clé d'éditeur) : il ne peut plus être utilisé".into());
    }
    if trust.trusts(&e.publisher) {
        return None;
    }
    Some(format!(
        "l'éditeur de ce moteur ({}) n'est pas (ou plus) de confiance : refais-lui confiance (Éditeurs de confiance › Ajouter une clé…) pour l'utiliser",
        fingerprint_short(&e.publisher)
    ))
}

/// `sha256("ibhost-fw\n<base>\n<sha>")`, 16 premiers hexadécimaux: l'identité de framework quand un moteur OTA est actif.
/// Le moteur intégré garde `base` tel quel. Un moteur différent change donc l'identité (les jeux construits sont à réassembler et
/// à signer, pas à retraduire: les shaders sont indexés par la chaîne, qui est la même par construction).
pub fn framework_id(base: &str, host_sha: Option<&str>) -> String {
    match host_sha {
        None => base.to_string(),
        Some(sha) => {
            hex_lower(&sha256(format!("ibhost-fw\n{base}\n{sha}").as_bytes()))[..16].to_string()
        }
    }
}

// ---- API types --------------------------------------------------------------------------------------------------------------------

/// Signe la dylib d'un emplacement **sur place** (`<dir>/<exe>`). Retourne le mode (« identity(zsign, in-memory .p12) », …)
/// ou le message français du refus. L'app branche ici `gameapp_sign`; un test branche ce qu'il veut.
pub trait HostSigner {
    fn sign(&self, dir: &Path, exe: &str) -> Result<String, String>;
}

pub struct InstallRequest<'a> {
    pub pack: &'a Path,
    /// Les éditeurs de confiance de l'utilisateur. Un pack d'un autre éditeur est refusé (rien n'est écrit): c'est à l'appelant de poser
    /// la question (`Store::assess`), d'ajouter l'éditeur à la liste si l'utilisateur dit oui, puis de rappeler.
    pub trust: &'a TrustList,
    pub app: &'a AppContract,
    pub signer: &'a dyn HostSigner,
    pub now: u64,
    /// Rendre le moteur actif tout de suite (`pending`).
    pub activate: bool,
    /// Une raison d'occupation connue de l'appelant (un build en cours dans ce processus).
    pub busy: Option<&'a str>,
}

impl std::fmt::Debug for InstallRequest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallRequest")
            .field("pack", &self.pack)
            .field("activate", &self.activate)
            .field("busy", &self.busy)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub sha: String,
    pub title: String,
    pub activated: bool,
    pub sign_mode: String,
}

/// Ce que l'on sait d'un pack **avant** d'écrire quoi que ce soit: il est authentique (signé par la clé qu'il porte), passe la passerelle
/// et n'est pas déjà gardé; reste à savoir si son éditeur est de confiance. C'est ce que l'app montre à la question « Faire confiance à
/// cet éditeur ? ».
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Assessment {
    /// L'empreinte entière (`ed25519:` + 64 hexadécimaux), sa forme courte et sa forme par groupes de 8.
    pub publisher: String,
    pub publisher_short: String,
    pub publisher_groups: String,
    /// La clé publique de l'éditeur (hexadécimal): ce que l'app passe à `TrustList::add` si l'utilisateur dit oui.
    pub publisher_key: String,
    pub trusted: bool,
    /// Le nom que l'utilisateur lui a donné, s'il est de confiance.
    pub trusted_name: String,
    /// Combien d'AUTRES éditeurs sont déjà de confiance (avertissement renforcé quand c'est > 0 et que celui-ci est inconnu).
    pub others_trusted: usize,
    /// Le nom d'un éditeur de confiance dont l'empreinte lui ressemble (même début ou même fin) sans être la même: une clé fabriquée.
    pub lookalike: String,
    pub sha: String,
    pub title: String,
    pub version: u32,
    pub created: String,
    pub label: String,
    pub engine_base: String,
    pub engine_series: String,
    pub chain: String,
    pub platform: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reconciled {
    /// Le moteur passé `confirmed` par ce lancement.
    pub confirmed: Option<String>,
    /// Le retour arrière automatique, s'il y en a eu un.
    pub rollback: Option<Rollback>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// Le chemin de la dylib du moteur OTA actif, `None` pour le moteur intégré.
    pub path: Option<PathBuf>,
    pub sha: Option<String>,
    pub label: String,
    /// Si le lancement a dû abandonner le moteur actif (incompatible, altéré): ce qui s'est passé.
    pub fell_back: Option<Rollback>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ViewEntry {
    pub id: String,
    pub bundled: bool,
    pub title: String,
    pub label: String,
    pub engine_base: String,
    pub engine_series: String,
    pub chain: String,
    pub platform: String,
    pub version: u32,
    pub created: String,
    pub installed_at: u64,
    pub size: u64,
    /// `active`, `confirmed`, `pending` ou `rolled_back`.
    pub status: String,
    pub status_reason: String,
    pub pinned: bool,
    pub abnormal: u32,
    /// L'empreinte entière de l'éditeur (vide pour l'intégré), le nom que l'utilisateur lui a donné (vide s'il n'est plus de confiance)
    /// et s'il l'est encore.
    pub publisher: String,
    pub publisher_name: String,
    pub publisher_trusted: bool,
    /// Peut-on passer dessus maintenant (éditeur de confiance, compatible avec cette app, fichier présent)?
    pub usable: bool,
    pub disabled_reason: Option<String>,
    pub deletable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub active: String,
    pub max_kept: u32,
    pub disk_bytes: u64,
    pub last_rollback: Option<Rollback>,
    pub entries: Vec<ViewEntry>,
    /// Les 12 derniers événements, le plus récent d'abord.
    pub events: Vec<Event>,
}

/// Un pack vérifié et passé à la passerelle: rien n'a encore été écrit.
struct Checked {
    verified: pack::VerifiedHostPack,
    image: macho::HostImage,
    compat: Compat,
    /// L'empreinte entière de l'éditeur.
    fp: String,
}

// ---- the store --------------------------------------------------------------------------------------------------------------------

#[derive(Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    /// `docs` est `Documents`; les emplacements sont dans `Documents/engine`.
    pub fn new(docs: &Path) -> Store {
        Store {
            root: docs.join("engine"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Écrit une décision dans le journal borné (`hc_core::decisions`). Un journal qui ne peut pas
    /// s'écrire ne doit jamais faire échouer une activation ou un retour arrière : l'erreur est
    /// ignorée ici, volontairement.
    fn decide(&self, now: u64, kind: &str, fields: &[(&str, &str)]) {
        let _ = hc_core::decisions::record(self.docs(), now as i64, kind, fields);
    }

    pub fn slot_dir(&self, sha: &str) -> PathBuf {
        self.root.join("hosts").join(sha)
    }

    pub fn host_path(&self, sha: &str) -> PathBuf {
        self.slot_dir(sha).join(HOST_FILE)
    }

    /// Removes a slot's folder, never anything outside `engine/hosts`: the `sha` comes from `state.json` in `Documents`
    /// (checked as a SHA-256 when read, and checked again here at the deletion).
    fn remove_slot(&self, sha: &str) {
        let _ = hc_core::path::remove_dir_all_under(&self.root.join("hosts"), &self.slot_dir(sha));
    }

    fn staging(&self) -> PathBuf {
        self.root.join("staging")
    }

    fn docs(&self) -> &Path {
        self.root.parent().unwrap_or(Path::new("."))
    }

    /// Charge `state.json` et indique si l'état est suffisamment sûr pour balayer les dossiers
    /// orphelins sous `hosts/` (`true` quand `state.json` a été lu proprement, ou qu'il n'existe
    /// pas sans `state.json.bad` et avec `active == bundled`). Un `state.json` corrompu ou
    /// illisible rend `false` afin de ne jamais supprimer des moteurs sains.
    fn load_checked(&self) -> (State, bool) {
        let p = self.root.join(STATE_FILE);
        match fs::read(&p) {
            Ok(b) => match serde_json::from_slice::<State>(&b) {
                Ok(mut s) => {
                    sanitize_history(&mut s);
                    (s, true)
                }
                Err(_) => {
                    // an unreadable history must never block the app: keep the evidence, start again from the bundled host
                    let _ = fs::rename(&p, self.root.join("state.json.bad"));
                    (State::default(), false)
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let active_bundled = match fs::read_to_string(self.root.join(ACTIVE_FILE)) {
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => true,
                    Ok(s) => s.trim() == BUNDLED,
                    _ => false,
                };
                let clean = !self.root.join("state.json.bad").exists() && active_bundled;
                (State::default(), clean)
            }
            Err(_) => (State::default(), false),
        }
    }

    fn load(&self) -> State {
        self.load_checked().0
    }

    /// Balaye les restes d'une installation ou d'une écriture atomique tuée en cours de route.
    ///
    /// Ne doit être appelée **que sous [`lock()`]** : `install()` garde le verrou pendant toute
    /// la durée du staging et du renommage, donc tout ce qui traîne dans `staging/` ou comme
    /// fichier `.tmp` directement sous `self.root` est nécessairement orphelin.
    ///
    /// Les sous-dossiers inconnus de `hosts/` ne sont balayés que si `state_clean` vaut `true`,
    /// pour qu'un `state.json` corrompu ne fasse jamais disparaître des moteurs sains.
    fn sweep_orphans(
        &self,
        _lock: &std::sync::MutexGuard<'static, ()>,
        st: &State,
        state_clean: bool,
    ) {
        if !self.root.is_dir() {
            return;
        }
        // a) Tout le contenu restant dans `staging/` provient d'une installation tuée.
        let staging = self.staging();
        if fs::symlink_metadata(&staging).is_ok_and(|m| m.file_type().is_dir()) {
            if let Ok(rd) = fs::read_dir(&staging) {
                for entry in rd.flatten() {
                    let path = entry.path();
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        let _ = hc_core::path::remove_dir_all_under(&self.root, &path);
                    } else {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
            let _ = fs::remove_dir(&staging);
        }

        // b) Fichiers temporaires orphelins laissés directement sous `self.root` par `write_atomic`.
        if let Ok(rd) = fs::read_dir(&self.root) {
            for entry in rd.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_file()) {
                    continue;
                }
                let name = entry.file_name();
                if is_stale_tmp_name(&name.to_string_lossy()) {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }

        // c) Sous-dossiers orphelins sous `hosts/`, uniquement quand `state.json` est propre.
        if !state_clean {
            return;
        }
        let hosts_dir = self.root.join("hosts");
        if !fs::symlink_metadata(&hosts_dir).is_ok_and(|m| m.file_type().is_dir()) {
            return;
        }
        let active = self.active();
        if let Ok(rd) = fs::read_dir(&hosts_dir) {
            for entry in rd.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let name = entry.file_name();
                let keep = name
                    .to_str()
                    .is_some_and(|n| n == active || st.entries.iter().any(|e| e.sha == n));
                if !keep {
                    let _ = hc_core::path::remove_dir_all_under(&self.root, &entry.path());
                }
            }
        }
    }

    fn save(&self, st: &State) -> Result<(), HostError> {
        let bytes = serde_json::to_vec_pretty(st)
            .map_err(|e| HostError::Io(format!("sérialisation de l'historique : {e}")))?;
        write_atomic(&self.root.join(STATE_FILE), &bytes).map_err(|e| HostError::Io(e.to_string()))
    }

    /// Le framework d'identité `id`, assemblé par l'app `base`, contient-il un moteur que le retour arrière a écarté?
    pub fn is_rolled_back(&self, base: &str, id: &str) -> bool {
        self.load().entries.iter().any(|e| {
            e.status == Status::RolledBack && framework_id(base, Some(e.sha.as_str())) == id
        })
    }

    /// Le pointeur `active`, lu sans rien vérifier d'autre: `bundled` s'il manque ou s'il est illisible.
    pub fn active(&self) -> String {
        match fs::read_to_string(self.root.join(ACTIVE_FILE)) {
            Ok(s) => {
                let s = s.trim();
                if is_sha256_hex(s) {
                    s.to_string()
                } else {
                    BUNDLED.to_string()
                }
            }
            Err(_) => BUNDLED.to_string(),
        }
    }

    fn set_active(&self, id: &str) -> Result<(), HostError> {
        write_atomic(&self.root.join(ACTIVE_FILE), format!("{id}\n").as_bytes())
            .map_err(|e| HostError::Io(e.to_string()))
    }

    fn ensure_idle(&self, busy: Option<&str>) -> Result<(), HostError> {
        if let Some(b) = busy {
            return Err(HostError::Busy(b.to_string()));
        }
        if self.docs().join(RUNNING_MARKER).exists() {
            return Err(HostError::Busy(
                "un build ou une partie est en cours (ou le verdict du run précédent n'a pas été lu) : attends sa fin, puis réessaie".into(),
            ));
        }
        Ok(())
    }

    fn slot_present(&self, e: &Entry) -> Result<(), String> {
        let p = self.host_path(&e.sha);
        match fs::metadata(&p) {
            Ok(m) if m.is_file() && m.len() == e.size => Ok(()),
            Ok(_) => Err("le fichier du moteur ne fait plus la taille enregistrée".into()),
            Err(_) => Err("le fichier du moteur a disparu".into()),
        }
    }

    fn slot_verified(&self, e: &Entry) -> Result<(), String> {
        self.slot_present(e)?;
        match sha256_file(&self.host_path(&e.sha)) {
            Ok(h) if hex_lower(&h) == e.signed_sha256 => Ok(()),
            Ok(_) => Err(
                "l'empreinte du fichier du moteur ne correspond plus à celle de l'installation"
                    .into(),
            ),
            Err(_) => Err("le fichier du moteur est illisible".into()),
        }
    }

    // ---- reading ------------------------------------------------------------------------------------------------------------------

    /// Octets occupés par les moteurs gardés (`hosts/`).
    pub fn disk_bytes(&self) -> u64 {
        fn walk(p: &Path) -> u64 {
            let Ok(rd) = fs::read_dir(p) else { return 0 };
            rd.flatten()
                .map(|e| {
                    let path = e.path();
                    match e.metadata() {
                        Ok(m) if m.is_dir() => walk(&path),
                        Ok(m) => m.len(),
                        Err(_) => 0,
                    }
                })
                .sum()
        }
        walk(&self.root.join("hosts"))
    }

    /// Tout ce que l'écran montre, prêt à être sérialisé.
    pub fn view(&self, app: &AppContract, trust: &TrustList) -> View {
        let _g = lock();
        let st = self.load();
        let active = self.active();
        let mut entries: Vec<ViewEntry> = Vec::new();
        for e in &st.entries {
            let (usable, why) = match (
                distrust_reason(e, trust),
                e.compat.check_app(app),
                self.slot_present(e),
            ) {
                (Some(m), _, _) => (false, Some(m)),
                (_, Err(g), _) => (false, Some(g.to_string())),
                (_, _, Err(m)) => (false, Some(m)),
                _ => (true, None),
            };
            let is_active = e.sha == active;
            entries.push(ViewEntry {
                id: e.sha.clone(),
                bundled: false,
                title: e.title.clone(),
                label: e.engine_label.clone(),
                engine_base: e.engine_base.clone(),
                engine_series: e.engine_series.clone(),
                chain: e.compat.chain.clone(),
                platform: e.compat.platform.clone(),
                version: e.version,
                created: e.created.clone(),
                installed_at: e.installed_at,
                size: e.size,
                status: if is_active {
                    "active".into()
                } else {
                    e.status.as_str().into()
                },
                status_reason: e.status_reason.clone(),
                pinned: e.pinned,
                abnormal: e.abnormal,
                publisher: e.publisher.clone(),
                publisher_name: trust
                    .find(&e.publisher)
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
                publisher_trusted: trust.trusts(&e.publisher),
                usable: usable && !is_active,
                disabled_reason: why,
                deletable: !is_active,
            });
        }
        entries.push(ViewEntry {
            id: BUNDLED.into(),
            bundled: true,
            title: "Moteur intégré à l'app".into(),
            label: "intégré".into(),
            engine_base: String::new(),
            engine_series: String::new(),
            chain: app.chain.clone(),
            platform: app.platform.name().into(),
            version: 0,
            created: String::new(),
            installed_at: 0,
            size: 0,
            status: if active == BUNDLED {
                "active".into()
            } else {
                "confirmed".into()
            },
            status_reason: String::new(),
            pinned: false,
            abnormal: 0,
            publisher: String::new(),
            publisher_name: String::new(),
            publisher_trusted: true,
            usable: active != BUNDLED,
            disabled_reason: None,
            deletable: false,
        });
        View {
            active,
            max_kept: st.max_kept,
            disk_bytes: self.disk_bytes(),
            last_rollback: st.last_rollback.clone(),
            entries,
            events: st.events.iter().rev().take(12).cloned().collect(),
        }
    }

    // ---- install ------------------------------------------------------------------------------------------------------------------

    /// Vérifie le pack en entier (signature par la clé qu'il porte, CRC, empreintes, règles) et passe la passerelle sur la dylib, sans rien écrire.
    fn check(&self, pack_path: &Path, app: &AppContract) -> Result<Checked, HostError> {
        let verified = pack::verify(pack_path)?;
        let image = macho::inspect(&verified.host).map_err(HostError::Image)?;
        let compat = check_pack(&verified.manifest, &image, app).map_err(HostError::Gate)?;
        let fp = fingerprint(&verified.publisher);
        Ok(Checked {
            verified,
            image,
            compat,
            fp,
        })
    }

    fn refuse_known(&self, st: &State, sha: &str) -> Result<(), HostError> {
        let Some(i) = st.find(sha) else { return Ok(()) };
        let e = &st.entries[i];
        Err(HostError::Refused(match e.status {
            Status::RolledBack => format!(
                "ce moteur ({}) a déjà été installé puis écarté automatiquement : {}. Supprime-le de l'historique pour le réinstaller.",
                short(sha),
                e.status_reason
            ),
            _ if self.active() == sha => {
                format!("ce moteur ({}) est déjà le moteur actif", short(sha))
            }
            _ => format!(
                "ce moteur ({}) est déjà dans l'historique : utilise « Utiliser cette version »",
                short(sha)
            ),
        }))
    }

    /// Ce que l'app doit montrer avant d'installer, **sans rien écrire**: le pack est authentique, compatible, pas déjà gardé; son
    /// éditeur est-il de confiance? C'est le point de départ de « Faire confiance à cet éditeur ? » (éditeur inconnu → la question; connu →
    /// l'installation directe). Un pack refusé (signature, format ancien sans clé, passerelle…) l'est ici, avant toute question.
    pub fn assess(
        &self,
        pack_path: &Path,
        app: &AppContract,
        trust: &TrustList,
    ) -> Result<Assessment, HostError> {
        let c = self.check(pack_path, app)?;
        {
            let _g = lock();
            self.refuse_known(&self.load(), &c.verified.manifest.host.sha256)?;
        }
        let m = &c.verified.manifest;
        let known = trust.find(&c.fp);
        Ok(Assessment {
            publisher_short: fingerprint_short(&c.fp),
            publisher_groups: fingerprint_groups(&c.fp),
            publisher_key: hex_lower(&c.verified.publisher),
            trusted: known.is_some(),
            trusted_name: known.map(|p| p.name.clone()).unwrap_or_default(),
            others_trusted: trust
                .publishers()
                .iter()
                .filter(|p| p.fingerprint != c.fp)
                .count(),
            lookalike: if known.is_some() {
                String::new()
            } else {
                trust
                    .lookalike(&c.fp)
                    .map(|p| p.name.clone())
                    .unwrap_or_default()
            },
            publisher: c.fp.clone(),
            sha: m.host.sha256.clone(),
            title: m.title.clone(),
            version: m.version,
            created: m.created.clone(),
            label: m.engine.label.clone(),
            engine_base: m.engine.base.clone(),
            engine_series: m.engine.series.clone(),
            chain: m.chain.clone(),
            platform: m.platform.clone(),
            size: m.host.size,
        })
    }

    /// Vérifie le pack en entier, passe la passerelle (sur la dylib comprise), exige un éditeur **de confiance**, signe, puis seulement écrit.
    ///
    /// Rien n'est écrit hors de `staging/` avant que tout ait réussi; l'emplacement apparaît d'un `rename` et le pointeur
    /// `active` est écrit en dernier. Le moteur qu'il remplace reste dans l'historique (jamais supprimé ici). Un éditeur inconnu est
    /// refusé (`HostError::Untrusted`) sans rien écrire: la question est posée avant, avec [`Store::assess`].
    pub fn install(&self, r: &InstallRequest<'_>) -> Result<Installed, HostError> {
        self.ensure_idle(r.busy)?;
        // 1. everything is checked on bytes in memory, before anything is written
        let Checked {
            verified,
            image,
            compat,
            fp,
        } = self.check(r.pack, r.app)?;
        let pack::VerifiedHostPack {
            publisher,
            manifest: m,
            host,
        } = verified;
        if !r.trust.trusts(&fp) {
            return Err(HostError::Untrusted(format!(
                "éditeur inconnu ({}) : il faut d'abord lui faire confiance (« Faire confiance à cet éditeur ? »). Rien n'a été écrit.",
                fingerprint_short(&fp)
            )));
        }
        let sha = m.host.sha256.clone();

        let g = lock();
        self.ensure_idle(r.busy)?;
        let (mut st, state_clean) = self.load_checked();
        self.refuse_known(&st, &sha)?;
        self.sweep_orphans(&g, &st, state_clean);

        // 2. stage, sign, verify the signed copy
        fs::create_dir_all(&self.root).map_err(|e| io("création de Documents/engine", e))?;
        let stage = self
            .staging()
            .join(format!("{}.{}", short(&sha), std::process::id()));
        let _ = hc_core::path::remove_dir_all_under(&self.root, &stage);
        let cleanup = |p: &Path| {
            let _ = hc_core::path::remove_dir_all_under(&self.root, p);
            let _ = fs::remove_dir(self.staging());
        };
        if let Err(e) = write_atomic(&stage.join(HOST_FILE), &host) {
            cleanup(&stage);
            return Err(HostError::Io(e.to_string()));
        }
        // Release the unsigned dylib buffer (~200 MiB) before signing and reading back the signed copy.
        drop(host);
        let mode = match r.signer.sign(&stage, HOST_FILE) {
            Ok(m) => m,
            Err(msg) => {
                cleanup(&stage);
                return Err(HostError::Signer(msg));
            }
        };
        let signed = match fs::read(stage.join(HOST_FILE)) {
            Ok(b) => b,
            Err(e) => {
                cleanup(&stage);
                return Err(io("relecture de la dylib signée", e));
            }
        };
        match macho::inspect(&signed) {
            Ok(img)
                if img.chain == image.chain
                    && m.abi.symbols.iter().all(|s| img.exports.contains(s)) => {}
            Ok(_) => {
                cleanup(&stage);
                return Err(HostError::Refused("la dylib signée n'exporte plus ce que le pack annonçait : signature abandonnée".into()));
            }
            Err(e) => {
                cleanup(&stage);
                return Err(HostError::Image(format!("après signature : {e}")));
            }
        }
        let signed_size = signed.len() as u64;
        let signed_sha = hex_lower(&sha256(&signed));
        drop(signed);
        let publisher_key = hex_lower(&publisher);
        let slot_json = serde_json::json!({
            "manifest": serde_json::from_slice::<serde_json::Value>(&m.to_json()?).unwrap_or_default(),
            "signed_sha256": signed_sha,
            "sign_mode": mode,
            "installed_at": r.now,
            "publisher": fp,
            "publisher_key": publisher_key,
        });
        if let Err(e) = write_atomic(
            &stage.join("slot.json"),
            serde_json::to_string_pretty(&slot_json)
                .unwrap_or_default()
                .as_bytes(),
        ) {
            cleanup(&stage);
            return Err(HostError::Io(e.to_string()));
        }
        // 3. the slot appears
        let dest = self.slot_dir(&sha);
        self.remove_slot(&sha); // a leftover of a crashed install: it has no entry
        if let Err(e) = fs::create_dir_all(dest.parent().unwrap_or(&self.root))
            .and_then(|_| fs::rename(&stage, &dest))
        {
            cleanup(&stage);
            return Err(io("mise en place de l'emplacement", e));
        }
        let _ = fs::remove_dir(self.staging());

        // 4. history, then the pointer last
        let previous = self.active();
        st.entries.insert(
            0,
            Entry {
                sha: sha.clone(),
                title: m.title.clone(),
                version: m.version,
                created: m.created.clone(),
                engine_base: m.engine.base.clone(),
                engine_series: m.engine.series.clone(),
                engine_label: m.engine.label.clone(),
                compat,
                installed_at: r.now,
                size: signed_size,
                signed_sha256: signed_sha,
                sign_mode: mode.clone(),
                publisher: fp.clone(),
                publisher_key,
                status: Status::Pending,
                status_reason: String::new(),
                pinned: false,
                abnormal: 0,
                confirmed_at: 0,
            },
        );
        st.event(
            r.now,
            format!(
                "moteur {} installé (« {} », chaîne {}, éditeur {} « {} »), signé : {mode}{}",
                short(&sha),
                m.title,
                m.chain,
                fingerprint_short(&fp),
                r.trust.find(&fp).map(|p| p.name.as_str()).unwrap_or("?"),
                if r.activate {
                    format!(
                        " ; actif à la place de {}",
                        if previous == BUNDLED {
                            "l'intégré"
                        } else {
                            short(&previous)
                        }
                    )
                } else {
                    String::new()
                }
            ),
        );
        self.save(&st)?;
        if r.activate {
            self.set_active(&sha)?;
        }
        Ok(Installed {
            sha,
            title: m.title,
            activated: r.activate,
            sign_mode: mode,
        })
    }

    // ---- switching ----------------------------------------------------------------------------------------------------------------

    /// Passe sur `id` (un sha ou `bundled`): une version plus ancienne comme une plus récente. Refusé tant qu'un build ou une partie
    /// tourne, et refusé pour une version dont la chaîne, l'ABI, la plateforme, les bornes de build ou les symboles ne
    /// conviennent plus à cette app (ou dont le fichier a disparu): la raison est dite.
    pub fn activate(
        &self,
        id: &str,
        app: &AppContract,
        trust: &TrustList,
        now: u64,
        busy: Option<&str>,
    ) -> Result<String, HostError> {
        ensure_known_id(id)?;
        self.ensure_idle(busy)?;
        let _g = lock();
        self.ensure_idle(busy)?;
        let mut st = self.load();
        let current = self.active();
        if id == current {
            return Err(HostError::Refused(
                "ce moteur est déjà le moteur actif".into(),
            ));
        }
        if id == BUNDLED {
            self.set_active(BUNDLED)?;
            st.event(
                now,
                format!(
                    "retour au moteur intégré (choix de l'utilisateur), à la place de {}",
                    short(&current)
                ),
            );
            self.save(&st)?;
            return Ok("moteur intégré".into());
        }
        let i = st.find(id).ok_or_else(|| {
            HostError::Refused(format!("aucun moteur {} dans l'historique", short(id)))
        })?;
        let e = st.entries[i].clone();
        if let Some(why) = distrust_reason(&e, trust) {
            return Err(HostError::Untrusted(why));
        }
        e.compat.check_app(app).map_err(HostError::Gate)?;
        self.slot_present(&e).map_err(HostError::Refused)?;
        if e.status == Status::RolledBack {
            // the user overrules the automatic decision: it gets a fresh trial (pending again, counter at zero)
            let en = &mut st.entries[i];
            en.status = Status::Pending;
            en.status_reason.clear();
            en.abnormal = 0;
        }
        st.event(
            now,
            format!(
                "moteur {} activé (choix de l'utilisateur), à la place de {}",
                short(id),
                if current == BUNDLED {
                    "l'intégré"
                } else {
                    short(&current)
                }
            ),
        );
        // the pointer last, as in `install`: an engine is never active on a history that does not say so (a trial nobody counts is never rolled back)
        self.save(&st)?;
        self.set_active(id)?;
        Ok(e.title)
    }

    pub fn pin(&self, id: &str, on: bool, now: u64) -> Result<(), HostError> {
        ensure_known_id(id)?;
        let _g = lock();
        let mut st = self.load();
        let i = st.find(id).ok_or_else(|| {
            HostError::Refused(
                "seul un moteur installé peut être épinglé (l'intégré ne part jamais)".into(),
            )
        })?;
        if st.entries[i].pinned != on {
            st.entries[i].pinned = on;
            st.event(
                now,
                format!(
                    "moteur {} {}",
                    short(id),
                    if on {
                        "épinglé : jamais supprimé automatiquement"
                    } else {
                        "désépinglé"
                    }
                ),
            );
            self.save(&st)?;
        }
        Ok(())
    }

    /// Supprime un moteur gardé. Refusé pour l'actif; l'intégré n'est pas un emplacement.
    pub fn delete(&self, id: &str, now: u64, busy: Option<&str>) -> Result<u64, HostError> {
        ensure_known_id(id)?;
        self.ensure_idle(busy)?;
        let _g = lock();
        let mut st = self.load();
        if id == BUNDLED {
            return Err(HostError::Refused(
                "le moteur intégré ne se supprime pas : c'est le repli permanent".into(),
            ));
        }
        if id == self.active() {
            return Err(HostError::Refused(
                "le moteur actif ne se supprime pas : passe d'abord sur un autre".into(),
            ));
        }
        let i = st.find(id).ok_or_else(|| {
            HostError::Refused(format!("aucun moteur {} dans l'historique", short(id)))
        })?;
        let freed = st.entries[i].size;
        let e = st.entries.remove(i);
        self.remove_slot(&e.sha);
        st.event(
            now,
            format!(
                "moteur {} supprimé ({} Mo libérés)",
                short(&e.sha),
                freed / 1_000_000
            ),
        );
        self.save(&st)?;
        Ok(freed)
    }

    /// N, le nombre de moteurs OTA gardés (1 à 10, 3 par défaut). L'excédent n'est pas retiré tout de suite : la plus ancienne part après la confirmation d'une nouvelle.
    pub fn set_max_kept(&self, n: u32, now: u64) -> Result<u32, HostError> {
        let _g = lock();
        let mut st = self.load();
        let n = n.clamp(1, MAX_KEPT);
        st.max_kept = n;
        st.event(
            now,
            format!(
                "historique : {n} moteur{} gardé{}",
                if n > 1 { "s" } else { "" },
                if n > 1 { "s" } else { "" }
            ),
        );
        self.save(&st)?;
        Ok(n)
    }

    /// Retire les plus anciens au-delà de N: jamais l'actif, un épinglé, ni un moteur encore à l'essai.
    /// Les moteurs écartés (`rolled_back`) partent d'abord, avant tout moteur confirmé plus ancien.
    fn prune(&self, st: &mut State, active: &str, now: u64) {
        while st.entries.len() > st.max_kept as usize {
            let Some(i) = st
                .entries
                .iter()
                .rposition(|e| e.sha != active && !e.pinned && e.status == Status::RolledBack)
                .or_else(|| {
                    st.entries
                        .iter()
                        .rposition(|e| e.sha != active && !e.pinned && e.status != Status::Pending)
                })
            else {
                break;
            };
            let e = st.entries.remove(i);
            self.remove_slot(&e.sha);
            st.event(
                now,
                format!(
                    "moteur {} retiré de l'historique (au-delà de {} gardés)",
                    short(&e.sha),
                    st.max_kept
                ),
            );
        }
    }

    // ---- the launch: resolve and reconcile ---------------------------------------------------------------------------------------

    /// Le moteur que ce build ou cette partie doit utiliser. Revérifie tout ce qui peut avoir changé depuis l'installation: la
    /// confiance en l'éditeur (la liste a pu changer), compatibilité avec l'app (une mise à jour de l'app a pu changer la chaîne), présence du fichier et empreinte. Au
    /// moindre doute le moteur actif est abandonné pour le dernier `confirmed` compatible, sinon l'intégré, et l'événement est
    /// inscrit dans l'historique (`last_rollback`).
    pub fn resolve(&self, app: &AppContract, trust: &TrustList, now: u64) -> Resolved {
        let _g = lock();
        let active = self.active();
        if active == BUNDLED {
            self.decide(
                now,
                "engine",
                &[("use", "bundled"), ("why", "no OTA engine is active")],
            );
            return Resolved {
                path: None,
                sha: None,
                label: "moteur intégré".into(),
                fell_back: None,
            };
        }
        let mut st = self.load();
        let verdict: Result<(), (&'static str, String)> = match st.find(&active) {
            None => Err((
                "corrupt",
                "le pointeur du moteur actif ne correspond à aucune entrée de l'historique".into(),
            )),
            Some(i) => {
                let e = &st.entries[i];
                if let Some(why) = distrust_reason(e, trust) {
                    Err(("untrusted", why))
                } else if let Err(g) = e.compat.check_app(app) {
                    Err(("incompatible", g.to_string()))
                } else if let Err(m) = self.slot_verified(e) {
                    Err(("corrupt", m))
                } else {
                    Ok(())
                }
            }
        };
        match verdict {
            Ok(()) => {
                let e = &st.entries[st.find(&active).unwrap_or(0)];
                self.decide(
                    now,
                    "engine",
                    &[
                        ("use", "active"),
                        ("engine", short(&e.sha)),
                        ("label", e.engine_label.as_str()),
                    ],
                );
                Resolved {
                    path: Some(self.host_path(&e.sha)),
                    sha: Some(e.sha.clone()),
                    label: format!("{} ({})", e.engine_label, short(&e.sha)),
                    fell_back: None,
                }
            }
            Err((kind, reason)) => {
                // an untrusted publisher is no fault of the host: it stays as it was and can be activated again once trusted again
                let rb = self.fall_back(
                    &mut st,
                    &active,
                    kind,
                    &reason,
                    app,
                    trust,
                    now,
                    kind == "corrupt",
                );
                let _ = self.save(&st);
                // Use the verified target actually selected by fall_back (or bundled if set_active failed), never re-read a stale active pointer to the rejected host.
                let chosen = rb.to.clone();
                let to = if rb.to == BUNDLED {
                    "bundled".to_string()
                } else {
                    short(&rb.to).to_string()
                };
                self.decide(
                    now,
                    "engine",
                    &[
                        ("use", "fallen back"),
                        ("from", short(&rb.from)),
                        ("to", to.as_str()),
                        ("kind", rb.kind.as_str()),
                        ("why", rb.reason.as_str()),
                    ],
                );
                match st.find(&chosen).map(|i| st.entries[i].clone()) {
                    Some(e) if chosen != BUNDLED && chosen != active => Resolved {
                        path: Some(self.host_path(&e.sha)),
                        sha: Some(e.sha.clone()),
                        label: format!("{} ({})", e.engine_label, short(&e.sha)),
                        fell_back: Some(rb),
                    },
                    _ => Resolved {
                        path: None,
                        sha: None,
                        label: "moteur intégré".into(),
                        fell_back: Some(rb),
                    },
                }
            }
        }
    }

    /// Abandonne `from`: marque l'entrée, choisit le dernier `confirmed` compatible et d'un éditeur de confiance (sinon l'intégré), écrit le pointeur et l'historique.
    #[allow(clippy::too_many_arguments)]
    fn fall_back(
        &self,
        st: &mut State,
        from: &str,
        kind: &str,
        reason: &str,
        app: &AppContract,
        trust: &TrustList,
        now: u64,
        mark: bool,
    ) -> Rollback {
        if let Some(i) = st.find(from)
            && mark
        {
            st.entries[i].status = Status::RolledBack;
            st.entries[i].status_reason = reason.to_string();
        }
        let mut target = st
            .entries
            .iter()
            .find(|e| {
                e.sha != from
                    && e.status == Status::Confirmed
                    && distrust_reason(e, trust).is_none()
                    && e.compat.check_app(app).is_ok()
                    && self.slot_verified(e).is_ok()
            })
            .map(|e| e.sha.clone())
            .unwrap_or_else(|| BUNDLED.to_string());
        if let Err(err) = self.set_active(&target) {
            st.event(
                now,
                format!(
                    "impossible d'écrire le pointeur actif ({err}) : repli en mémoire vers le moteur intégré"
                ),
            );
            target = BUNDLED.to_string();
        }
        let rb = Rollback {
            at: now,
            from: from.to_string(),
            to: target.clone(),
            kind: kind.to_string(),
            reason: reason.to_string(),
        };
        st.last_rollback = Some(rb.clone());
        st.event(
            now,
            format!(
                "retour arrière automatique : {} → {} ({reason})",
                short(from),
                if target == BUNDLED {
                    "moteur intégré".to_string()
                } else {
                    format!("moteur confirmé {}", short(&target))
                }
            ),
        );
        rb
    }

    /// Juge le démarrage que le **lancement précédent** a fait (voir le tableau du module). `prev_code` est le verdict de
    /// `ibuilder_classify_previous_run_exit` (0..=5) ou -1 quand il n'y en a pas. Consomme `boot.marker` (gardé en `.last`).
    pub fn reconcile(
        &self,
        prev_code: i32,
        app: &AppContract,
        trust: &TrustList,
        now: u64,
    ) -> Reconciled {
        let g = lock();
        let (mut st, state_clean) = self.load_checked();
        self.sweep_orphans(&g, &st, state_clean);
        let marker = self.root.join(MARKER_FILE);
        let Ok(text) = fs::read_to_string(&marker) else {
            return Reconciled::default();
        };
        let _ = fs::rename(&marker, self.root.join(MARKER_LAST));
        let get = |k: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('=')))
                .map(|s| s.trim().to_string())
        };
        let host = get("host").unwrap_or_default();
        #[derive(PartialEq)]
        enum Outcome {
            Clean,
            Abnormal(u32),
            Inconclusive,
        }
        let outcome = match get("ended").as_deref() {
            Some("returned") => Outcome::Clean,
            // le point d'entrée est revenu avec une erreur : ce n'est pas une partie terminée normalement, un moteur `pending` n'est pas confirmé
            Some("returned-error") => Outcome::Abnormal(1),
            Some("dlopen-failed") | Some("no-entry-point") => Outcome::Abnormal(2),
            _ => match prev_code {
                0 | 1 | 5 => Outcome::Clean,
                3 | 4 => Outcome::Abnormal(1),
                _ => Outcome::Inconclusive,
            },
        };
        if host == BUNDLED || host.is_empty() || outcome == Outcome::Inconclusive {
            return Reconciled {
                note: "démarrage précédent non concluant ou avec le moteur intégré : rien à juger"
                    .into(),
                ..Default::default()
            };
        }
        let Some(i) = st.find(&host) else {
            return Reconciled {
                note: format!(
                    "le moteur {} du démarrage précédent n'est plus dans l'historique",
                    short(&host)
                ),
                ..Default::default()
            };
        };
        let mut out = Reconciled::default();
        match outcome {
            Outcome::Clean => {
                st.entries[i].abnormal = 0;
                if st.entries[i].status == Status::Pending {
                    st.entries[i].status = Status::Confirmed;
                    st.entries[i].confirmed_at = now;
                    st.event(
                        now,
                        format!(
                            "moteur {} confirmé : une partie s'est terminée normalement",
                            short(&host)
                        ),
                    );
                    out.confirmed = Some(host.clone());
                    let active = self.active();
                    self.prune(&mut st, &active, now);
                }
            }
            Outcome::Abnormal(w) => {
                st.entries[i].abnormal += w;
                let n = st.entries[i].abnormal;
                st.event(
                    now,
                    format!(
                        "moteur {} : fin anormale ({n} d'affilée, verdict {prev_code})",
                        short(&host)
                    ),
                );
                if st.entries[i].status == Status::Pending && n >= 2 && self.active() == host {
                    let reason = if w >= 2 {
                        "le moteur n'a pas pu démarrer (chargement ou point d'entrée refusé)"
                            .to_string()
                    } else {
                        format!(
                            "{n} fins anormales d'affilée sans qu'aucune partie ne se termine normalement (verdict {prev_code})"
                        )
                    };
                    let rb =
                        self.fall_back(&mut st, &host, "crash", &reason, app, trust, now, true);
                    out.rollback = Some(rb);
                }
            }
            Outcome::Inconclusive => {}
        }
        let _ = self.save(&st);
        let host_short = short(&host);
        let rollback = out
            .rollback
            .as_ref()
            .map(|r| r.kind.clone())
            .unwrap_or_default();
        self.decide(
            now,
            "engine",
            &[
                ("run", "reconciled"),
                ("engine", host_short),
                (
                    "outcome",
                    if out.confirmed.is_some() {
                        "confirmed"
                    } else if out.rollback.is_some() {
                        "rolled back"
                    } else {
                        "kept"
                    },
                ),
                ("why", rollback.as_str()),
                ("note", out.note.as_str()),
            ],
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::gate::{AppContract, Platform};

    struct Dir(std::path::PathBuf);
    impl Dir {
        fn new(tag: &str) -> Dir {
            let p = std::env::temp_dir().join(format!("hc-ota-slots-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Dir(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn app() -> AppContract {
        AppContract::new("0123456789ab", 2026_0101_0000, Platform::Ios)
    }

    /// The id comes straight from `ibuilder_host_activate` / `_pin` / `_delete`: a string that is
    /// not a slot name must be refused, never sliced (`&id[..8]` used to panic on `aaaaaaaé`).
    #[test]
    fn an_identifier_that_is_not_a_slot_name_is_refused_not_sliced() {
        let d = Dir::new("id");
        let s = Store::new(&d.0);
        let t = TrustList::empty();
        for id in ["aaaaaaaé", "é", "", "pas-un-sha", "0123456789AB"] {
            assert!(
                matches!(
                    s.activate(id, &app(), &t, 0, None),
                    Err(HostError::Refused(_))
                ),
                "activate {id:?}"
            );
            assert!(
                matches!(s.pin(id, true, 0), Err(HostError::Refused(_))),
                "pin {id:?}"
            );
            assert!(
                matches!(s.delete(id, 0, None), Err(HostError::Refused(_))),
                "delete {id:?}"
            );
        }
    }

    /// `state.json` lives in `Documents`: an entry whose `sha` is not a SHA-256 would name a path
    /// outside `engine/hosts` (`delete` would `remove_dir_all` it), and an entry whose `publisher`
    /// is not a fingerprint used to panic every screen that showed it.
    #[test]
    fn a_history_file_from_elsewhere_cannot_break_the_engine_screen() {
        let d = Dir::new("state");
        let engine = d.0.join("engine");
        fs::create_dir_all(&engine).unwrap();
        let good = "a".repeat(64);
        let state = format!(
            r#"{{"format":"ibhosts/1","max_kept":3,"entries":[
              {{"sha":"{good}","title":"t","version":1,"publisher":"aaaaaaaééééééé","status":"confirmed"}},
              {{"sha":"../../../../etc","title":"escape","version":1,"publisher":"ed25519:{good}"}}
            ],"last_rollback":null,"events":[]}}"#
        );
        fs::write(engine.join("state.json"), state).unwrap();
        let v = Store::new(&d.0).view(&app(), &TrustList::empty());
        assert_eq!(
            v.entries.len(),
            2,
            "the bundled host plus the entry whose sha is a sha256"
        );
        let e = &v.entries[0];
        assert_eq!(e.id, good);
        assert!(!e.usable);
        assert!(
            e.disabled_reason
                .as_deref()
                .unwrap_or("")
                .contains("éditeur"),
            "{:?}",
            e.disabled_reason
        );
    }

    fn seed_slot(store: &Store, sha: &str, bytes: &[u8], publisher: &str, status: Status) -> Entry {
        let dir = store.slot_dir(sha);
        fs::create_dir_all(&dir).unwrap();
        let path = store.host_path(sha);
        fs::write(&path, bytes).unwrap();
        let signed_sha256 = hex_lower(&sha256(bytes));
        let mut symbols: Vec<String> = crate::host::gate::REQUIRED_COMMON
            .iter()
            .chain(crate::host::gate::REQUIRED_IOS_ONLY.iter())
            .map(|s| (*s).to_string())
            .collect();
        symbols.sort();
        Entry {
            sha: sha.to_string(),
            signed_sha256,
            size: bytes.len() as u64,
            title: format!("host-{sha}"),
            version: 1,
            created: "2026-01-01".into(),
            installed_at: 1,
            publisher: publisher.to_string(),
            engine_label: format!("Engine {}", short(sha)),
            engine_base: "base".into(),
            engine_series: "series".into(),
            compat: Compat {
                chain: "0123456789ab".into(),
                app_abi: 1,
                hyper_abi: 1,
                min_build: 0,
                max_build: 0,
                platform: "ios".into(),
                symbols,
            },
            status,
            ..Entry::default()
        }
    }

    #[test]
    fn resolve_fallback_verifies_sha256_and_skips_tampered_confirmed_slot() {
        let d = Dir::new("fallback-sha");
        let s = Store::new(&d.0);
        let pub_hex = "11".repeat(32);
        let mut trust = TrustList::empty();
        let p = trust.add("Test", &pub_hex, 1).unwrap();
        let fp = p.fingerprint;

        let bad_active = "a".repeat(64);
        let tampered_confirmed = "b".repeat(64);
        let good_confirmed = "c".repeat(64);

        let e_active = seed_slot(
            &s,
            &bad_active,
            b"ACTIVE_ORIG_BYTES",
            &fp,
            Status::Confirmed,
        );
        let e_tampered = seed_slot(
            &s,
            &tampered_confirmed,
            b"CONFIRMED_1_BYTES",
            &fp,
            Status::Confirmed,
        );
        let e_good = seed_slot(
            &s,
            &good_confirmed,
            b"CONFIRMED_2_BYTES",
            &fp,
            Status::Confirmed,
        );

        let st = State {
            entries: vec![e_active, e_tampered, e_good],
            ..State::default()
        };
        s.save(&st).unwrap();
        s.set_active(&bad_active).unwrap();

        // Corrupt both the active slot and the first confirmed fallback with SAME-SIZE bytes.
        fs::write(s.host_path(&bad_active), b"ACTIVE_EVIL_BYTES").unwrap();
        fs::write(s.host_path(&tampered_confirmed), b"CONFIRMED_X_BYTES").unwrap();

        let resolved = s.resolve(&app(), &trust, 100);
        assert_eq!(
            resolved.sha.as_deref(),
            Some(good_confirmed.as_str()),
            "fallback must skip tampered same-size confirmed slot and pick the SHA-256-verified one"
        );
        assert_eq!(
            resolved.fell_back.as_ref().map(|r| r.to.as_str()),
            Some(good_confirmed.as_str())
        );
    }

    /// G-1.13 : un démarrage dont le point d'entrée a rendu une erreur (`ended=returned-error`) ne confirme pas un moteur à l'essai, même avec le verdict d'une fin conçue ;
    /// deux d'affilée le font écarter. `ended=returned` reste une fin propre (les marqueurs déjà écrits se lisent comme avant).
    #[test]
    fn a_boot_that_returned_an_error_does_not_confirm_a_pending_host() {
        let d = Dir::new("returned-error");
        let s = Store::new(&d.0);
        let trust = TrustList::empty();
        let sha = "d".repeat(64);
        let e = seed_slot(&s, &sha, b"PENDING_HOST", "pub", Status::Pending);
        s.save(&State {
            entries: vec![e],
            ..State::default()
        })
        .unwrap();
        s.set_active(&sha).unwrap();
        let marker = |ended: &str| {
            fs::write(
                s.root().join(MARKER_FILE),
                format!("host={sha}\npid=1\nended={ended}\n"),
            )
            .unwrap()
        };
        marker("returned-error");
        let r = s.reconcile(0, &app(), &trust, 10);
        assert!(r.confirmed.is_none() && r.rollback.is_none(), "{r:?}");
        let st = s.load();
        let i = st.find(&sha).unwrap();
        assert_eq!(
            (st.entries[i].status, st.entries[i].abnormal),
            (Status::Pending, 1)
        );
        marker("returned-error");
        let r = s.reconcile(0, &app(), &trust, 20);
        assert!(r.rollback.is_some(), "two error returns in a row: {r:?}");
        // the value written before this fix still reads as a clean end
        let other = "e".repeat(64);
        let mut st = s.load();
        st.entries
            .push(seed_slot(&s, &other, b"OTHER_HOST", "pub", Status::Pending));
        s.save(&st).unwrap();
        fs::write(
            s.root().join(MARKER_FILE),
            format!("host={other}\npid=1\nended=returned\n"),
        )
        .unwrap();
        let r = s.reconcile(4, &app(), &trust, 30);
        assert_eq!(r.confirmed.as_deref(), Some(other.as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_never_returns_rejected_host_when_set_active_fails() {
        use std::os::unix::fs::PermissionsExt;
        let d = Dir::new("fallback-ro");
        let s = Store::new(&d.0);
        let pub_hex = "22".repeat(32);
        let mut trust = TrustList::empty();
        let p = trust.add("Test", &pub_hex, 1).unwrap();
        let fp = p.fingerprint;

        let bad_active = "d".repeat(64);
        let e_active = seed_slot(
            &s,
            &bad_active,
            b"ACTIVE_ORIG_BYTES",
            &fp,
            Status::Confirmed,
        );
        let st = State {
            entries: vec![e_active],
            ..State::default()
        };
        s.save(&st).unwrap();
        s.set_active(&bad_active).unwrap();
        // Corrupt the active host on disk so resolve() rejects it.
        fs::write(s.host_path(&bad_active), b"ACTIVE_EVIL_BYTES").unwrap();

        // Make engine/ read-only so set_active() fails to write the new pointer.
        let engine_dir = d.0.join("engine");
        fs::set_permissions(&engine_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let resolved = s.resolve(&app(), &trust, 200);
        fs::set_permissions(&engine_dir, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            resolved.path.is_none() && resolved.sha.is_none(),
            "when set_active fails, resolve must return bundled (None), never the rejected host: {resolved:?}"
        );
        assert_eq!(
            resolved.fell_back.as_ref().map(|r| r.to.as_str()),
            Some(BUNDLED)
        );
    }

    /// C-3.17: lowering `max_kept` must not prune existing confirmed slots immediately; the excess
    /// stays on disk until a new engine is confirmed via `reconcile`.
    #[test]
    fn set_max_kept_defers_pruning_until_next_confirmation() {
        let d = Dir::new("deferred-prune");
        let s = Store::new(&d.0);
        let trust = TrustList::empty();
        let a = "1".repeat(64);
        let b = "2".repeat(64);
        let c = "3".repeat(64);
        let st = State {
            max_kept: 3,
            entries: vec![
                seed_slot(&s, &c, b"HOST_C", "pub", Status::Confirmed),
                seed_slot(&s, &b, b"HOST_B", "pub", Status::Confirmed),
                seed_slot(&s, &a, b"HOST_A", "pub", Status::Confirmed),
            ],
            ..State::default()
        };
        s.save(&st).unwrap();
        s.set_active(&c).unwrap();

        // Lowering max_kept to 1 while all slots are confirmed must NOT delete A or B yet.
        assert_eq!(s.set_max_kept(1, 100).unwrap(), 1);
        let after = s.load();
        assert_eq!(after.max_kept, 1);
        assert_eq!(after.entries.len(), 3, "no immediate prune on set_max_kept");
        assert!(
            s.host_path(&a).is_file() && s.host_path(&b).is_file() && s.host_path(&c).is_file()
        );

        // Once a new pending slot D is installed and confirmed, pruning trims down to max_kept = 1.
        let new_sha = "4".repeat(64);
        let mut st = s.load();
        st.entries.insert(
            0,
            seed_slot(&s, &new_sha, b"HOST_D", "pub", Status::Pending),
        );
        s.save(&st).unwrap();
        s.set_active(&new_sha).unwrap();
        fs::write(
            s.root().join(MARKER_FILE),
            format!("host={new_sha}\npid=1\nended=returned\n"),
        )
        .unwrap();
        let rec = s.reconcile(0, &app(), &trust, 200);
        assert_eq!(rec.confirmed.as_deref(), Some(new_sha.as_str()));

        let final_st = s.load();
        assert_eq!(final_st.entries.len(), 1);
        assert_eq!(final_st.entries[0].sha, new_sha);
        assert!(!s.slot_dir(&a).exists() && !s.slot_dir(&b).exists() && !s.slot_dir(&c).exists());
        assert!(s.host_path(&new_sha).is_file());
    }

    /// C-5.26: `prune` must evict eligible `RolledBack` entries (oldest first) before evicting an
    /// older `Confirmed` engine, keep `RolledBack` entries while within `max_kept`, and still
    /// respect `pinned` on a `RolledBack` entry.
    #[test]
    fn prune_evicts_rolled_back_before_older_confirmed_and_respects_pin() {
        let d = Dir::new("prune-rolled-back");
        let s = Store::new(&d.0);
        let trust = TrustList::empty();
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let c = "c".repeat(64);

        // 1. Within max_kept = 2, a RolledBack entry is retained so status_reason / refuse_known keep working.
        let mut eb_keep = seed_slot(&s, &b, b"HOST_B", "pub", Status::RolledBack);
        eb_keep.status_reason = "2 fins anormales".into();
        let mut st_keep = State {
            max_kept: 2,
            entries: vec![
                seed_slot(&s, &c, b"HOST_C", "pub", Status::Confirmed),
                eb_keep,
            ],
            ..State::default()
        };
        s.prune(&mut st_keep, &c, 50);
        assert_eq!(st_keep.entries.len(), 2);
        assert_eq!(st_keep.entries[1].sha, b);
        assert_eq!(st_keep.entries[1].status_reason, "2 fins anormales");
        assert!(s.refuse_known(&st_keep, &b).is_err());

        // 2. [C(Pending, active), B(RolledBack), A(Confirmed)] with max_kept = 2:
        //    confirming C triggers prune, which must evict failed engine B instead of good engine A.
        let mut eb = seed_slot(&s, &b, b"HOST_B", "pub", Status::RolledBack);
        eb.status_reason = "2 fins anormales".into();
        let st = State {
            max_kept: 2,
            entries: vec![
                seed_slot(&s, &c, b"HOST_C", "pub", Status::Pending),
                eb,
                seed_slot(&s, &a, b"HOST_A", "pub", Status::Confirmed),
            ],
            ..State::default()
        };
        s.save(&st).unwrap();
        s.set_active(&c).unwrap();
        fs::write(
            s.root().join(MARKER_FILE),
            format!("host={c}\npid=1\nended=returned\n"),
        )
        .unwrap();
        let rec = s.reconcile(0, &app(), &trust, 100);
        assert_eq!(rec.confirmed.as_deref(), Some(c.as_str()));

        let after = s.load();
        let ids: Vec<&str> = after.entries.iter().map(|e| e.sha.as_str()).collect();
        assert_eq!(ids, vec![c.as_str(), a.as_str()]);
        assert!(!s.slot_dir(&b).exists(), "failed engine B must be pruned");
        assert!(s.host_path(&a).is_file(), "good engine A must survive");
        assert!(s.host_path(&c).is_file(), "active engine C must survive");

        // 3. Multiple RolledBack entries: oldest RolledBack is evicted first.
        let d_sha = "d".repeat(64);
        let b2 = seed_slot(&s, &b, b"HOST_B2", "pub", Status::RolledBack);
        let c_rb = seed_slot(&s, &c, b"HOST_C2", "pub", Status::RolledBack);
        let mut st_multi = State {
            max_kept: 3,
            entries: vec![
                seed_slot(&s, &d_sha, b"HOST_D", "pub", Status::Confirmed),
                c_rb,
                b2,
                seed_slot(&s, &a, b"HOST_A", "pub", Status::Confirmed),
            ],
            ..State::default()
        };
        s.prune(&mut st_multi, &d_sha, 150);
        let ids_multi: Vec<&str> = st_multi.entries.iter().map(|e| e.sha.as_str()).collect();
        assert_eq!(ids_multi, vec![d_sha.as_str(), c.as_str(), a.as_str()]);
        assert!(!s.slot_dir(&b).exists());
        assert!(s.host_path(&c).is_file() && s.host_path(&a).is_file());

        // 4. Pinned RolledBack entry is respected; prune falls back to older non-Pending A.
        let mut eb_pinned = seed_slot(&s, &b, b"HOST_B_PIN", "pub", Status::RolledBack);
        eb_pinned.pinned = true;
        let mut st_pin = State {
            max_kept: 2,
            entries: vec![
                seed_slot(&s, &c, b"HOST_C_ACT", "pub", Status::Confirmed),
                eb_pinned,
                seed_slot(&s, &a, b"HOST_A_OLD", "pub", Status::Confirmed),
            ],
            ..State::default()
        };
        s.prune(&mut st_pin, &c, 200);
        let ids_pin: Vec<&str> = st_pin.entries.iter().map(|e| e.sha.as_str()).collect();
        assert_eq!(ids_pin, vec![c.as_str(), b.as_str()]);
        assert!(
            !s.slot_dir(&a).exists(),
            "older unpinned Confirmed A is evicted when B is pinned"
        );
        assert!(s.host_path(&b).is_file() && s.host_path(&c).is_file());
    }

    fn synth_test_dylib(chain: &str, salt: u32) -> Vec<u8> {
        let uleb2 = |v: usize| -> [u8; 2] { [0x80 | (v & 0x7f) as u8, (v >> 7) as u8] };
        let syms = AppContract::new(chain, 0, Platform::Ios).required;
        let mut labels: Vec<Vec<u8>> = syms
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
        for _ in &labels {
            trie.extend_from_slice(&[2, 0, 0, 0]);
        }
        let cmds_len = 24 + 16;
        let trie_off = 32 + cmds_len;
        let mut b = Vec::new();
        for v in [0xfeed_facfu32, 0x0100_000c, 0, 6, 2, cmds_len as u32, 0, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for v in [0x32u32, 24, 2, 0x001a_0000, 0x001b_0200, 0] {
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
        b.extend_from_slice(&[0xAB; 256]);
        b
    }

    struct AppendSigner;
    impl HostSigner for AppendSigner {
        fn sign(&self, dir: &Path, exe: &str) -> Result<String, String> {
            let p = dir.join(exe);
            let mut b = fs::read(&p).map_err(|e| e.to_string())?;
            b.extend_from_slice(b"SIGNED!!");
            fs::write(&p, b).map_err(|e| e.to_string())?;
            Ok("test(append)".into())
        }
    }

    /// C-5.27: `reconcile` sweeps leftover `staging/`, orphaned `hosts/` slots, and stale `.tmp`
    /// files even when no `boot.marker` is present, while preserving active and known slots.
    #[test]
    fn reconcile_sweeps_orphans_without_boot_marker_and_spares_known_slots() {
        let d = Dir::new("sweep-reconcile");
        let s = Store::new(&d.0);
        let trust = TrustList::empty();

        let active_sha = "1".repeat(64);
        let known_sha = "2".repeat(64);
        let orphan_sha = "9".repeat(64);

        let st = State {
            entries: vec![
                seed_slot(&s, &active_sha, b"ACTIVE_HOST", "pub", Status::Confirmed),
                seed_slot(&s, &known_sha, b"KNOWN_HOST", "pub", Status::Confirmed),
            ],
            ..State::default()
        };
        s.save(&st).unwrap();
        s.set_active(&active_sha).unwrap();

        // Simulate a killed install + killed write_atomic with NO boot.marker.
        let orphan_stage = s.staging().join(format!("{}.99999", short(&orphan_sha)));
        fs::create_dir_all(&orphan_stage).unwrap();
        fs::write(orphan_stage.join(HOST_FILE), b"LEFTOVER_STAGED_DYLIB").unwrap();
        fs::write(s.staging().join("stray.bin"), b"stray").unwrap();

        let orphan_slot = s.slot_dir(&orphan_sha);
        fs::create_dir_all(&orphan_slot).unwrap();
        fs::write(orphan_slot.join(HOST_FILE), b"ORPHAN_HOST_DYLIB").unwrap();

        let tmp1 = s.root().join(".state.json.tmp.99999.0");
        let tmp2 = s.root().join("active.tmp-99999");
        fs::write(&tmp1, b"partial").unwrap();
        fs::write(&tmp2, b"partial").unwrap();

        assert!(!s.root().join(MARKER_FILE).exists());
        let rec = s.reconcile(-1, &app(), &trust, 100);
        assert_eq!(rec, Reconciled::default());

        assert!(
            !s.staging().exists(),
            "staging/ must be emptied and removed"
        );
        assert!(!orphan_slot.exists(), "orphaned hosts/ slot must be swept");
        assert!(
            !tmp1.exists() && !tmp2.exists(),
            "stale .tmp files must be swept"
        );
        assert!(
            s.host_path(&active_sha).is_file() && s.host_path(&known_sha).is_file(),
            "active and known hosts/ slots must stay intact"
        );
        assert!(s.root().join(STATE_FILE).is_file() && s.root().join(ACTIVE_FILE).is_file());

        // Fresh store (no state.json, active == bundled): killed very first install is also swept.
        let d_fresh = Dir::new("sweep-fresh");
        let s_fresh = Store::new(&d_fresh.0);
        let fresh_stage = s_fresh.staging().join("deadbeef.99999");
        fs::create_dir_all(&fresh_stage).unwrap();
        fs::write(fresh_stage.join(HOST_FILE), b"STAGED").unwrap();
        let fresh_orphan = s_fresh.slot_dir(&orphan_sha);
        fs::create_dir_all(&fresh_orphan).unwrap();
        fs::write(fresh_orphan.join(HOST_FILE), b"ORPHAN").unwrap();

        let rec = s_fresh.reconcile(-1, &app(), &trust, 100);
        assert_eq!(rec, Reconciled::default());
        assert!(!s_fresh.staging().exists());
        assert!(!fresh_orphan.exists());
    }

    /// C-5.27: `install` also sweeps leftover `staging/`, orphaned `hosts/` slots, and stale `.tmp`
    /// files under `lock()` before creating the new staging directory.
    #[test]
    fn install_sweeps_orphans_and_keeps_known_slots() {
        use crate::host::manifest::{
            AbiInfo, AppRange, EngineInfo, FORMAT, HostFile, HostManifest,
        };
        let d = Dir::new("sweep-install");
        let s = Store::new(&d.0);

        let seed = [0x42u8; 32];
        let pubkey = crate::public_key(&seed);
        let mut trust = TrustList::empty();
        let pub_rec = trust.add("Test", &hex_lower(&pubkey), 1).unwrap();

        let known_sha = "1".repeat(64);
        let orphan_sha = "8".repeat(64);
        let st = State {
            entries: vec![seed_slot(
                &s,
                &known_sha,
                b"KNOWN_HOST",
                &pub_rec.fingerprint,
                Status::Confirmed,
            )],
            ..State::default()
        };
        s.save(&st).unwrap();
        s.set_active(&known_sha).unwrap();

        // Seed leftovers from a killed install.
        let orphan_stage = s.staging().join("deadbeef.99999");
        fs::create_dir_all(&orphan_stage).unwrap();
        fs::write(orphan_stage.join(HOST_FILE), b"STAGED_LEFTOVER").unwrap();
        let orphan_slot = s.slot_dir(&orphan_sha);
        fs::create_dir_all(&orphan_slot).unwrap();
        fs::write(orphan_slot.join(HOST_FILE), b"ORPHAN_LEFTOVER").unwrap();
        let tmp_file = s.root().join(".state.json.tmp.99999.0");
        fs::write(&tmp_file, b"partial").unwrap();

        // Build a valid signed host pack and install it.
        let chain = "0123456789ab";
        let host_bytes = synth_test_dylib(chain, 7);
        let manifest = HostManifest {
            format: FORMAT.into(),
            title: "Sweep test host".into(),
            version: 1,
            created: "2026-01-01".into(),
            platform: "ios".into(),
            engine: EngineInfo {
                base: "base".into(),
                series: "series".into(),
                label: "r1".into(),
            },
            host: HostFile {
                file: HOST_FILE.into(),
                size: host_bytes.len() as u64,
                sha256: hex_lower(&sha256(&host_bytes)),
            },
            chain: chain.into(),
            abi: AbiInfo {
                app_abi: 1,
                hyper_abi: 1,
                symbols: AppContract::new(chain, 0, Platform::Ios).required,
            },
            app: AppRange {
                min_build: 0,
                max_build: 0,
            },
        };
        let pack_path = d.0.join("new.ibhost");
        pack::write_pack(&pack_path, &manifest, &host_bytes, &seed).unwrap();

        let installed = s
            .install(&InstallRequest {
                pack: &pack_path,
                trust: &trust,
                app: &app(),
                signer: &AppendSigner,
                now: 200,
                activate: true,
                busy: None,
            })
            .unwrap();

        assert!(!s.staging().exists(), "staging/ must be gone after install");
        assert!(
            !orphan_slot.exists(),
            "orphaned hosts/ slot must be swept on install"
        );
        assert!(
            !tmp_file.exists(),
            "stale .tmp file must be swept on install"
        );
        assert!(
            s.host_path(&known_sha).is_file(),
            "previously installed slot must remain intact"
        );
        assert!(
            s.host_path(&installed.sha).is_file(),
            "newly installed slot must be present"
        );
    }

    /// C-5.27 safety guard: when `state.json` is corrupt (or quarantined as `state.json.bad`, or
    /// missing while `active` points to a SHA), `hosts/` MUST NOT be swept.
    #[test]
    fn corrupt_state_never_sweeps_hosts_directory() {
        let d = Dir::new("sweep-corrupt-guard");
        let s = Store::new(&d.0);
        let trust = TrustList::empty();

        let active_sha = "a".repeat(64);
        let standby_sha = "b".repeat(64);
        let _ = seed_slot(&s, &active_sha, b"ACTIVE_HEALTHY", "pub", Status::Confirmed);
        let _ = seed_slot(
            &s,
            &standby_sha,
            b"STANDBY_HEALTHY",
            "pub",
            Status::Confirmed,
        );
        s.set_active(&active_sha).unwrap();

        // Write corrupt state.json plus leftover staging/ and .tmp file.
        fs::write(s.root().join(STATE_FILE), b"{broken").unwrap();
        let orphan_stage = s.staging().join("deadbeef.99999");
        fs::create_dir_all(&orphan_stage).unwrap();
        fs::write(orphan_stage.join(HOST_FILE), b"STAGED").unwrap();
        let tmp_file = s.root().join(".active.tmp.99999.0");
        fs::write(&tmp_file, b"partial").unwrap();

        // First reconcile: state.json renamed to state.json.bad; staging/.tmp swept; hosts/ SPARED!
        s.reconcile(-1, &app(), &trust, 100);
        assert!(s.root().join("state.json.bad").exists());
        assert!(!s.staging().exists());
        assert!(!tmp_file.exists());
        assert!(
            s.host_path(&active_sha).is_file(),
            "active engine must NOT be deleted on corrupt state.json"
        );
        assert!(
            s.host_path(&standby_sha).is_file(),
            "non-active healthy engine must NOT be deleted on corrupt state.json"
        );

        // Second reconcile after active falls back to bundled (state.json still missing, state.json.bad present):
        // hosts/ MUST STILL be spared!
        s.set_active(BUNDLED).unwrap();
        s.reconcile(-1, &app(), &trust, 200);
        assert!(s.host_path(&active_sha).is_file());
        assert!(s.host_path(&standby_sha).is_file());

        // Missing state.json with no state.json.bad, but active != bundled: hosts/ MUST STILL be spared!
        fs::remove_file(s.root().join("state.json.bad")).unwrap();
        s.set_active(&active_sha).unwrap();
        s.reconcile(-1, &app(), &trust, 300);
        assert!(s.host_path(&active_sha).is_file());
        assert!(s.host_path(&standby_sha).is_file());
    }
}

/// Amélioration 9 : la décision du moteur (intégré, actif, ou retour arrière) laisse une ligne dans
/// `Documents/gameapp.decisions.tsv`, borné — pour répondre après coup à « pourquoi ce moteur ? ».
#[cfg(test)]
mod decision_journal {
    use super::*;

    #[test]
    fn resolving_the_bundled_engine_leaves_a_journal_line_in_documents() {
        let docs = std::env::temp_dir().join(format!("hc-ota-decisions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&docs);
        fs::create_dir_all(docs.join("engine")).unwrap();
        let store = Store::new(&docs);
        let app = crate::host::gate::AppContract::new(
            "0123456789ab",
            2026_0101_0000,
            crate::host::gate::Platform::Ios,
        );
        let r = store.resolve(&app, &TrustList::empty(), 42);
        assert!(r.path.is_none(), "no OTA engine is active");
        let lines = hc_core::decisions::read(&docs);
        assert!(
            lines.iter().any(|l| l.kind == "engine"
                && l.fields.iter().any(|(k, v)| k == "use" && v == "bundled")),
            "the journal should name the bundled engine, got {lines:?}"
        );
        let _ = fs::remove_dir_all(&docs);
    }
}
