//! La signature: un domaine de séparation fixe, puis les octets bruts du manifeste.
//!
//! Signer `domaine || manifeste` plutôt que le seul JSON évite qu'une signature produite pour
//! un autre usage (un `seed.ibseed`, un manifeste d'une autre version de format) soit valable
//! ici. Le domaine est **dans** les octets signés et vérifiés; il n'est pas stocké dans le pack,
//! donc changer le domaine invalide tous les packs existants — c'est voulu.

use crate::ed25519;
use crate::error::Result;

/// Le domaine signé, versionné avec la magie du format.
pub const SIG_DOMAIN: &[u8] = b"IBOTA001 manifest v1\n";

/// Signe le manifeste avec la graine de 32 octets. Réservé à `hc-ota-pack`.
pub fn sign_manifest(seed: &[u8; 32], manifest_bytes: &[u8]) -> [u8; 64] {
    ed25519::sign(seed, &payload(manifest_bytes))
}

/// Vérifie la signature détachée du manifeste.
pub fn verify_signature(pubkey: &[u8; 32], manifest_bytes: &[u8], sig: &[u8; 64]) -> Result<()> {
    ed25519::verify(pubkey, &payload(manifest_bytes), sig)
}

fn payload(manifest_bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(SIG_DOMAIN.len() + manifest_bytes.len());
    out.extend_from_slice(SIG_DOMAIN);
    out.extend_from_slice(manifest_bytes);
    out
}
