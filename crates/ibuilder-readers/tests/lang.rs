//! The language and its interpreter, with a host that has no real decoder: what a reader may say, what it may not, and what no reader and no file can do to the app.

use ibuilder_readers::{
    Codec, Host, Input, Limits, Reader, RunError, Scanned, Size, Unpacked, Why,
};

#[derive(Default)]
struct Book {
    found: Vec<String>,
    log: Vec<String>,
    /// the finds each `scan` was left
    left: Vec<u64>,
    stop_after: Option<std::cell::Cell<u32>>,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl Host for Book {
    /// `deflate` stands for a decoder here: each byte is given twice; `zstd` always refuses
    fn unpack(
        &mut self,
        codec: Codec,
        data: &[u8],
        max: usize,
        _how: Size,
    ) -> Result<Unpacked, String> {
        match codec {
            Codec::Deflate => {
                let out: Vec<u8> = data.iter().flat_map(|b| [*b, *b]).take(max).collect();
                Ok(Unpacked {
                    used: out.len().div_ceil(2),
                    data: out,
                })
            }
            _ => Err("not a frame".into()),
        }
    }
    fn aes(&mut self, d: &[u8], key: &[u8], iv: Option<&Vec<u8>>) -> Result<Vec<u8>, String> {
        if key.len() != 16 {
            return Err("a key of 16 bytes".into());
        }
        Ok(d.iter().map(|b| b ^ iv.map_or(1, |_| 2)).collect())
    }
    fn stage(&mut self, ctl: &[u8], code: &[u8]) -> u8 {
        (ctl.starts_with(b"C") && code.starts_with(b"K")) as u8 * 2
    }
    fn shader(&mut self, name: &str, pair: bool, ctl: &[u8], code: &[u8]) -> Result<(), String> {
        self.found
            .push(format!("shader {name} {pair} {} {}", hex(ctl), hex(code)));
        Ok(())
    }
    fn scan(&mut self, name: &str, data: &[u8], left: &Limits) -> Result<Scanned, Why> {
        self.left.push(left.found);
        self.found.push(format!("scan {name} {}", hex(data)));
        Ok(Scanned {
            shaders: data.len() as u64,
            work: 1,
            ..Scanned::default()
        })
    }
    fn log(&mut self, line: &str) {
        self.log.push(line.into());
    }
    fn stop(&self) -> bool {
        self.stop_after.as_ref().is_some_and(|n| {
            n.set(n.get().saturating_sub(1));
            n.get() == 0
        })
    }
}

fn reader(body: &str) -> Reader {
    let text = format!("ibr 1\nreader test 1 \"Test\"\nmatch magic 0 \"T\"\n{body}\n");
    Reader::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"))
}

fn small() -> Limits {
    Limits {
        work: 2_000_000,
        memory: 1 << 20,
        buffer: 1 << 19,
        unpacked: 1 << 21,
        found: 1000,
        depth: 256,
    }
}

fn run_on(body: &str, file: &[u8]) -> (Result<bool, RunError>, Book) {
    let r = reader(body);
    let mut b = Book::default();
    let out = r.run(&[&file], &mut b, &small(), (0, 1)).map(|d| d.mine);
    (out, b)
}

/// what `log` says
fn says(body: &str, file: &[u8]) -> Vec<String> {
    let (r, b) = run_on(body, file);
    assert_eq!(r, Ok(true), "{body}");
    b.log
}

fn fails(body: &str, file: &[u8]) -> String {
    let (r, _) = run_on(body, file);
    match r {
        Err(e) => e.to_string(),
        Ok(_) => panic!("no error: {body}"),
    }
}

#[test]
fn numbers_bytes_and_texts() {
    let f = b"T\x01\x02\x03\x04\xff\xff\xff\xff\xff\xff\xff\xffname\0ABCd";
    let one = |e: &str| says(&format!("log f\"{{{e}}}\""), f).remove(0);
    for (e, want) in [
        ("1 + 2 * 3 - 4", "3"),
        ("(1 + 2) * 3 % 5", "4"),
        ("7 / 2", "3"),
        ("1 << 4 | 3", "19"),
        ("0xff & 0x0f ^ 1", "14"),
        ("-5 + 2", "-3"),
        ("!0 + !7", "1"),
        ("1 < 2 && 2 >= 2 || 1 / 0", "1"),
        ("0 && 1 / 0", "0"),
        ("u8(file, 1)", "1"),
        ("file[1]", "1"),
        ("u16(file, 1)", "513"),
        ("u16be(file, 1)", "258"),
        ("u24(file, 1)", "197121"),
        ("u32(file, 1):#x", "0x4030201"),
        ("u32be(file, 1):010x", "0001020304"),
        ("i64(file, 5)", "-1"),
        ("i64(file, 5):x", "ffffffffffffffff"),
        ("i16be(file, 5)", "-1"),
        ("len(file)", "22"),
        ("len(file[1..+4])", "4"),
        ("zstr(file, 13)", "name"),
        ("lower(file[18..])", "abcd"),
        ("file[18..20] + \\\"x\\\"", "ABx"),
        ("file[1..5]:hex", "01020304"),
        ("find(file, file[13..17])", "13"),
        ("find(file, file[13..17], 14)", "-1"),
        ("starts(file, file[0..1])", "1"),
        ("ends(file, file[20..])", "1"),
        ("has(file, 20, 2)", "1"),
        ("has(file, 20, 3)", "0"),
        ("len(clip(file, 20, 100))", "2"),
        ("len(clip(file, 200, 100))", "0"),
        ("align(17, 16)", "32"),
        ("align(16, 16)", "16"),
        ("min(3, 4) + max(3, 4)", "7"),
        ("crc32(file[13..17])", "1579384326"),
        ("fnv1a(file[0..0])", "2166136261"),
        ("number(file[13..17])", "-1"),
        ("VS + CS", "7"),
        ("file[1..3] == file[1..3]", "1"),
        ("file[1..3] != file[2..4]", "1"),
        ("xor(file[1..5], file[1..3]):hex", "00000206"),
    ] {
        // a quote cannot stand inside the braces: those pieces go through a variable
        if e.contains("\\\"") {
            continue;
        }
        assert_eq!(one(e), want, "{e}");
    }
    assert_eq!(says("let a = file[18..20] + \"x\" log a", f), ["ABx"]);
    assert_eq!(
        says(
            "log f\"\\{{number(\"0\" + \"12\")}\\}\""
                .replace("\"0\" + \"12\"", "d")
                .as_str()
                .replace("log", "let d = \"012\" log")
                .as_str(),
            f
        ),
        ["{12}"]
    );
}

#[test]
fn statements() {
    let f = b"T0123456789";
    let body = r#"
        let sum = 0
        for i in 1..len(file) { if file[i] == 0x35 { continue } if i > 8 { break } sum = sum + file[i] - 0x30 }
        log f"{sum}"
        let n = 3
        while n > 0 { n = n - 1  if n == 1 { break } }
        log f"{n}"
        let o = buf(64)
        push(o, 0x41) append(o, "BC") copy(o, 2, 5) fill(o, 0x2e, 2) put16be(o, 0x4344) put32(o, 0x48474645)
        o[0] = 0x61
        log f"{len(o)} {o[1]} {u16(o, 1):x}"
        let d = done(o)
        log d
        log f"{len(o)}"
        try { need u8(file, 1000) == 0 } else { log "caught" }
        try { let x = unpack("zstd|deflate", file[1..3], 4) log f"{x} {used()}" }
        need fact(5) == 120, "fact"
        log twice(file[1..3])
        fn fact(n: int) -> int { if n < 2 { return 1 } return n * fact(n - 1) }
        fn twice(b: bytes) -> bytes { return b + b }
    "#;
    assert_eq!(
        says(body, f),
        // 0..7 without 5: 0+1+2+3+4+6+7
        [
            "23",
            "1",
            "16 66 4342",
            "aBCBCBCB..CDEFGH",
            "0",
            "caught",
            "0011 2",
            "0101"
        ]
    );
}

#[test]
fn what_is_found_goes_to_the_host() {
    let (r, b) = run_on(
        "shader \"Cc\", \"Kk\" as f\"#X@{1:#x}\" pair scan file[1..] as \"a\\nb\" need stage(\"C\", \"K\") == PS stop scan file as \"never\"",
        b"T12",
    );
    assert_eq!(r, Ok(true));
    assert_eq!(b.found, ["shader #X@0x1 true 4363 4b6b", "scan a?b 3132"]);
    assert_eq!(run_on("skip", b"T").0, Ok(false));
    assert_eq!(run_on("out() fn out() { skip }", b"T").0, Ok(false));
    assert_eq!(
        run_on("try { out() } else { fail \"x\" } fn out() { stop }", b"T").0,
        Ok(true)
    );
}

#[test]
fn a_shared_loop_gives_the_whole_loop_in_order() {
    let r = reader("let n = 23 for i in 3..n parallel { scan file as f\"{i}\" }");
    assert!(r.parallel());
    let run = |p, n| {
        let mut b = Book::default();
        r.run(&[&b"T".as_slice()], &mut b, &small(), (p, n))
            .unwrap();
        b.found
    };
    let whole = run(0, 1);
    assert_eq!(whole.len(), 20);
    for n in [2, 3, 7, 64] {
        assert_eq!((0..n).flat_map(|p| run(p, n)).collect::<Vec<_>>(), whole);
    }
}

#[test]
fn what_does_not_compile() {
    let e = |body: &str| {
        Reader::parse(&format!(
            "ibr 1\nreader test 1 \"Test\"\nmatch magic 0 \"T\"\n{body}"
        ))
        .unwrap_err()
        .to_string()
    };
    for (body, want) in [
        ("let a = 1\nlet a = 2", "ligne 5 : « a » existe déjà"),
        ("let len = 1", "mot du langage"),
        ("a = 1", "ni une instruction, ni une variable"),
        ("let a = b", "nom inconnu"),
        ("let a = 1 + file", "entre ces deux types"),
        ("need file", "un nombre est attendu"),
        ("scan 1 as \"x\"", "des octets sont attendus"),
        ("scan file", "« scan octets as nom »"),
        ("let a = 1 { }", "une instruction est attendue"),
        ("if 1 { let a = 1 } log f\"{a}\"", "nom inconnu"),
        ("break", "hors d'une boucle"),
        ("return", "hors d'une fonction"),
        ("fn f() -> int { log \"x\" }", "peut finir sans"),
        ("fn f() { } fn f() { }", "existe déjà"),
        ("let a = f(1)", "fonction inconnue"),
        ("let a = unpack(\"rar\", file, 1)", "décompresseur inconnu"),
        ("for i in 0..1 parallel { } log \"x\"", "rien ne suit"),
        (
            "scan file as \"a\" for i in 0..1 parallel { }",
            "ne vont que dans cette boucle",
        ),
        (
            "g() for i in 0..1 parallel { } fn g() { scan file as \"a\" }",
            "ne vont que dans",
        ),
        ("if 1 { for i in 0..1 parallel { } }", "une seule boucle"),
        ("if 1 {", "accolade"),
        ("log \"x", "guillemet"),
        ("log \"\\q\"", "échappement inconnu"),
        ("log f\"{1:q}\"", "format inconnu"),
        ("log f\"{file:x}\"", "« :hex » pour des octets"),
        ("let a = 99999999999999999999", "nombre refusé"),
        ("let a = 1 @ 2", "signe inconnu"),
        ("let o = buf(4) let b = o", "est un tampon"),
        ("push(file, 1)", "n'est pas un tampon"),
    ] {
        let got = e(body);
        assert!(got.contains(want), "{body:?}: {got}");
    }
    for (text, want) in [
        ("", "commence par"),
        ("ibr 2\n", "mise à jour de l'app"),
        ("ibr 1 reader Test 1 \"T\"", "nom de lecteur refusé"),
        ("ibr 1 reader t 0 \"T\"", "révision"),
        ("ibr 1 reader t 1 \"\"", "titre"),
        (
            "ibr 1 reader t 1 \"T\" log \"x\"",
            "il manque une ligne « match »",
        ),
        ("ibr 1 reader t 1 \"T\" match size >= 4", "ne suffit pas"),
        ("ibr 1 reader t 1 \"T\" match ext \"dat\"", "avec son point"),
        (
            "ibr 1 reader t 1 \"T\" match ext \".a\" beside b \"../x\"",
            "même dossier",
        ),
    ] {
        let got = Reader::parse(text).unwrap_err().to_string();
        assert!(got.contains(want), "{text:?}: {got}");
    }
    // deep nesting is refused, not recursed into
    let deep = format!("let a = {}1{}", "(".repeat(5000), ")".repeat(5000));
    assert!(e(&deep).contains("trop imbriquée"));
    let deep = format!("{}{}", "if 1 { ".repeat(5000), "}".repeat(5000));
    assert!(e(&deep).contains("blocs"));
    let deep = format!("if 1 {{}} {}", "else if 1 {} ".repeat(5000));
    assert!(e(&deep).contains("blocs"));
    let long = format!("let a = 1{}", " + 1".repeat(5000));
    assert!(e(&long).contains("trop longue"));
}

#[test]
fn a_run_stays_inside_its_file_and_its_budgets() {
    let f = b"T0123456789";
    for (body, want) in [
        (
            "let a = u32(file, 8)",
            "line 4: 4 byte(s) at 0x8 lie outside the 0xb there are",
        ),
        ("let a = u8(file, -1)", "lie outside"),
        ("let a = u8(file, 0x7fffffffffffffff)", "lie outside"),
        ("let a = file[4..3]", "lie outside"),
        ("let a = file[4..12]", "lie outside"),
        ("let a = file[4..+9]", "lie outside"),
        ("let a = file[4..+-1]", "no such length"),
        ("let a = file[0x7fffffffffffffff..+2]", "no such length"),
        ("let a = 0x7fffffffffffffff + 1", "overflows"),
        ("let a = 0x7fffffffffffffff * 2", "overflows"),
        ("let a = 1 << 63", "overflows"),
        ("let a = 1 << 64", "a shift by 64"),
        ("let a = 1 / (1 - 1)", "division by zero"),
        ("let a = 1 % (1 - 1)", "division by zero"),
        ("let a = align(1, 0)", "align"),
        ("let a = zstr(file, 2)", "has no end"),
        ("let a = zstr(file, 11)", "lies outside"),
        ("let a = find(file, \"\")", "find"),
        ("let a = find(file, \"x\", 12)", "find"),
        ("let a = unpack(\"zstd\", file, 4)", "zstd: not a frame"),
        (
            "let a = unpack(\"deflate\", file, 400)",
            "gives 22 bytes, not 400",
        ),
        ("let a = unpack(\"deflate\", file, -1)", "not a size"),
        ("let a = unpack(\"deflate\", file, 1 << 40)", "not a size"),
        ("let a = aes_ecb(file, \"short\")", "a key of 16 bytes"),
        ("let a = xor(file, \"\")", "an empty key"),
        ("let o = buf(4) fill(o, 0, 5)", "no room for 5"),
        ("let o = buf(4) push(o, 256)", "is not a byte"),
        ("let o = buf(4) put16(o, 65536)", "does not fit"),
        (
            "let o = buf(9) push(o, 1) copy(o, 2, 1)",
            "1 bytes from 2 back in a buffer of 1",
        ),
        ("let o = buf(9) push(o, 1) copy(o, 0, 1)", "from 0 back"),
        ("let o = buf(9) o[0] = 1", "lies outside the buffer"),
        ("let o = buf(9) let a = o[0]", "the buffer holds"),
        ("let o = buf(1 << 40)", "not a size"),
        ("need 0", "a check of the reader failed"),
        ("scan \"\" as \"m\" required", "m: no shader in it"),
        ("fail f\"{2}!\"", "line 4: 2!"),
        ("while 1 { }", "too much work"),
        ("while 1 { let a = find(file, \"zz\") }", "too much work"),
        ("f() fn f() { f() }", "too deep"),
        (
            "let a = f(1) fn f(a: int) -> int { return 1 + (1 + (1 + (1 + f(a)))) }",
            "too deep",
        ),
        ("while 1 { scan file as \"x\" }", "too many members"),
        ("while 1 { log \"x\" }", "too many members"),
        (
            "let o = buf(400000) fill(o, 1, 400000) let p = buf(400000) fill(p, 1, 400000) let q = buf(400000) fill(q, 1, 400000)",
            "too much memory",
        ),
        (
            "let a = \"0123456789abcdef\" while 1 { a = a + a }",
            "one buffer",
        ),
        // `try` catches what the file did, never a spent budget
        ("try { while 1 { } } else { }", "too much work"),
        ("while 1 { try { f() } } fn f() { f() }", "too deep"),
    ] {
        let got = fails(body, f);
        assert!(got.contains(want), "{body:?}: {got}");
    }
    // memory given back is memory again: a loop may decode for ever, within the total
    says(
        "for i in 0..100 { let o = buf(400000) fill(o, 1, 400000) let d = done(o) }",
        f,
    );
    says(
        "let d = \"\" for i in 0..100 { let o = buf(400000) fill(o, 1, 400000) try { f(o[0]) } } fn f(a: int) { let p = buf(400000) fill(p, 1, 400000) fail \"x\" }",
        f,
    );
    let r = reader("for i in 0..100 { let d = unpack_max(\"deflate\", file, 20) }");
    let l = Limits {
        unpacked: 1000,
        ..small()
    };
    let e = r
        .run(&[&f.as_slice()], &mut Book::default(), &l, (0, 1))
        .unwrap_err();
    assert!(e.to_string().contains("unpacks to more"));
}

/// A text is refused before the part that would pass the budget is made: what comes after that part is never run.
#[test]
fn a_text_over_the_budget_is_refused_before_it_is_made() {
    // `half` is half a buffer, so `half + half` fills one exactly; `g` says whether the reader went on past the part too many
    let body = |text: &str| {
        format!(
            "let o = buf(262144) fill(o, 1, 262144) let half = done(o) let t = {text} \
             fn g() -> int {{ fail \"went on\" return 0 }}"
        )
    };
    for text in [
        "f\"a{half:hex}{g()}\"",
        "f\"{half}{half}a{g()}\"",
        "f\"{half}{half}{1}{g()}\"",
    ] {
        let got = fails(&body(text), b"T");
        assert!(got.contains("one buffer"), "{text}: {got}");
    }
    for text in ["f\"{half:hex}{g()}\"", "f\"{half}{half}{g()}\""] {
        let got = fails(&body(text), b"T");
        assert!(got.contains("went on"), "{text}: {got}");
    }
}

/// What a scanned member gave counts as found by the reader that asked, and what is left of the budget is what the member is given
#[test]
fn the_shaders_of_a_member_count_as_found() {
    // the host finds one shader a byte: 20 members of 100 are 2 020 finds, and `try` does not catch a spent budget
    let file = [b'T'; 100];
    let (r, b) = run_on(
        "for i in 0..20 { try { scan file as \"m\" } else { } }",
        &file,
    );
    let e = r.unwrap_err().to_string();
    assert!(e.contains("too many members"), "{e}");
    assert_eq!(b.found.len(), 10);
    assert_eq!(b.left[..3], [999, 898, 797]);
}

#[test]
fn the_build_can_stop_a_reader() {
    let r = reader("while 1 { }");
    let mut b = Book {
        stop_after: Some(std::cell::Cell::new(3)),
        ..Book::default()
    };
    let l = Limits {
        work: u64::MAX,
        ..small()
    };
    let e = r.run(&[&b"T".as_slice()], &mut b, &l, (0, 1)).unwrap_err();
    assert_eq!(e.why, Why::Stopped);
}

/// a file whose reads fail, or stop early
struct Broken(u64);
impl Input for Broken {
    fn len(&self) -> u64 {
        self.0
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, String> {
        if off >= 100 {
            return Err("disk".into());
        }
        let n = buf.len().min((100 - off) as usize).min(7);
        buf[..n].fill(b'T');
        Ok(n)
    }
}

#[test]
fn files_that_lie_and_files_beside() {
    let r = reader("log f\"{u8(file, 90)}\"");
    assert!(r.matches("a.bin", &Broken(1 << 40)));
    let mut b = Book::default();
    let e = r.run(&[&Broken(1 << 40)], &mut b, &small(), (0, 1));
    assert_eq!(e.unwrap_err().to_string(), "line 4: disk");
    let r = Reader::parse(
        "ibr 1 reader two 1 \"Two\" match ext \".idx\" and magic -3 \"END\" and size >= 4 match name \"toc\" beside d \".dat\" beside n \"names.bin\" log d + n",
    )
    .unwrap();
    assert_eq!(
        r.beside("a/b.c/x.y.idx"),
        ["a/b.c/x.y.dat", "a/b.c/names.bin"]
    );
    assert_eq!(r.beside("toc"), ["toc.dat", "names.bin"]);
    let m = |n: &str, d: &[u8]| r.matches(n, &d);
    assert!(m("x/A.IDX", b"12END") && m("x/TOC", b""));
    assert!(
        !m("a.idx", b"END") && !m("a.idx", b"12end") && !m("a.id", b"12END") && !m("a.idx", b"")
    );
    let mut b = Book::default();
    r.run(
        &[&b"".as_slice(), &b"one".as_slice(), &b"two".as_slice()],
        &mut b,
        &small(),
        (0, 1),
    )
    .unwrap();
    assert_eq!(b.log, ["onetwo"]);
    assert!(r.run(&[&b"".as_slice()], &mut b, &small(), (0, 1)).is_err());
}

#[test]
fn kinds_a_reader_may_read() {
    let r = Reader::parse(
        "ibr 1 reader k 1 \"K\" match magic 0 \"ABCDEF\" match ext \".pak.yc\" and magic 4 \"x\" match name \"data.bin\" and magic 0 \"\\x01\"",
    )
    .unwrap();
    assert!(r.may_read(".any", "41424344") && r.may_read("", "*"));
    assert!(r.may_read(".yc", "00000000") && r.may_read(".bin", "01ffffff"));
    assert!(r.may_read(".bin", "01"), "a file of one byte");
    assert!(
        !r.may_read(".any", "4142") && !r.may_read(".any", ""),
        "a file too short for the magic"
    );
    assert!(!r.may_read(".any", "41424345") && !r.may_read(".pak", "00000000"));
    assert!(!r.may_read("", "00000000") && !r.may_read(".bin", "02000000"));
}

#[test]
fn the_digest_is_what_the_reader_does() {
    let a = reader("let a = 1 log f\"{a}\"");
    let same = reader("# a comment\n  let a = 1\n\n  log f\"{a}\" # another\n");
    assert_eq!(a.digest(), same.digest());
    assert_eq!(a.digest().len(), 12);
    assert_eq!(a.id(), format!("test@{}", a.digest()));
    for other in [
        "let a = 2 log f\"{a}\"",
        "let a = 1 log f\"{a:x}\"",
        "let a = 1 log f\"{a} \"",
    ] {
        assert_ne!(a.digest(), reader(other).digest());
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// A reader that uses about everything, on files of random bytes: it ends, within its budgets, without a panic
const BUSY: &str = r#"
    let n = u16(file, 1) % 40
    let pos = 3
    for i in 0..n {
        let kind = file[pos]
        let size = u16be(file, pos + 1) % 300
        pos = pos + 3
        try {
            let d = file[pos..+size]
            if kind % 5 == 0 { d = unpack("zstd|deflate", d, size * 2) }
            else if kind % 5 == 1 { d = xor(d, file[0..+1 + kind % 7]) }
            else if kind % 5 == 2 { d = lz(d, size * 3) }
            else if kind % 5 == 3 { d = aes_cbc(d, file[pos..+16], "") + lower(d) }
            need find(d, "\x00\x01") != 5
            log f"{len(d)} {crc32(d):08x} {zstr(d, kind)} {d:hex}"
            scan d as f"{i}/{clip(d, 0, 9)}"
        } else { pos = pos + (kind & 3) }
    }
    fn lz(d: bytes, most: int) -> bytes {
        let o = buf(most)
        let i = 0
        while i < len(d) {
            let c = d[i]
            i = i + 1
            if c & 0x80 && len(o) > 0 { copy(o, 1 + (c & 0x3f) % len(o), min(c & 15, most - len(o))) } else { push(o, c) }
        }
        return done(o)
    }
"#;

#[test]
fn random_files_never_break_the_interpreter() {
    let r = reader(BUSY);
    let mut rng = Rng(0x1234_5678_9abc_def1);
    let (mut good, mut found) = (0, 0);
    for _ in 0..4000 {
        let n = rng.below(3000);
        let mut f: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        if let Some(b) = f.first_mut() {
            *b = b'T';
        }
        let mut b = Book::default();
        if r.run(&[&f.as_slice()], &mut b, &small(), (0, 1)).is_ok() {
            good += 1;
        }
        found += b.found.len();
    }
    assert!(good > 1000 && found > 1000, "{good} {found}");
}

/// Texts made of pieces of a reader, in any order: they are refused or they run, within their budgets
#[test]
fn random_readers_never_break_the_compiler_or_the_interpreter() {
    let words: Vec<&str> = BUSY.split_whitespace().collect();
    let signs = [
        "{",
        "}",
        "(",
        ")",
        "[",
        "]",
        "..",
        "+",
        "-",
        "<<",
        ",",
        "=",
        "0x7fffffffffffffff",
        "file",
        "let",
        "fn",
        "f(",
        "\"",
        "f\"{",
        "}\"",
    ];
    let mut rng = Rng(0xfeed_beef_cafe_0001);
    let file: Vec<u8> = (0..500)
        .map(|i| if i == 0 { b'T' } else { (i * 7) as u8 })
        .collect();
    let (mut ran, mut tried) = (0, 0);
    let budget = Limits {
        work: 200_000,
        ..small()
    };
    for round in 0..6000 {
        let mut t: Vec<&str> = words.clone();
        for _ in 0..1 + rng.below(if round % 2 == 0 { 2 } else { 12 }) {
            let at = rng.below(t.len());
            match rng.below(4) {
                0 => {
                    t.remove(at);
                }
                1 => t.insert(at, signs[rng.below(signs.len())]),
                2 => t[at] = words[rng.below(words.len())],
                _ => {
                    let b = rng.below(t.len());
                    t.swap(at, b);
                }
            }
        }
        let text = format!(
            "ibr 1\nreader test 1 \"Test\"\nmatch magic 0 \"T\"\n{}\n",
            t.join(" ")
        );
        tried += 1;
        if let Ok(r) = Reader::parse(&text) {
            ran += 1;
            let mut b = Book::default();
            let _ = r.run(&[&file.as_slice()], &mut b, &budget, (0, 1));
        }
    }
    assert!(ran > 100, "{ran} of {tried}");
    // and texts of random bytes
    for _ in 0..3000 {
        let n = rng.below(200);
        let t: String = (0..n).map(|_| (rng.next() as u8) as char).collect();
        let _ = Reader::parse(&t);
        let _ = Reader::parse(&format!("ibr 1 reader t 1 \"T\" match ext \".a\" {t}"));
    }
}

/// The deepest a reader may go fits the stack of the threads the split runs on (2 MiB), with room: here on a quarter of it... in an optimised build; a debug build's frames are bigger
#[test]
fn the_depth_limit_fits_a_small_stack() {
    let size = if cfg!(debug_assertions) {
        2 << 20
    } else {
        512 << 10
    };
    std::thread::Builder::new()
        .stack_size(size)
        .spawn(|| {
            let nest = 20;
            let body = format!(
                "let a = f(1) fn f(a: int) -> int {{ {} return {}f(a){} {} return 1 }}",
                "if 1 { ".repeat(nest),
                "(1 + ".repeat(10),
                ")".repeat(10),
                "}".repeat(nest)
            );
            let r = reader(&body);
            let mut b = Book::default();
            let e = r
                .run(
                    &[&b"T".as_slice()],
                    &mut b,
                    &Limits {
                        work: u64::MAX,
                        ..Limits::for_file(1)
                    },
                    (0, 1),
                )
                .unwrap_err();
            assert!(e.to_string().contains("too deep"));
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Chains of operators of every level, one the left side of the next, then the whole in parentheses and again: each chain and each parenthesis is short, the tree is thousands deep. A pack is
/// compiled before the player is asked about its publisher: such a text is refused, it must not take the app's stack.
#[test]
fn chains_in_chains_are_counted_as_depth() {
    let deep = |parentheses: usize, ops: usize| {
        let mut e = "1".to_string();
        for _ in 0..parentheses {
            for op in ["*", "+", "<<", "&", "^", "|", "&&", "||"] {
                e.push_str(&format!("{op}1").repeat(ops));
            }
            e = format!("({e})");
        }
        format!("ibr 1 reader t 1 \"T\" match ext \".a\" let a = {e}")
    };
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            let e = Reader::parse(&deep(40, 32)).map(|r| r.digest().len());
            assert!(e.unwrap_err().msg.contains("imbriquée"));
            // what a reader writes is far from there
            Reader::parse(&deep(2, 3)).unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}

/// A name is searched in all the bytes that follow it: a table whose every row points at the start of one endless name costs its length each time, and says so
#[test]
fn a_long_name_read_again_and_again_is_work() {
    let mut f = vec![b'n'; 400_000];
    f[0] = b'T';
    *f.last_mut().unwrap() = 0;
    let e = fails(
        "let d = load(file) for i in 0..100000 { let n = zstr(d, 1) }",
        &f,
    );
    assert!(e.contains("too much work"), "{e}");
}

/// What the readers run on a member spent is spent, even when the member gave nothing and `try` goes on
#[test]
fn a_member_that_gives_nothing_costs_what_it_cost() {
    struct Costly(u32, Scanned);
    impl Host for Costly {
        fn unpack(&mut self, _: Codec, _: &[u8], _: usize, _: Size) -> Result<Unpacked, String> {
            Err("no".into())
        }
        fn aes(&mut self, _: &[u8], _: &[u8], _: Option<&Vec<u8>>) -> Result<Vec<u8>, String> {
            Err("no".into())
        }
        fn stage(&mut self, _: &[u8], _: &[u8]) -> u8 {
            0
        }
        fn shader(&mut self, _: &str, _: bool, _: &[u8], _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn scan(&mut self, _: &str, _: &[u8], _: &Limits) -> Result<Scanned, Why> {
            self.0 += 1;
            Ok(self.1.clone())
        }
        fn log(&mut self, _: &str) {}
    }
    let r = reader("for i in 0..500 { try { scan file as \"m\" required } }");
    let work = Scanned {
        work: small().work / 4,
        ..Scanned::default()
    };
    // lines of log, or readers that `skip` once they gave members
    let found = Scanned {
        found: small().found / 4,
        ..Scanned::default()
    };
    for (one, why) in [(work, "too much work"), (found, "too many members")] {
        let mut h = Costly(0, one);
        let e = r
            .run(&[&b"T".as_slice()], &mut h, &small(), (0, 1))
            .unwrap_err();
        assert!(e.to_string().contains(why), "{e}");
        assert!(h.0 < 10, "{}", h.0);
        assert!(
            why != "too many members" || e.found > small().found,
            "{e:?}"
        );
    }
}

/// A budget of work smaller than the steps between two looks at it is held too: it is what a reader run on a member may be left
#[test]
fn a_small_budget_of_work_is_held_too() {
    let r = reader("for i in 0..100000 { }");
    let run = |work| {
        let l = Limits { work, ..small() };
        r.run(&[&b"T".as_slice()], &mut Book::default(), &l, (0, 1))
    };
    for work in [0, 1000] {
        let e = run(work).unwrap_err();
        assert!(e.to_string().contains("too much work"), "{work}: {e}");
    }
    run(1_000_000).unwrap();
}

/// Each core runs its share of a `parallel` loop from the values before it: what one turn leaves for the next is refused when the reader is read, not found out on a big file only
#[test]
fn a_shared_loop_carries_nothing_between_its_turns() {
    let text = |body: &str| format!("ibr 1\nreader test 1 \"Test\"\nmatch magic 0 \"T\"\n{body}\n");
    let around = |turn: &str| {
        format!("let at = 0 let d = \"\" let o = buf(64)\nfor i in 0..9 parallel {{ {turn} }}")
    };
    for (turn, want) in [
        ("at = at + 1", "« at » est déclaré avant la boucle"),
        ("if 1 { d = file }", "« d » est déclaré avant"),
        ("push(o, 1)", "« o » est déclaré avant"),
        ("append(o, file)", "« o » est déclaré avant"),
        ("copy(o, 1, 1)", "« o » est déclaré avant"),
        ("fill(o, 0, 1)", "« o » est déclaré avant"),
        ("put32(o, 1)", "« o » est déclaré avant"),
        ("o[0] = 1", "« o » est déclaré avant"),
        ("let x = done(o)", "« o » est déclaré avant"),
        ("if i > 2 { break }", "« break » d'une boucle « parallel »"),
        ("stop", "« stop » dans une boucle « parallel »"),
        ("skip", "« skip » dans une boucle « parallel »"),
    ] {
        let got = Reader::parse(&text(&around(turn))).unwrap_err().to_string();
        assert!(
            got.contains(want) && got.starts_with("ligne 5"),
            "{turn}: {got}"
        );
    }
    // a function the loop calls, however far, ends the share the same way
    for body in [
        "for i in 0..9 parallel { f() } fn f() { stop }",
        "for i in 0..9 parallel { f() } fn f() { g() } fn g() { skip }",
    ] {
        let got = Reader::parse(&text(body)).unwrap_err().to_string();
        assert!(got.contains("« f »"), "{body}: {got}");
    }
    // what a turn declares is its own, a loop inside it breaks as any, and an outer name is read freely
    for body in [
        "let n = 4 let o = buf(9) push(o, 1) for i in 0..n parallel { let at = o[0] + n + len(o) at = at + i let p = buf(9) push(p, at) p[0] = 1 let x = done(p) for k in 0..3 { if k == at { break } } while 1 { break } if at { continue } }",
        "f() for i in 0..9 parallel { g(i) } fn f() { if 0 { stop } } fn g(a: int) { let z = a z = z + 1 while z { break } }",
    ] {
        Reader::parse(&text(body)).unwrap_or_else(|e| panic!("{e}: {body}"));
    }
}

/// A text being built is memory in use already: what a part of it calls sees the budget without it
#[test]
fn a_text_being_built_is_charged_as_it_grows() {
    // each level holds its copy of the quarter budget while the next one is made
    let deep = "let o = buf(262144) fill(o, 1, 262144) let b = done(o) let t = f(8, b) \
                fn f(n: int, b: bytes) -> bytes { if n == 0 { fail \"bottom\" } return f\"{b}{f(n - 1, b)}\" }";
    let got = fails(deep, b"T");
    assert!(got.contains("too much memory"), "{got}");
    // charged once: half a buffer and a text of a whole one are three quarters of the budget
    says(
        "let o = buf(262144) fill(o, 1, 262144) let half = done(o) for i in 0..9 { let t = f\"{half}{half}\" need len(t) == 524288 t = \"\" }",
        b"T",
    );
    // and given back when the text is not made, as what a refused `aes` or a copy in lower case took
    says(
        "let o = buf(262144) fill(o, 1, 262144) let half = done(o) \
         for i in 0..30 { try { let t = f\"{half}{half}{g()}\" } try { let x = aes_ecb(half, \"short\") } \
         let l = lower(half) let x = xor(half, \"k\") need len(l) == len(x) l = \"\" x = \"\" } \
         fn g() -> int { fail \"no\" return 0 }",
        b"T",
    );
}

/// a file that counts the bytes read of it
struct Counted(Vec<u8>, std::cell::Cell<u64>);
impl Input for Counted {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<usize, String> {
        self.1.set(self.1.get() + buf.len() as u64);
        self.0.as_slice().read_at(off, buf)
    }
}

/// `find` on a file looks in windows that grow: the same answer wherever the bytes lie, over the end of a window too
#[test]
fn a_find_in_a_file_crosses_its_windows() {
    let r = reader(
        "let x = \"XYZW\" let from = u32(file, 4) log f\"{find(file, x, from)} {find(file, x)}\"",
    );
    // the windows' ends when the search starts at 0: 4 KiB, then twice as much each time, up to 1 MiB
    let ends = [4, 12, 28, 60, 124, 252, 508, 1020, 2044, 3068].map(|k: usize| k << 10);
    let len = (3 << 20) + 100;
    let mut places: Vec<(usize, usize)> = vec![(0, 8), (0, len - 4), (9, len - 5)];
    for e in ends {
        for p in [e - 4, e - 3, e - 1, e, e + 1] {
            places.push((0, p));
            places.push((p - 5000.min(p - 8), p));
            places.push((p + 1, p));
        }
    }
    for (from, at) in places {
        let mut d = vec![0u8; len];
        d[0] = b'T';
        d[4..8].copy_from_slice(&(from as u32).to_le_bytes());
        d[at..at + 4].copy_from_slice(b"XYZW");
        let mut b = Book::default();
        r.run(
            &[&d.as_slice()],
            &mut b,
            &Limits::for_file(len as u64),
            (0, 1),
        )
        .unwrap();
        let first = if from <= at { at as i64 } else { -1 };
        assert_eq!(b.log, [format!("{first} {at}")], "from {from}, at {at}");
    }
}

/// Walking every hit of a file costs about the file, not a window of 1 MiB a hit
#[test]
fn a_walk_of_many_hits_reads_little() {
    let len = 8 << 20;
    let mut d = vec![0u8; len];
    d[0] = b'T';
    for at in (4096..len).step_by(4096) {
        d[at..at + 4].copy_from_slice(b"XYZW");
    }
    let r = reader(
        "let n = 0 let p = find(file, \"XYZW\") while p >= 0 { n = n + 1 p = find(file, \"XYZW\", p + 4) } log f\"{n}\"",
    );
    let file = Counted(d, Default::default());
    let mut b = Book::default();
    let t = std::time::Instant::now();
    let done = r
        .run(&[&file], &mut b, &Limits::for_file(len as u64), (0, 1))
        .unwrap();
    println!(
        "2 047 hits in 8 MiB: {} MiB read, {} work, {:?}",
        file.1.get() >> 20,
        done.work,
        t.elapsed()
    );
    assert_eq!(b.log, ["2047"]);
    assert!(file.1.get() < 4 * len as u64, "{}", file.1.get());
}
