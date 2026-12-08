//! dmsh_entry.fs_uint / typed_ops: the typed-output entry point of a pixel shader, which holds dual-source blending too (nxnative 34a7b06, c25a8670: the per-game dual_want.tsv and main0_d are gone),
//! and, since nxnative 2b67b381, depth-output gating (DMSH_TYPED_DEPTH_FC, `dm_wd`: false leaves `[[depth(...)]]` out, so a classic MTLDevice pipeline can draw a depth-writing shader into a
//! pass with no depth attachment; nvn_mtl.m typed_fn).
use crate::blend::out_struct;
use crate::finish::{abi, texts, unit};
use crate::side;
use crate::text::*;

/// `^\s*(\w+)\s+(\w+)\s*(\[\[[^\]]*\]\])?;` per line -> (type, name, attribute or "")
pub fn out_members(body: &str) -> Vec<(&str, &str, &str)> {
    let mut v = Vec::new();
    for (a, e) in lines(body) {
        let l = &body[a..e];
        let b = l.as_bytes();
        let i = skip_space(b, 0);
        let t1 = word_end(b, i);
        if t1 == i {
            continue;
        }
        let j = skip_space(b, t1);
        if j == t1 {
            continue;
        }
        let n1 = word_end(b, j);
        if n1 == j {
            continue;
        }
        let k = skip_space(b, n1);
        if k < b.len() && b[k] == b';' {
            v.push((&l[i..t1], &l[j..n1], ""));
            continue;
        }
        if starts(b, k, "[[") {
            // `\[\[[^\]]*\]\]`: up to the first `]`, which must be followed by `]`
            if let Some(r) = memchr::memchr(b']', &b[k + 2..]) {
                let c = k + 2 + r;
                if starts(b, c, "]];") {
                    v.push((&l[i..t1], &l[j..n1], &l[k..c + 2]));
                }
            }
        }
    }
    v
}

/// `re.fullmatch(r'\[\[color\(([0-7])\)\]\]', at)` -> the colour
fn plain_color(at: &str) -> Option<u32> {
    let d = at.strip_prefix("[[color(")?.strip_suffix(")]]")?;
    (d.len() == 1 && matches!(d.as_bytes()[0], b'0'..=b'7'))
        .then(|| u32::from(d.as_bytes()[0] - b'0'))
}

/// `re.fullmatch(r'(float|uint|int)([234]?)', ty)` -> (scalar type, width suffix)
fn colour_type(ty: &str) -> Option<(&'static str, &str)> {
    let (k, rest) = if let Some(r) = ty.strip_prefix("float") {
        ("float", r)
    } else if let Some(r) = ty.strip_prefix("uint") {
        ("uint", r)
    } else {
        ("int", ty.strip_prefix("int")?)
    };
    matches!(rest, "" | "2" | "3" | "4").then_some((k, rest))
}

/// `re.fullmatch(r'\[\[depth\((?:any|greater|less)\)\]\]', at)`
fn depth_attr(at: &str) -> bool {
    matches!(
        at,
        "[[depth(any)]]" | "[[depth(greater)]]" | "[[depth(less)]]"
    )
}

