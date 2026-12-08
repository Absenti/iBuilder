//! `keycheck <prod.keys>`: derives `titlekek_XX` and `key_area_key_application_XX` from the sources
//! and compares them with the values the file already carries.  A real file contains both, so the
//! derivation is checked against data, not against itself.
use hc_keys::Keys;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: keycheck <prod.keys>");
    let keys = Keys::parse(&std::fs::read_to_string(path).expect("prod.keys")).expect("parse");
    println!("{} clés lues", keys.len());

    let mut ok = 0;
    let mut bad = 0;
    let mut absent = 0;
    for g in 0u8..=0x1f {
        if let Some(stored) = keys.get(&format!("titlekek_{g:02x}")) {
            match (stored.as16(), keys.titlekek(g)) {
                (Some(stored), Ok(derived)) if stored == &derived => ok += 1,
                (Some(_), Ok(_)) => {
                    bad += 1;
                    println!("titlekek_{g:02x}: DÉRIVÉ ≠ STOCKÉ");
                }
                _ => absent += 1,
            }
        }
        if let Some(stored) = keys.get(&format!("key_area_key_application_{g:02x}")) {
            match (stored.as16(), keys.derive_key_area_key_application(g)) {
                (Some(stored), Ok(derived)) if stored == &derived => ok += 1,
                (Some(_), Ok(_)) => {
                    bad += 1;
                    println!("key_area_key_application_{g:02x}: DÉRIVÉ ≠ STOCKÉ");
                }
                _ => absent += 1,
            }
        }
    }
    println!("dérivations qui concordent : {ok}, discordantes : {bad}, non dérivables : {absent}");
    if bad > 0 {
        std::process::exit(1);
    }
}
