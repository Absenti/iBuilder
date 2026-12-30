//! Unit tests: hand-made inputs whose expected values were produced by running the engine's Python on the same text (c1_guard.Interval, definitions_of, the rewrite steps).
use ibuilder_shader::interval::Interval;
use ibuilder_shader::tables::definitions_of;
use ibuilder_shader::{steps, text};

#[test]
fn interval_matches_the_python() {
    // the source and the (low, high) of each expression come from c1_guard.Interval(definitions_of(src)).expression(e) on the Python 3.14 reference
    let src = "\nint _1 = as_type<int>(in.x) & 255;\nuint _2 = uint(_1) >> 2u;\nuint _3 = _2 * 4u + 3u;\nint _4 = int(gl_x);\nbool _5 = _3 < 100u;\nint _6 = _5 ? _1 : 7;\nuint _7 = min(_3, 20u);\nint _8 = clamp(_4, 0, 15);\nuint _9 = as_type<uint>(_4) % 16u;\nint _10 = _1 << 2;\nint _11 = (_1 | 3) ^ 1;\nint _12 = -_1 + 10;\nint _13 = _13 + 1;\nint _14 = 010;\n";
    // table rows are kept one per line as written (rustfmt would put every field of every row on its own line)
    #[rustfmt::skip]
    let rows: &[(&str, Option<i128>, Option<i128>)] = &[
        ("_1", Some(0), Some(255)), ("_2", Some(0), Some(63)), ("_3", Some(3), Some(255)), ("_4", Some(-2147483648), Some(2147483647)), ("_5", Some(0), Some(1)), ("_6", Some(0), Some(255)),
        ("_7", Some(3), Some(20)), ("_8", Some(0), Some(15)), ("_9", Some(0), Some(15)), ("_10", Some(0), Some(1020)), ("_11", Some(0), Some(255)), ("_12", Some(-245), Some(10)),
        ("_13", Some(-2147483648), Some(2147483647)), ("_14", Some(-2147483648), Some(2147483647)), ("_1 + _2", Some(0), Some(318)), ("_3 * 2u - 1", Some(5), Some(509)), ("(_2 + 1) * 3", Some(3), Some(192)), ("_7 / 4u", Some(0), Some(5)),
        ("_8 + 1", Some(1), Some(16)), ("0x1Fu", Some(31), Some(31)), ("7", Some(7), Some(7)), ("3.5", None, None), ("_1 ? 1 : 2", Some(1), Some(2)), ("_5 ? _2 : _7", Some(0), Some(63)),
        ("max(_2, _7)", Some(3), Some(63)), ("_2 >> 1", Some(0), Some(31)), ("foo(1)", None, None), ("_99", None, None), ("_1 +", None, None), ("(_1", None, None),
        ("as_type<uint>(_4)", Some(0), Some(4294967295)), ("~_1", None, None), ("!_1", Some(0), Some(1)), ("_1[0]", None, None), ("_1.x", None, None), ("uint(_4)", Some(0), Some(4294967295)),
        ("int(_2) - 100", Some(-100), Some(-37)), ("(_1 & 15) + (_2 & 7) * 16", Some(0), Some(127)), ("_3 % 5u", Some(0), Some(4)), ("_8 % 3", Some(0), Some(2)),
        ("1 << 40", Some(-2147483648), Some(2147483647)), ("100000000000 * 100000000000", Some(-9223372036854775808), Some(9223372036854775807)),
    ];
    let defs = definitions_of(src);
    for (e, lo, hi) in rows {
        let (l, h) = Interval::new(&defs).expression(e);
        assert_eq!((l, h), (*lo, *hi), "expression {e}");
    }
}

#[test]
fn precise_rewrites_only_whole_fast_calls() {
    assert_eq!(
        steps::precise(
            "a = fast::min(x, y); b = xfast::max(1) + fast::clamp(z, 0.0, 1.0); fast::mix(1)"
        ),
        "a = precise::min(x, y); b = xfast::max(1) + precise::clamp(z, 0.0, 1.0); fast::mix(1)"
    );
    assert!(matches!(
        steps::precise("nothing here"),
        std::borrow::Cow::Borrowed(_)
    ));
}

#[test]
fn membar_fence_dedupes_a_pair_and_leaves_the_third() {
    let m = ibuilder_shader::templates::MEMBAR;
    let f = ibuilder_shader::templates::MEMBAR_FENCE;
    let src = format!("  {m}\n  {m}\n  {m}\nx\n{m}\n");
    // the first two lines are one match (-> one barrier); the third is alone (a barrier); then a lone one at column 0; every barrier becomes the fence
    assert_eq!(steps::membar_fence(&src), format!("  {f}\n  {f}\nx\n{f}\n"));
}

#[test]
fn text_helpers() {
    assert_eq!(text::close(b"a(b(c)d)e", 2, b'(', b')'), Some(8));
    assert_eq!(text::block_end(b"{ { } }", 0), Some(6));
    assert_eq!(text::block_end(b"xyz", 1), Some(1));
}