/// dmsh_entry.fs_uint: the typed-output entry point main0_u (with the helpers it uses), to append to the source with its body shared; None when main0 is not of a
/// shape `side::entry` knows, does not return main0_out, or has neither colour nor depth output (nxnative 2b67b381: a shader writing only depth gets one too)
pub fn fs_uint(src: &str) -> Option<String> {
    let st = out_struct(src);
    let e = side::entry(src, "main0").ok().flatten();
    let (Some(e), Some(st)) = (e, st) else {
        return None;
    };
    if e.ret != "main0_out" {
        return None;
    }
    let mem = out_members(st);
    // colour member -> (scalar type, width suffix, colour), as the Python's dict (a later member of the same name takes the earlier one's place); depth member -> attribute
    // (nxnative 2b67b381: `elif re.fullmatch(r'\[\[depth\((?:any|greater|less)\)\]\]', at or ''): depth[nm] = at`)
    let mut col: Vec<(&str, (&str, &str, u32))> = Vec::new();
    let mut depth: Vec<(&str, &str)> = Vec::new();
    for (ty, nm, at) in &mem {
        if let (Some(c), Some((k, w))) = (plain_color(at), colour_type(ty)) {
            match col.iter_mut().find(|(n, _)| n == nm) {
                Some(slot) => slot.1 = (k, w, c),
                None => col.push((nm, (k, w, c))),
            }
        } else if depth_attr(at) {
            match depth.iter_mut().find(|(n, _)| n == nm) {
                Some(slot) => slot.1 = at,
                None => depth.push((nm, at)),
            }
        }
    }
    if col.is_empty() && depth.is_empty() {
        return None;
    }
    let col_of = |nm: &str| col.iter().find(|(n, _)| *n == nm).map(|(_, v)| *v);
    let depth_of = |nm: &str| depth.iter().find(|(n, _)| *n == nm).map(|(_, a)| *a);
    // by_n = {n: (nm, k0, w)}: the last member of a colour (in col's order) wins
    let mut by_n: std::collections::BTreeMap<u32, &str> = std::collections::BTreeMap::new();
    for (_, (_, w, n)) in &col {
        by_n.insert(*n, w);
    }
    // dual-source blending (nxnative 34a7b06, c25a8670): Maxwell feeds output 1 as target 0's second blend source; Metal reads [[color(0), index(1)]] of the same type as
    // colour 0 with no colour >= 1 present
    let dual = matches!((by_n.get(&0), by_n.get(&1)), (Some(a), Some(b)) if a == b)
        && mem
            .iter()
            .all(|(_, nm, at)| !color_1_to_7(at) || col_of(nm).is_some());
    let ns: Vec<u32> = by_n.keys().copied().collect();
    let mut consts = String::new();
    if dual {
        consts.push_str(&format!(
            "constant bool dm_du [[function_constant({})]];\n",
            abi::TYPED_DUAL_FC
        ));
    }
    if !depth.is_empty() {
        consts.push_str(&format!(
            "constant bool dm_wd [[function_constant({})]];\n",
            abi::TYPED_DEPTH_FC
        ));
    }
    for n in &ns {
        consts.push_str(&format!(
            "constant bool dm_ui{n} [[function_constant({})]];\nconstant bool dm_si{n} [[function_constant({})]];\nconstant bool dm_uf{n} = !dm_ui{n} && !dm_si{n}{};\n",
            abi::UINT_FC + i64::from(*n),
            abi::SINT_FC + i64::from(*n),
            if dual && *n >= 1 { " && !dm_du" } else { "" }
        ));
    }
    const KINDS: [(&str, &str, &str); 3] = [
        ("float", "", "dm_uf"),
        ("uint", "_ui", "dm_ui"),
        ("int", "_si", "dm_si"),
    ];
    let mut members = String::new();
    for (ty, nm, at) in &mem {
        // a depth member keeps its attribute, gated by dm_wd: `f'    {ty} {nm} {at[:-2]}, function_constant(dm_wd)]];\n'`. `at` is the member's OWN attribute (a struct that names
        // a depth member twice, or a colour member like a depth one, has the name in `depth` for every member of that name: the Python writes each with its own, '' when it has none)
        if depth_of(nm).is_some() {
            members.push_str(&format!(
                "    {ty} {nm} {}, function_constant(dm_wd)]];\n",
                &at[..at.len().saturating_sub(2)]
            ));
            continue;
        }
        match col_of(nm) {
            None if at.is_empty() => members.push_str(&format!("    {ty} {nm};\n")),
            None => members.push_str(&format!("    {ty} {nm} {at};\n")),
            Some((_, w, n)) => {
                for (k, sfx, fc) in KINDS {
                    members.push_str(&format!(
                        "    {k}{w} {nm}{sfx} [[color({n}), function_constant({fc}{n})]];\n"
                    ));
                }
                if dual && n == 1 {
                    members.push_str(&format!(
                        "    float{w} {nm}_du [[color(0), index(1), function_constant(dm_du)]];\n"
                    ));
                }
            }
        }
    }
    let mut stores = String::new();
    for (_, nm, _) in &mem {
        if depth_of(nm).is_some() {
            stores.push_str(&format!("    if (dm_wd) r.{nm} = out.{nm};\n"));
            continue;
        }
        match col_of(nm) {
            None => stores.push_str(&format!("    r.{nm} = out.{nm};\n")),
            Some((k0, w, n)) => {
                let put = |k: &str, sfx: &str| {
                    if k == k0 {
                        format!("r.{nm}{sfx} = out.{nm};")
                    } else {
                        format!("r.{nm}{sfx} = as_type<{k}{w}>(out.{nm});")
                    }
                };
                let body = format!(
                    "if (dm_ui{n}) {} else if (dm_si{n}) {} else {}",
                    put("uint", "_ui"),
                    put("int", "_si"),
                    put("float", "")
                );
                if dual && n == 1 {
                    stores.push_str(&format!(
                        "    if (dm_du) {} else {body}\n",
                        put("float", "_du")
                    ));
                } else if dual && n >= 2 {
                    stores.push_str(&format!("    if (!dm_du) {{ {body} }}\n"));
                } else {
                    stores.push_str(&format!("    {body}\n"));
                }
            }
        }
    }
    let alpha = unit::alpha_test(src, "out");
    let logic = if unit::logic_refused(src).is_some() {
        None
    } else {
        unit::logic_parts(&members, "r", Some("dm_lo"))
    };
    let (mut helpers, mut params, mut pre, mut post) = (
        String::new(),
        e.params.clone(),
        String::new(),
        String::new(),
    );
    if let Some(a) = alpha {
        helpers.push_str(texts::ALPHA_HELPER);
        consts.push_str(&format!(
            "constant bool dm_at [[function_constant({})]];\n",
            abi::TYPED_ALPHA_FC
        ));
        params.push(format!(
            "constant dm_alpha_state& dm_alpha [[buffer({}), function_constant(dm_at)]]",
            abi::ALPHA_BUFFER
        ));
        pre = format!("    if (dm_at) {{ {a} }}\n");
    }
    if let Some(l) = logic {
        helpers.push_str(texts::LOGIC_HELPER);
        consts.push_str(&format!(
            "constant bool dm_lo [[function_constant({})]];\n",
            abi::TYPED_LOGIC_FC
        ));
        consts.push_str(&unit::logic_constants(&l.targets));
        consts.push_str(&l.consts);
        params.extend(l.fetch);
        params.push(format!(
            "constant dm_logic_state& dm_lop [[buffer({}), function_constant(dm_lo)]]",
            abi::LOGIC_BUFFER
        ));
        post = format!("    {}\n", l.apply.join(" "));
    }
    Some(format!(
        "\n{helpers}{consts}\nstruct main0_out_u\n{{\n{members}}};\n\n{}fragment main0_out_u main0_u({})\n{{\n    main0_out out = dm_body_main0({});\n{pre}    main0_out_u r = {{}};\n{stores}{post}    return r;\n}}\n",
        e.attr,
        params.join(", "),
        e.args
    ))
}

/// `re.fullmatch(r'\[\[color\([1-7]\)\]\]', at)`
fn color_1_to_7(at: &str) -> bool {
    matches!(plain_color(at), Some(1..=7))
}

/// dmsh_entry.typed_ops: what the typed-output entry point `msl` (fs_uint's text) holds besides its outputs: the reflection's `entry_u_alpha`, `entry_u_logic`, `entry_u_dual`,
/// `entry_u_depth` (nxnative 2b67b381)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypedOps {
    pub alpha: bool,
    pub logic: bool,
    pub dual: bool,
    pub depth: bool,
}

pub fn typed_ops(msl: &str) -> TypedOps {
    TypedOps {
        alpha: msl.contains(&format!(
            "dm_at [[function_constant({})]]",
            abi::TYPED_ALPHA_FC
        )),
        logic: msl.contains(&format!(
            "dm_lo [[function_constant({})]]",
            abi::TYPED_LOGIC_FC
        )),
        dual: msl.contains(&format!(
            "dm_du [[function_constant({})]]",
            abi::TYPED_DUAL_FC
        )),
        depth: msl.contains(&format!(
            "dm_wd [[function_constant({})]]",
            abi::TYPED_DEPTH_FC
        )),
    }
}
