//! Ed25519 (RFC 8032), pur Rust: `ed25519-dalek` fait le calcul, ce module est la seule porte
//! d'entrée du crate et fixe la politique de vérification.
//!
//! * **`verify_strict`**, pas `verify` : refuse les points d'ordre faible et une `S` non
//!   canonique (malléabilité), donc une signature valide pour un message ne l'est que d'une
//!   seule façon.
//! * un pack de profils ne fournit pas la clé qui le vérifie: l'appelant la donne (les éditeurs de confiance de l'utilisateur,
//!   `crate::trusted`). (Un pack moteur, lui, porte la clé de son éditeur: c'est à l'utilisateur de lui faire confiance, voir
//!   `host::trust`.)
//! * aucune clé privée n'est utilisée hors de [`sign`], appelée seulement par l'outil de
//!   production de packs.
//!
//! `ed25519-dalek` est en Rust pur (aucune dépendance C, aucun `unsafe` dans ce crate); les
//! vecteurs de la RFC 8032 §7.1 sont dans `tests/` et rejoués à chaque `cargo test`.

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};

use crate::error::{Error, Result};

/// La clé publique d'une graine de signature (RFC 8032, §5.1.5).
pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

/// Signe `message` avec la graine secrète de 32 octets. Réservé à l'outil `hc-ota-pack`.
pub fn sign(seed: &[u8; 32], message: &[u8]) -> [u8; 64] {
    SigningKey::from_bytes(seed).sign(message).to_bytes()
}

/// `pubkey` est-elle une clé publique Ed25519 utilisable (point valide, pas d'ordre faible)? Une clé qui ne l'est pas ne peut rien signer.
pub fn is_valid_public_key(pubkey: &[u8; 32]) -> bool {
    VerifyingKey::from_bytes(pubkey).is_ok_and(|k| !k.is_weak())
}

/// Vérifie `signature` sur `message` avec `pubkey`. Toute erreur est [`Error::Signature`].
pub fn verify(pubkey: &[u8; 32], message: &[u8], signature: &[u8; 64]) -> Result<()> {
    let key = VerifyingKey::from_bytes(pubkey)
        .map_err(|_| Error::sig("clé publique invalide (point d'ordre faible ou non canonique)"))?;
    let sig = Signature::from_bytes(signature);
    key.verify_strict(message, &sig)
        .map_err(|_| Error::sig("le manifeste ne correspond pas à la clé donnée"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 8032 §7.1, TEST 1: message vide.
    #[test]
    fn rfc8032_test1() {
        let sk =
            crate::hex::unhex32("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
                .unwrap();
        let pk =
            crate::hex::unhex32("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
                .unwrap();
        let want = crate::hex::unhex64(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        )
        .unwrap();
        assert_eq!(public_key(&sk), pk);
        assert_eq!(sign(&sk, b""), want);
        verify(&pk, b"", &want).unwrap();
        assert!(verify(&pk, b"x", &want).is_err());
    }

    /// RFC 8032 §7.1, TEST 2: un octet.
    #[test]
    fn rfc8032_test2() {
        let sk =
            crate::hex::unhex32("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
                .unwrap();
        let pk =
            crate::hex::unhex32("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c")
                .unwrap();
        let msg = [0x72u8];
        let want = crate::hex::unhex64(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        )
        .unwrap();
        assert_eq!(public_key(&sk), pk);
        assert_eq!(sign(&sk, &msg), want);
        verify(&pk, &msg, &want).unwrap();
    }

    /// RFC 8032 §7.1, TEST 3: deux octets.
    #[test]
    fn rfc8032_test3() {
        let sk =
            crate::hex::unhex32("c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7")
                .unwrap();
        let pk =
            crate::hex::unhex32("fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025")
                .unwrap();
        let msg = [0xafu8, 0x82];
        let want = crate::hex::unhex64(
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        )
        .unwrap();
        assert_eq!(public_key(&sk), pk);
        assert_eq!(sign(&sk, &msg), want);
        verify(&pk, &msg, &want).unwrap();
    }

    /// RFC 8032 §7.1, TEST SHA(abc): le message est le SHA-512 de « abc ».
    #[test]
    fn rfc8032_sha_abc() {
        let sk =
            crate::hex::unhex32("833fe62409237b9d62ec77587520911e9a759cec1d19755b7da901b96dca3d42")
                .unwrap();
        let pk =
            crate::hex::unhex32("ec172b93ad5e563bf4932c70e1245034c35467ef2efd4d64ebf819683467e2bf")
                .unwrap();
        let msg = crate::hex::unhex64(
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f",
        )
        .unwrap();
        let want = crate::hex::unhex64(
            "dc2a4459e7369633a52b1bf277839a00201009a3efbf3ecb69bea2186c26b589\
             09351fc9ac90b3ecfdfbc7c66431e0303dca179c138ac17ad9bef1177331a704",
        )
        .unwrap();
        assert_eq!(public_key(&sk), pk);
        assert_eq!(sign(&sk, &msg), want);
        verify(&pk, &msg, &want).unwrap();
    }
}
