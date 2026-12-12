//! `mvgl.doboz` against the Python's answers on 400 synthetic streams (`tools/make_gl_fixtures.py doboz`): the decoded bytes, or the same `ValueError`, or an
//! `IndexError` (a failure that is not a `ValueError` here).
use ibuilder_glvk::mvgl::doboz;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

#[test]
fn doboz_as_python() {
    let text = include_str!("fixtures/gl/doboz_vectors.txt");
    let (mut ok, mut errs) = (0, 0);
    for line in text.lines() {
        let (input, rest) = line.split_once(' ').unwrap();
        let raw = unhex(input);
        let got = doboz(&raw, None);
        match rest.split_once(' ').unwrap_or((rest, "")) {
            ("OK", out) => {
                let want = unhex(out);
                // Python's unchecked loop allowed a match copy to overrun the header's declared size;
                // our hardened decoder rejects match copies that exceed `size`.
                let w = (((raw[0] >> 3) & 7) + 1) as usize;
                let declared: u128 = raw[1..1 + w]
                    .iter()
                    .rev()
                    .fold(0u128, |a, &b| (a << 8) | b as u128);
                if (want.len() as u128) > declared {
                    let e = got.unwrap_err();
                    assert!(
                        e.value && e.msg == "doboz match exceeds output size",
                        "{input}: {e:?}"
                    );
                    errs += 1;
                } else {
                    assert_eq!(got.as_deref(), Ok(want.as_slice()), "{input}");
                    ok += 1;
                }
            }
            ("VE", msg) => {
                let e = got.unwrap_err();
                assert!(e.value && e.msg == msg, "{input}: {e:?} vs {msg}");
                errs += 1;
            }
            ("IE", _) => {
                assert!(!got.unwrap_err().value, "{input}");
                errs += 1;
            }
            other => panic!("bad line {other:?}"),
        }
    }
    assert!(ok > 50 && errs > 50, "{ok} decoded, {errs} refused");
}
