//! # Mise à jour du moteur hôte seul, sans nouvelle IPA
//!
//! Le moteur (`host-prebuilt.dylib`) est embarqué dans l'app et n'est chargé que quand un build ou une partie commence. Ce module
//! permet de le **remplacer à distance** (ici: par un fichier `.ibhost` posé dans Fichiers, aucun réseau) à une condition posée par
//! construction: ce que l'app produit et lit ne change pas. Le texte de référence est `docs/HOST-OTA.md`.
//!
//! * [`pack`]: le conteneur `IBHOST02` (clé de l'éditeur + manifeste Ed25519 + dylib), vérifié en entier avant la moindre écriture;
//! * [`macho`]: ce que la dylib dit d'elle-même (plateforme, symboles exportés, chaîne de shaders);
//! * [`gate`]: la passerelle de compatibilité (chaîne, ABI, symboles, bornes de build) sur le manifeste **et** sur la dylib;
//! * [`surface`]: le contrat `contracts/host-surface.tsv` confronté aux exports d'un moteur précis (présent ou absent, pas « marche »);
//! * [`slots`]: les emplacements `Documents/engine/hosts/<sha>/`, le pointeur `active`, l'historique, les épingles, le marqueur
//!   de démarrage et la machine d'états du retour arrière.
//!
//! Aucun réseau, aucune horloge (les dates sont des entiers passés par l'appelant), `forbid(unsafe_code)`.
//!
//! ## Qui fait confiance à qui
//!
//! Aucune clé n'est épinglée dans l'app (elle est libre: chacun a sa clé et signe ce qu'il veut). Un pack porte la clé publique de son
//! éditeur, signée avec lui; [`trust`] est la liste des éditeurs que **l'utilisateur** a choisis (confiance à la première rencontre,
//! comme SSH), gardée par l'app dans le Keychain et passée à chaque appel. Un éditeur inconnu n'installe rien: [`slots::Store::assess`]
//! le dit sans rien écrire, l'app pose la question, et seule une réponse « oui » ajoute l'éditeur à la liste. La graine de développement
//! publique de `IBOTA001` ne vaut pas ici: autre domaine de signature, et aucune confiance par défaut.

pub mod delta;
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
