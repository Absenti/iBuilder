//! The C header and the Rust catalogue must agree, name for name and bit for bit.
//!
//! `contracts/hyper_abi.h` is what Swift and the C seams compile against; this test is the
//! gate that stops the two from drifting, the way `cbindgen --verify` would if the enum were
//! generated instead of hand-written.

use hc_flags::CATALOGUE;

const HEADER: &str = include_str!("../../../contracts/hyper_abi.h");

/// `NAME = 1u << N` (or `NAME = 0`) inside the `hyper_experimental_flags_t` enum.
fn header_bits() -> Vec<(String, u32)> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in HEADER.lines() {
        let line = line.trim();
        if line.starts_with("typedef enum : uint32_t") {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        if line.starts_with('}') {
            break;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if !name.starts_with("HYPER_EXP_") {
            continue;
        }
        let value = value
            .split("/*")
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches(',')
            .trim();
        let bit = match value.split("<<").nth(1) {
            Some(shift) => {
                let digits: String = shift
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                1u32 << digits.parse::<u32>().expect("a literal shift")
            }
            None => value.parse::<u32>().expect("a literal value"),
        };
        out.push((name.to_string(), bit));
    }
    out
}

#[test]
fn header_lists_every_flag_with_the_same_bit() {
    let header = header_bits();
    assert!(
        !header.is_empty(),
        "the enum did not parse out of the header"
    );
    assert_eq!(
        header.first().map(|(n, b)| (n.as_str(), *b)),
        Some(("HYPER_EXP_NONE", 0)),
        "the enum must open on HYPER_EXP_NONE = 0"
    );
    for (name, bit) in &header {
        if name == "HYPER_EXP_NONE" {
            assert_eq!(*bit, 0);
            continue;
        }
        let rust = CATALOGUE
            .iter()
            .find(|(_, n, _)| n == name)
            .unwrap_or_else(|| panic!("{name} is in contracts/hyper_abi.h but not in hc_flags"));
        assert_eq!(rust.0, *bit, "{name}: header and Rust disagree on the bit");
    }
    for (_, name, _) in CATALOGUE {
        assert!(
            header.iter().any(|(n, _)| n == name),
            "{name} is in hc_flags but not in contracts/hyper_abi.h"
        );
    }
}

#[test]
fn header_default_is_the_core() {
    assert!(
        HEADER.contains("#define HYPER_EXP_DEFAULT 0u"),
        "the guaranteed core must stay 0: every acceleration is opt-in"
    );
}
