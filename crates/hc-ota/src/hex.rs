//! Hexadécimal, sans dépendance: les empreintes du manifeste sont en minuscules, les clés et
//! signatures en hexadécimal pour les lignes de commande.

/// `data` en hexadécimal minuscule.
pub fn hex_lower(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(data.len() * 2);
    for &b in data {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Décode exactement `N` octets hexadécimaux (casse indifférente). `None` sinon.
fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    let b = s.as_bytes();
    for i in 0..N {
        let hi = val(b[2 * i])?;
        let lo = val(b[2 * i + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

/// 32 octets hexadécimaux (clé publique, clé privée, SHA-256).
pub fn unhex32(s: &str) -> Option<[u8; 32]> {
    unhex::<32>(s)
}

/// 64 octets hexadécimaux (signature Ed25519).
pub fn unhex64(s: &str) -> Option<[u8; 64]> {
    unhex::<64>(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let key = [0x00u8, 0x0f, 0xa5, 0xff];
        let mut arr = [0u8; 32];
        arr[..4].copy_from_slice(&key);
        let s = hex_lower(&arr);
        assert_eq!(s.len(), 64);
        assert_eq!(unhex32(&s).unwrap(), arr);
        assert_eq!(unhex32(&s.to_uppercase()).unwrap(), arr);
        assert!(unhex32("zz").is_none());
        assert!(unhex32(&s[..62]).is_none());
    }
}