#[test]
fn compute_loops_contains_a_compact_loop() {
    // dmsh_rewrite.compute_loops' site dicts are {'site', 'function', 'line', 'barrier'} (the reflection writes them in that order, finish/mod.rs)
    let src = "using namespace metal;\nkernel void main0()\n{\n    for (;;) x++;\n}\n";
    let (out, sites) = ibuilder_shader::cs::compute_loops(src).unwrap();
    // the tail as dmsh_rewrite.compute_loops writes it for the same text
    assert!(out.ends_with("kernel void main0(device dm_loop_state& dm_loop [[buffer(28)]])\n{\n    uint dm_lg = 0u;\n    for (;(true) && dm_lg_go(dm_lg, dm_loop, 1u) /* dm_loop_site 1: main0 */;) x++;\n}\n"));
    assert_eq!(
        sites[0].to_json(),
        serde_json::json!({"site": 1, "function": "main0", "line": 4, "barrier": false})
    );
}

#[test]
fn raw_noinline_follows_the_stage() {
    let src = "x\nstatic inline __attribute__((always_inline))\nuint dmsh_raw_find(uint a)\n";
    let cs = steps::raw_noinline(src, "cs");
    assert_eq!(
        cs,
        "x\nstatic __attribute__((noinline))\nuint dmsh_raw_find(uint a)\n"
    );
    assert_eq!(steps::raw_noinline(&cs, "ms"), src);
}

/// `shader_tables` over a library whose text is compressed (`ibuilder_libpack`) makes the tables of the plain one: read as they lay, the records named no shader at all.
#[test]
fn the_tables_of_a_compressed_library_are_the_plain_ones() {
    let dir = ibuilder_testkit::temp_dir().join("tables-packed");
    std::fs::create_dir_all(&dir).unwrap();
    let pad = "// a line that repeats\n".repeat(40);
    let files = [
        (
            "0123456789abcdef_b.json",
            format!(
                r#"{{"c1": "00", "bindings": [], "pad": "{}"}}"#,
                "ab".repeat(400)
            ),
        ),
        (
            "0123456789abcdef_b.metal",
            format!("{pad}float4 v = (*fp_c1)._m0[in.x];\n"),
        ),
    ];
    let mut made = Vec::new();
    for pack in [false, true] {
        let img = dir.join(if pack { "p" } else { "q" }).join("b-1.img");
        std::fs::create_dir_all(img.parent().unwrap()).unwrap();
        let stored = files.iter().map(|(n, t)| {
            let b = ibuilder_libpack::stored(n, t.as_bytes(), pack).unwrap();
            assert_eq!(ibuilder_libpack::is_record(&b), pack);
            (n.to_string(), b.into_owned())
        });
        ibuilder_shader::romfs::write_image_file(stored.collect(), &img).unwrap();
        if pack {
            let mut b = std::fs::read(&img).unwrap();
            let index = u64::from_le_bytes(b[8..16].try_into().unwrap()) as usize;
            for k in 1..=files.len() {
                b[index + 24 * k + 23] = ibuilder_libpack::ENTRY_FLAG;
            }
            std::fs::write(&img, b).unwrap();
        }
        let out = img.with_extension("out");
        let ran = std::process::Command::new(env!("CARGO_BIN_EXE_shader_tables"))
            .args([&img, &out])
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        made.push(std::fs::read_to_string(out.join("c1_full.tsv")).unwrap());
    }
    assert!(made[0].ends_with("\n0123456789abcdef\n"), "{}", made[0]);
    assert_eq!(made[0], made[1]);
}

/// The signed arithmetic of spirv-cross's text as it reads after `finish::spv::wrap_signed_integers`: `int _3 = _1 + _2;` becomes `int _3 = int(uint(_1) + uint(_2));`
fn wrapped(msl: &str) -> String {
    let binary = regex::Regex::new(
        r"(?m)^(\s*int _\d+ = )(as_type<int>\([^()]*\)|\w+) ([-+*]|<<) (as_type<int>\([^()]*\)|\w+|\(-\d+\));$",
    )
    .unwrap();
    binary
        .replace_all(msl, |c: &regex::Captures| {
            // a negative constant stands in parentheses in the plain text, not inside its cast
            let right = c[4].trim_start_matches('(').trim_end_matches(')');
            let right = if c[4].starts_with("(-") { right } else { &c[4] };
            format!("{}int(uint({}) {} uint({right}));", &c[1], &c[2], &c[3])
        })
        .into_owned()
}

