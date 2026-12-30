//! Mise à jour du moteur hôte seul (`host-prebuilt.dylib`), sans nouvelle IPA, par un fichier `.ibhost` posé dans Fichiers. Le texte de
//! référence est `docs/HOST-OTA.md`.
//!
//! * [`pack`]: le conteneur `IBHOST02` (clé de l'éditeur + manifeste Ed25519 + dylib), vérifié en entier avant la moindre écriture;
//! * [`macho`]: ce que la dylib dit d'elle-même;
//! * [`gate`]: la passerelle de compatibilité (chaîne, ABI, symboles, bornes de build);
//! * [`surface`]: le contrat `contracts/host-surface.tsv` confronté aux exports d'un moteur précis;
//! * [`slots`]: les emplacements, le pointeur `active`, l'historique, le marqueur de démarrage et le retour arrière;
//! * [`trust`]: les éditeurs que **l'utilisateur** a choisis. Aucune clé n'est épinglée dans l'app; un éditeur inconnu n'installe rien
//!   ([`slots::Store::assess`] le dit sans rien écrire, et l'app pose la question).
//!
//! Aucun réseau, aucune horloge (les dates sont des entiers passés par l'appelant), `forbid(unsafe_code)`.

pub mod gate;
pub mod macho;
pub mod manifest;
pub mod pack;
pub mod slots;
pub mod surface;
pub mod trust;

pub use gate::{
    APP_ABI, AppContract, Compat, Gate, HYPER_ABI, Platform, REQUIRED_COMMON, REQUIRED_IOS_ONLY,
    check_pack,
};
pub use macho::{HostImage, first_chain_token, inspect};
pub use manifest::{HOST_FILE, HostManifest};
pub use pack::{VerifiedHostPack, verify_bytes, write_pack};
pub use slots::{
    Assessment, BUNDLED, Entry, Event, HostError, HostSigner, InstallRequest, Installed,
    Reconciled, Resolved, Rollback, Status, Store, View, ViewEntry, framework_id,
};
pub use trust::{
    Publisher, TrustList, fingerprint, fingerprint_groups, fingerprint_short, parse_fingerprint,
};