/// Every rewrite that reads signed arithmetic does on the wrapped text what it does on the plain one, and what it writes still wraps
#[test]
fn the_rewrites_read_a_wrapped_shader_as_a_plain_one() {
    use ibuilder_shader::difftest::run;
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut fired = std::collections::BTreeMap::new();
    for e in std::fs::read_dir(&dir).unwrap() {
        let name = e.unwrap().file_name().to_string_lossy().into_owned();
        let Some(base) = name.strip_suffix(".in") else {
            continue;
        };
        let step = base.split('.').next().unwrap();
        if !["wide_loads", "first_store", "constant_reads"].contains(&step) {
            continue;
        }
        // the hand-made fixtures write `a + -4`, spirv-cross writes `a + (-4)`
        let input = std::fs::read_to_string(dir.join(&name))
            .unwrap()
            .replace("+ -4;", "+ (-4);");
        let args: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join(format!("{base}.args.json"))).unwrap())
                .unwrap();
        let (plain, got) = (
            run(step, &input, &args).unwrap(),
            run(step, &wrapped(&input), &args).unwrap(),
        );
        assert_eq!(got.ok, plain.ok, "{base}");
        assert_eq!(
            text::plain_signed(&got.text),
            plain.text,
            "{base}: the text"
        );
        assert_eq!(got.meta, plain.meta, "{base}: meta");
        if wrapped(&input) != input && plain.text != input {
            *fired.entry(step.to_string()).or_insert(0) += 1;
        }
    }
    // the fixtures do hold wrapped arithmetic that their rewrite reads
    assert!(
        fired.contains_key("wide_loads") && fired.contains_key("first_store"),
        "{fired:?}"
    );

    // the lean geometry kernels of the differential corpus
    let cases: Vec<serde_json::Value> = serde_json::from_slice(
        &std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/tessmesh_cases.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let mut lean = 0;
    for case in cases.iter().filter(|c| c["step"] == "geo_lean") {
        let input = case["in"].as_str().unwrap();
        let plain = run("geo_lean", input, &case["args"]).unwrap();
        let got = run("geo_lean", &wrapped(input), &case["args"]).unwrap();
        assert_eq!(got.ok, plain.ok, "{}", got.msg);
        if plain.ok {
            assert_eq!(text::plain_signed(&got.text), plain.text);
            assert_eq!(got.meta, plain.meta);
            // no line reads its index as plain signed arithmetic again
            assert_eq!(wrapped(&got.text), got.text);
            lean += 1;
        }
    }
    assert!(lean >= 100, "only {lean} lean kernels");
}

/// `dmsh_rewrite.storage_subword_msl` on the engine's own sample (test_dmsh_storage_subword.py): the byte store is rewritten whether the lane's shift is wrapped or not
#[test]
fn a_subword_store_is_found_in_a_wrapped_shader() {
    let plain = "using namespace metal;\nvoid store_helper(thread const int& _1, thread const int& _2, constant Bounds& bounds, device Buffer& target)\n{\n    uint _3 = uint(int(uint(_1) >> uint(2)));\n    int _4 = _1 & 3;\n    int _5 = _4 << 3;\n    bool _6;\n    do\n    {\n        int _7 = int(_3);\n        bool _8 = (uint(_7) + bounds.start) < bounds.end;\n        float _9 = as_type<float>(dmsh_sparse_storage_load(_8, uint(_7), bounds.pages, _8 ? target._m0[_8 ? _7 : 0] : 0u));\n        int _10 = int(insert_bits(as_type<uint>(_9), uint(_2), uint(_5), 16u));\n        int _11 = int(_3);\n        bool _12 = (uint(_11) + bounds.start) < bounds.end;\n        uint _13 = as_type<uint>(_9);\n        uint _14 = uint(_10);\n        uint _15;\n        if (_12)\n        {\n            uint _16;\n            do\n            {\n                _16 = _13;\n            } while (!atomic_compare_exchange_weak_explicit((device atomic_uint*)&target._m0[_12 ? _11 : 0], &_16, _14, memory_order_relaxed, memory_order_relaxed) && _16 == _13);\n            _15 = _16;\n        }\n        else\n        {\n            ulong _17 = dmsh_sparse_storage_address(uint(_11), bounds.pages);\n            uint _18;\n            if (_17 != 0ul)\n            {\n                uint _19;\n                do\n                {\n                    _19 = _13;\n                } while (!atomic_compare_exchange_weak_explicit((device atomic_uint*)(reinterpret_cast<device uint*>(_17)), &_19, _14, memory_order_relaxed, memory_order_relaxed) && _19 == _13);\n                _18 = _19;\n            }\n            else\n            {\n                _18 = 0u;\n            }\n            _15 = _18;\n        }\n        uint _20 = _15;\n        _6 = int(_20) != as_type<int>(_9);\n    } while (_6);\n}\n";
    for src in [plain.to_string(), wrapped(plain)] {
        let out = steps::storage_subword_msl(&src);
        assert!(
            out.contains("if (_17) *reinterpret_cast<device dm_storage_ushort*>(_17) = dm_storage_ushort(_2);"),
            "{out}"
        );
        assert!(!out.contains("atomic_compare_exchange"), "{out}");
    }
    assert_ne!(wrapped(plain), plain);
}
