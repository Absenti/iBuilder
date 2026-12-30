//! `dmsh_vin.py`: the shadow-input library `<key>_bv` of a vertex shader with integer inputs, and `dmsh_pull.py`: the pulling library `<key>_bp` (no `[[stage_in]]`, the inputs read through a layout block).
use super::pyjson::J;
use super::texts;
use regex::Regex;
use std::sync::LazyLock;

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).expect("static regex"));
    };
}

re!(RE_MAIN0_IN, r"(?s)\nstruct main0_in\n\{\n(.*?)\n\};");
// any indentation: a mesh library is composed from the vertex shader's `.metal` as it was written out, minified when the build asks for it
re!(
    RE_IN_MEMBER,
    r"^\s*(float4|uint4|int4) (m_\d+(?:_\d+)*) \[\[attribute\((\d+)\)\]\];$"
);

fn members(body: &str) -> Result<Vec<(String, String, i64)>, String> {
    let mut v = Vec::new();
    for ln in body.split('\n') {
        let Some(m) = RE_IN_MEMBER.captures(ln) else {
            return Err(format!(
                "an input declaration not understood: {}",
                ln.trim().chars().take(60).collect::<String>()
            ));
        };
        v.push((
            m[1].to_string(),
            m[2].to_string(),
            m[3].parse().unwrap_or(0),
        ));
    }
    Ok(v)
}

const SLOT0: i64 = 16;
const SLOT_END: i64 = 31;

/// the lines [`FMNMX_RE`]'s longest form spans
const FMNMX_LINES: usize = 6;
static FMNMX_RE: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
    crate::pyre::compile(concat!(
        r"^[ \t]+int (_\w+) = as_type<int>\([^\n]+\) << 1;\n",
        r"[ \t]+bool _\w+ = \1 == 0;\n",
        r"|^[ \t]+int (_\w+) = as_type<int>\([^\n]+\) \| as_type<int>\([^\n]+\);\n",
        r"[ \t]+int (_\w+) = \2 << 1;\n",
        r"[ \t]+bool (_\w+) = \3 == 0;\n",
        r"(?:[ \t]+float _\w+ = precise::(?:min|max)\([^\n]+\n)?",
        r"(?:[ \t]+int _\w+ = as_type<int>\([^\n]+\) & as_type<int>\([^\n]+\);\n)?",
        r"(?:[ \t]+(?:int|float) _\w+ = \4 \? [^\n]+\n)?",
    ))
});

/// `body` without the idioms of [`FMNMX_RE`]. The backtracking engine is tried at the line starts where the idiom can begin only: searched over the whole source (~330 KB) of every vertex
/// shader it was most of the time of this file
fn without_fmnmx(body: &str) -> std::borrow::Cow<'_, str> {
    crate::pyre::sub_lines(
        &FMNMX_RE,
        body,
        FMNMX_LINES,
        |l| {
            let t = l.trim_start_matches([' ', '\t']);
            t.len() < l.len() && t.starts_with("int _")
        },
        |_| String::new(),
    )
    .map_or(std::borrow::Cow::Borrowed(body), std::borrow::Cow::Owned)
}

fn float_int_uses<'a>(
    members: &'a [(String, String, i64)],
    body: &str,
) -> Result<Vec<&'a (String, String, i64)>, String> {
    // the FMIN / FMAX idiom shifts a signed integer: read it without the wrap
    let plain = crate::text::plain_signed(body);
    let scan = without_fmnmx(&plain);
    let mut out = Vec::new();
    for m in members {
        if m.0 != "float4" {
            continue;
        }
        let n = &m.1;
        let direct = super::rx::cached(&format!(r"\bas_type<u?int\d?>\(\s*in\.{n}\b"))
            .map_err(|e| e.to_string())?;
        if direct.is_match(&scan) {
            out.push(m);
            continue;
        }
        let loc_re = super::rx::cached(&format!(
            r"\b(?:float\d?|uint\d?|int\d?)\s+([A-Za-z_]\w*)\s*=\s*in\.{n}\b"
        ))
        .map_err(|e| e.to_string())?;
        let mut locs: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for c in loc_re.captures_iter(&scan) {
            if let Some(lv) = c.get(1) {
                locs.insert(lv.as_str());
            }
        }
        let mut matched = false;
        for lv in locs {
            let use_re = super::rx::cached(&format!(r"\bas_type<u?int\d?>\(\s*{lv}\b"))
                .map_err(|e| e.to_string())?;
            if use_re.is_match(&scan) {
                matched = true;
                break;
            }
        }
        if matched {
            out.push(m);
        }
    }
    Ok(out)
}

/// `dmsh_vin.variant(msl)` -> (new MSL, shadows) or the reason (the Python's `(None, reason)`)
pub fn vin_variant(msl: &str) -> Result<(String, Vec<J>), String> {
    let Some(m) = RE_MAIN0_IN.captures(msl) else {
        return Err(if msl.contains("[[stage_in]]") {
            "no main0_in struct".into()
        } else {
            "no integer input".into()
        });
    };
    let (whole, g1) = (m.get(0).unwrap(), m.get(1).unwrap().as_str());
    let members = members(g1)?;
    let mut body = msl[whole.end()..].to_string();
    if let Some(cut) = body.find("\nvertex void main0_tf(") {
        body.truncate(cut);
        body.push('\n');
    }
    let ints: Vec<&(String, String, i64)> = members.iter().filter(|x| x.0 != "float4").collect();
    let float_ints = float_int_uses(&members, &body)?;
    if ints.is_empty() && float_ints.is_empty() {
        return Err("no integer input".into());
    }
    if members.iter().any(|x| x.2 >= SLOT_END) {
        return Err("an input at attribute 31 or above".into());
    }
    let used: std::collections::HashSet<i64> = members.iter().map(|x| x.2).collect();
    let mut free = (SLOT0..SLOT_END)
        .filter(|s| !used.contains(s))
        .chain((0..SLOT0).filter(|s| !used.contains(s)));
    let (mut shadows, mut extra): (Vec<J>, Vec<String>) = (Vec::new(), Vec::new());
    let mut int_sh: Vec<usize> = Vec::new();
    for (_, n, l) in &ints {
        let Some(slot) = free.next() else { break };
        extra.push(format!("    float4 {n}_vf [[attribute({slot})]];"));
        int_sh.push(shadows.len());
        shadows.push(J::obj().with("location", *l).with("float", slot));
    }
    for (idx, (t, n, _)) in int_sh.iter().zip(ints.iter()) {
        let Some(slot) = free.next() else { break };
        let o = if t == "uint4" { "int4" } else { "uint4" };
        extra.push(format!("    {o} {n}_vo [[attribute({slot})]];"));
        shadows[*idx].set(if o == "int4" { "sint" } else { "uint" }, slot);
    }
    let mut flt_sh: Vec<usize> = Vec::new();
    for (_, n, l) in &float_ints {
        let Some(slot) = free.next() else { break };
        extra.push(format!("    uint4 {n}_vu [[attribute({slot})]];"));
        flt_sh.push(shadows.len());
        shadows.push(J::obj().with("location", *l).with("uint", slot));
    }
    for (idx, (_, n, _)) in flt_sh.iter().zip(float_ints.iter()) {
        let Some(slot) = free.next() else { break };
        extra.push(format!("    int4 {n}_vs [[attribute({slot})]];"));
        shadows[*idx].set("sint", slot);
    }
    if shadows.is_empty() {
        return Err("no free attribute slots for shadow inputs".into());
    }
    let mut covered: Vec<(i64, J)> = Vec::new();
    for e in &shadows {
        let l = e.get("location").and_then(|x| x.as_i64()).unwrap_or(-1);
        if let Some(c) = covered.iter_mut().find(|(k, _)| *k == l) {
            c.1 = e.clone();
        } else {
            covered.push((l, e.clone()));
        }
    }
    let head = format!(
        "{}\n\nstruct main0_in_v\n{{\n{}\n{}\n}};",
        &msl[..whole.end()],
        g1,
        extra.join("\n")
    );
    let mut pro = String::from("    main0_in in = {};\n");
    for (t, n, l) in &members {
        match covered.iter().find(|(k, _)| k == l) {
            None => pro.push_str(&format!("    in.{n} = dm_in.{n};\n")),
            Some((_, e)) if t == "float4" => {
                let ors = format!(
                    "{}{}",
                    if e.has("uint") {
                        format!(" | dm_in.{n}_vu")
                    } else {
                        String::new()
                    },
                    if e.has("sint") {
                        format!(" | as_type<uint4>(dm_in.{n}_vs)")
                    } else {
                        String::new()
                    }
                );
                pro.push_str(&format!(
                    "    in.{n} = as_type<float4>(as_type<uint4>(dm_in.{n}){ors});\n"
                ));
            }
            Some((_, e)) => {
                let ors = format!(" | as_type<{t}>(dm_in.{n}_vf)")
                    + &if e.has("sint") || e.has("uint") {
                        format!(" | as_type<{t}>(dm_in.{n}_vo)")
                    } else {
                        String::new()
                    };
                pro.push_str(&format!("    in.{n} = dm_in.{n}{ors};\n"));
            }
        }
    }
    for entry in ["main0", "main0_z"] {
        let h = super::rx::cached(&format!(
            r"\nvertex main0_out {entry}\(main0_in in \[\[stage_in\]\]([^\n]*)\)\n\{{\n"
        ))
        .map_err(|e| e.to_string())?;
        let Some(hdr) = h.captures(&body) else {
            if entry == "main0" {
                return Err("main0 signature not recognized".into());
            }
            continue;
        };
        let w = hdr.get(0).unwrap();
        let new = format!(
            "\nvertex main0_out {entry}(main0_in_v dm_in [[stage_in]]{})\n{{\n{pro}",
            &hdr[1]
        );
        body = format!("{}{}{}", &body[..w.start()], new, &body[w.end()..]);
    }
    Ok((format!("{head}{body}"), shadows))
}

// ------------------------------------------------------------------------------------------ pulling
const SLOT: i64 = 16;
const WL_LINE: i64 = 15;
const WL_ATTRS: [&str; 7] = [
    "buffer",
    "texture",
    "sampler",
    "vertex_id",
    "instance_id",
    "base_instance",
    "base_vertex",
];

re!(RE_UINT_VID, r"uint (\w+) \[\[vertex_id\]\]");
re!(RE_UINT_IID, r"uint (\w+) \[\[instance_id\]\]");
re!(RE_UINT_BI, r"uint (\w+) \[\[base_instance\]\]");
re!(
    RE_POS_MEMBER,
    r"struct main0_out\n\{[^}]*?float4 (\w+) \[\[position"
);
re!(RE_VERTEX_LINE, r"^vertex \S+ (\w+)\(");
re!(RE_WL_PARAM, r"^(.*?)(\w+) \[\[(\w+)(?:\(\d+\))?\]\]$");
re!(
    RE_MAIN0_OUT_BLOCK,
    r"(?s)\nstruct main0_out\n\{\n(.*?)\n\};"
);
re!(
    RE_WL_MEMBER,
    r"^\s*(\w+) (\w+)(?: \[\[([^\]]*)\]\])?(?: \[(\d+)\])?;$"
);

fn pull_params(rest: &str) -> Vec<String> {
    let (mut out, mut depth, mut cur) = (Vec::new(), 0i32, String::new());
    for ch in rest.chars() {
        if ch == '<' || ch == '(' {
            depth += 1;
        } else if ch == '>' || ch == ')' {
            depth -= 1;
        }
        if ch == ',' && depth == 0 {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// `_wl_mix(msl)`
fn wl_mix(msl: &str) -> Option<String> {
    let m = RE_MAIN0_OUT_BLOCK.captures(msl)?;
    let mut body = String::new();
    for ln in m[1].split('\n') {
        let mm = RE_WL_MEMBER.captures(ln)?;
        let (t, n, attrs, count) = (
            &mm[1],
            &mm[2],
            mm.get(3).map(|g| g.as_str()).unwrap_or(""),
            mm.get(4).map(|g| g.as_str()),
        );
        if !(t.starts_with("float") || t.starts_with("half")) || attrs.contains("flat") {
            continue;
        }
        match count {
            Some(c) => body.push_str(&format!(
                "    for (int i = 0; i < {c}; i++) r.{n}[i] = mix(a.{n}[i], b.{n}[i], t);\n"
            )),
            None => body.push_str(&format!("    r.{n} = mix(a.{n}, b.{n}, t);\n")),
        }
    }
    Some(format!(
        "\nstatic inline main0_out dm_wl_mix(main0_out a, main0_out b, float t)\n{{\n    main0_out r = a;\n{body}    return r;\n}}\n"
    ))
}

/// `_wide_line(entry, params, fbody, pos, inn, bn)`
fn wide_line(
    entry: &str,
    params: &[String],
    fbody: &str,
    pos: &str,
    inn: &str,
    bn: &str,
) -> Option<String> {
    let (mut decl, mut args) = (Vec::new(), Vec::new());
    for p in params {
        let m = RE_WL_PARAM.captures(p)?;
        if !WL_ATTRS.contains(&&m[3]) {
            return None;
        }
        decl.push(format!("{}{}", &m[1], &m[2]));
        args.push(match &m[3] {
            "vertex_id" => "{v}".to_string(),
            "base_vertex" => "uint(dm_wl.base)".to_string(),
            _ => m[2].to_string(),
        });
    }
    let mut wparams: Vec<String> = params
        .iter()
        .filter(|p| !(p.ends_with("[[vertex_id]]") || p.ends_with("[[base_vertex]]")))
        .cloned()
        .collect();
    wparams.push("uint dm_wcorner [[vertex_id]]".into());
    wparams.push(format!("constant dm_wline& dm_wl [[buffer({WL_LINE})]]"));
    let call = |v: &str| {
        format!(
            "dm_wlb_{entry}(dm_wl_in(dm_lay, {v}, {inn}, {bn}), {})",
            args.iter()
                .map(|a| a.replace("{v}", v))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let mut s = format!(
        "\nstatic inline main0_out dm_wlb_{entry}(main0_in in, {})\n{{\n{fbody}\nvertex main0_out {entry}_wl({})\n{{\n",
        decl.join(", "),
        wparams.join(", ")
    );
    s.push_str("    bool dm_cut = false; uint3 dm_e = dm_wl_ends(dm_wl, dm_wcorner, dm_cut);\n");
    s.push_str(
        "    if (dm_cut) return main0_out{};   // a segment with a restart index: nothing drawn\n",
    );
    s.push_str(&format!(
        "    main0_out out = {}, dm_o = {};\n",
        call("dm_e.x"),
        call("dm_e.y")
    ));
    s.push_str(&format!(
        "    float4 dm_p = out.{pos}, dm_q = dm_o.{pos};\n"
    ));
    s.push_str("    float2 dm_t = dm_wl_cut(dm_p, dm_q, dm_wl);\n");
    s.push_str("    if (dm_t.x > 1.0f) return main0_out{};   // the segment is wholly behind the eye (or the near plane)\n");
    s.push_str("    if (dm_t.x > 0.0f) out = dm_wl_mix(out, dm_o, dm_t.x);\n");
    s.push_str(&format!(
        "    out.{pos} = dm_wl_offset(out.{pos}, mix(dm_q, dm_p, dm_t.y), dm_wl, dm_e.z);\n"
    ));
    s.push_str("    return out;\n}\n");
    Some(s)
}

/// The index of the line that closes the function `lines` are in (`open` braces of it are open before the first one): the first `}` alone with no block left open. A minified source has no
/// indentation, so an inner block's `}` stands alone too: the braces are counted. When they never balance, the first `}` line.
fn closing_line(lines: &[&str], open: i64) -> Option<usize> {
    let (mut depth, mut first) = (open, None);
    for (i, l) in lines.iter().enumerate() {
        depth += l.matches('{').count() as i64 - l.matches('}').count() as i64;
        if *l == "}" {
            if depth <= 0 {
                return Some(i);
            }
            first.get_or_insert(i);
        }
    }
    first
}

/// `_drop_entries(msl, keep)`
pub(crate) fn drop_entries(msl: &str, keep: &[&str]) -> String {
    let lines: Vec<&str> = msl.split('\n').collect();
    let (mut out, mut i) = (Vec::new(), 0usize);
    while i < lines.len() {
        if let Some(m) = RE_VERTEX_LINE.captures(lines[i])
            && !keep.contains(&&m[1])
        {
            i = closing_line(&lines[i..], 0).map_or(lines.len(), |j| i + j + 1);
            continue;
        }
        out.push(lines[i]);
        i += 1;
    }
    out.join("\n")
}

/// `dmsh_pull.variant(msl)` -> (new MSL, info) or the reason
pub fn pull_variant(msl: &str) -> Result<(String, J), String> {
    let Some(m) = RE_MAIN0_IN.captures(msl) else {
        return Err("no stage input".into());
    };
    let (whole, g1) = (m.get(0).unwrap(), m.get(1).unwrap().as_str());
    if msl.contains(&format!("[[buffer({SLOT})]]")) {
        return Err(format!("buffer {SLOT} is taken"));
    }
    let members = members(g1)?;
    // NVN2 has 32 attributes; the layout block holds them all
    if members.iter().any(|x| x.2 >= 32) {
        return Err("an input at attribute 32 or above".into());
    }
    let mut head = format!(
        "{}\nstruct main0_in\n{{\n{}\n}};",
        &msl[..whole.start()],
        members
            .iter()
            .map(|(t, n, _)| format!("    {t} {n};"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let mut body = drop_entries(&msl[whole.end()..], &["main0", "main0_z"]);
    let mut entries: Vec<&str> = Vec::new();
    let (mut wl, mut wle): (Vec<String>, Vec<&str>) = (Vec::new(), Vec::new());
    let pos = RE_POS_MEMBER.captures(msl).map(|c| c[1].to_string());
    for entry in ["main0", "main0_z"] {
        let h = super::rx::cached(&format!(
            r"\nvertex main0_out {entry}\(main0_in in \[\[stage_in\]\]((?:, [^\n]*)?)\)\n\{{\n"
        ))
        .map_err(|e| e.to_string())?;
        let Some(hdr) = h.captures(&body) else {
            if entry == "main0" {
                return Err("main0 signature not recognized".into());
            }
            continue;
        };
        let w = hdr.get(0).unwrap();
        let rest = hdr[1].to_string();
        let vid = RE_UINT_VID.captures(&rest).map(|c| c[1].to_string());
        let iid = RE_UINT_IID.captures(&rest).map(|c| c[1].to_string());
        let bi = RE_UINT_BI.captures(&rest).map(|c| c[1].to_string());
        let mut params = if !rest.is_empty() {
            pull_params(&rest[2..])
        } else {
            vec![]
        };
        params.push(format!("constant dm_vlayout& dm_lay [[buffer({SLOT})]]"));
        if vid.is_none() {
            params.push("uint dm_vid [[vertex_id]]".into());
        }
        if iid.is_none() {
            params.push("uint dm_iid [[instance_id]]".into());
        }
        if bi.is_none() {
            params.push("uint dm_bi [[base_instance]]".into());
        }
        let (vn, inn, bn) = (
            vid.unwrap_or_else(|| "dm_vid".into()),
            iid.unwrap_or_else(|| "dm_iid".into()),
            bi.unwrap_or_else(|| "dm_bi".into()),
        );
        let mut pro = String::from("    main0_in in;\n");
        for (t, n, l) in &members {
            pro.push_str(&format!(
                "    in.{n} = as_type<{t}>(dm_fetch(dm_lay, {l}u, {vn}, {inn}, {bn}));\n"
            ));
        }
        // `fbody`: the function's lines and its closing `}` with their newlines
        let lines: Vec<&str> = body[w.end()..].split('\n').collect();
        let Some(close) = closing_line(&lines, 1).filter(|&c| c > 0 && c + 1 < lines.len()) else {
            return Err(format!("end of {entry} not found"));
        };
        let fbody: String = lines[..=close].iter().flat_map(|l| [*l, "\n"]).collect();
        body = format!(
            "{}\nvertex main0_out {entry}({})\n{{\n{pro}{}",
            &body[..w.start()],
            params.join(", "),
            &body[w.end()..]
        );
        entries.push(entry);
        if let Some(p) = &pos
            && let Some(x) = wide_line(entry, &params, &fbody, p, &inn, &bn)
        {
            wl.push(x);
            wle.push(entry);
        }
    }
    let Some(ui) = head.find("using namespace metal;") else {
        return Err("no \"using namespace metal;\"".into());
    };
    let ui = ui + "using namespace metal;".len();
    let mix = if !wl.is_empty() { wl_mix(msl) } else { None };
    if mix.is_none() {
        wl.clear();
        wle.clear();
    }
    head = format!(
        "{}\n\n{}{}{}",
        &head[..ui],
        texts::PULL_FETCH,
        if !wl.is_empty() {
            texts::PULL_WL_MSL
        } else {
            ""
        },
        &head[ui..]
    );
    if let (false, Some(mix)) = (wl.is_empty(), &mix) {
        let mut first = String::from(
            "\nstatic inline main0_in dm_wl_in(constant dm_vlayout& dm_lay, uint dm_v, uint dm_i, uint dm_b)\n{\n    main0_in in;\n",
        );
        for (t, n, l) in &members {
            first.push_str(&format!(
                "    in.{n} = as_type<{t}>(dm_fetch(dm_lay, {l}u, dm_v, dm_i, dm_b));\n"
            ));
        }
        first.push_str("    return in;\n}\n");
        first.push_str(mix);
        wl.insert(0, first);
    }
    let mut info = J::obj()
        .with("entry", "main0")
        .with(
            "entry_z",
            if entries.contains(&"main0_z") {
                J::from("main0_z")
            } else {
                J::Null
            },
        )
        .with("slot", SLOT)
        .with(
            "inputs",
            J::Arr(members.iter().map(|m| J::Int(m.2)).collect()),
        );
    if wle.contains(&"main0") {
        info.set("entry_wl", "main0_wl");
        info.set(
            "entry_z_wl",
            if wle.contains(&"main0_z") {
                J::from("main0_z_wl")
            } else {
                J::Null
            },
        );
    }
    Ok((format!("{head}{body}{}", wl.concat()), info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vin_variant_shadows_bitcast_float4_and_uses_free_slots_0_to_30() {
        let msl = concat!(
            "#include <metal_stdlib>\nusing namespace metal;\n\n",
            "struct main0_in\n{\n",
            "    float4 m_0 [[attribute(0)]];\n",
            "    float4 m_1 [[attribute(16)]];\n",
            "};\n\n",
            "struct main0_out\n{\n    float4 gl_Position [[position]];\n};\n\n",
            "vertex main0_out main0(main0_in in [[stage_in]])\n{\n",
            "    main0_out out = {};\n",
            "    uint _1 = as_type<uint>(in.m_1.x);\n",
            "    out.gl_Position = in.m_0 + float4(float(_1));\n",
            "    return out;\n}\n",
        );
        let (out, shadows) = vin_variant(msl).expect("vin_variant");
        assert_eq!(shadows.len(), 1);
        assert_eq!(
            shadows[0].get("location").and_then(|v| v.as_i64()),
            Some(16)
        );
        assert_eq!(shadows[0].get("uint").and_then(|v| v.as_i64()), Some(17));
        assert_eq!(shadows[0].get("sint").and_then(|v| v.as_i64()), Some(18));
        assert!(out.contains("uint4 m_1_vu [[attribute(17)]];"));
        assert!(out.contains("int4 m_1_vs [[attribute(18)]];"));
        assert!(out.contains(
            "in.m_1 = as_type<float4>(as_type<uint4>(dm_in.m_1) | dm_in.m_1_vu | as_type<uint4>(dm_in.m_1_vs));"
        ));
    }

    #[test]
    fn vin_variant_ignores_fmnmx_bitcasts_on_pure_float4() {
        let msl = concat!(
            "#include <metal_stdlib>\nusing namespace metal;\n\n",
            "struct main0_in\n{\n",
            "    float4 m_0 [[attribute(0)]];\n",
            "};\n\n",
            "struct main0_out\n{\n    float4 gl_Position [[position]];\n};\n\n",
            "vertex main0_out main0(main0_in in [[stage_in]])\n{\n",
            "    main0_out out = {};\n",
            "    int _1 = as_type<int>(in.m_0.x) << 1;\n",
            "    bool _2 = _1 == 0;\n",
            "    out.gl_Position = in.m_0;\n",
            "    return out;\n}\n",
        );
        assert_eq!(vin_variant(msl).unwrap_err(), "no integer input");
        // the same idiom once its shift wraps (`finish::spv::wrap_signed_integers`)
        let wrapped = msl.replace(
            "as_type<int>(in.m_0.x) << 1;",
            "int(uint(as_type<int>(in.m_0.x)) << uint(1));",
        );
        assert_ne!(wrapped, msl);
        assert_eq!(vin_variant(&wrapped).unwrap_err(), "no integer input");
    }

    /// What the minifier writes (no indentation: every `}` at column 0) gives the same pulling variant as the source it was made from
    #[test]
    fn pull_variant_reads_a_minified_vertex_shader_like_the_plain_one() {
        use crate::minify::minify_msl;
        let msl = concat!(
            "#include <metal_stdlib>\nusing namespace metal;\n\n",
            "struct main0_in\n{\n",
            "    float4 m_0 [[attribute(0)]];\n",
            "    uint4 m_1 [[attribute(1)]];\n",
            "};\n\n",
            "struct main0_out\n{\n    float4 m_2 [[user(locn0)]];\n    float4 gl_Position [[position]];\n};\n\n",
            "vertex main0_out main0(main0_in in [[stage_in]])\n{\n",
            "    main0_out out = {};\n",
            "    if (in.m_1.x != 0u)\n    {\n        out.gl_Position = in.m_0;\n    }\n",
            "    out.m_2 = in.m_0;\n",
            "    return out;\n}\n\n",
            "vertex main0_out main0_t(main0_in in [[stage_in]])\n{\n",
            "    main0_out out = {};\n",
            "    for (int i = 0; i < 4; i++)\n    {\n        out.gl_Position[i] = 1.0;\n    }\n",
            "    return out;\n}\n",
        );
        let small = minify_msl(msl);
        assert!(small.contains("\n}\nout.m_2 = in.m_0;\n"), "{small}");
        let (plain, plain_info) = pull_variant(msl).expect("plain");
        let (min, info) = pull_variant(&small).expect("minified");
        assert_eq!(info, plain_info);
        assert_eq!(
            info.get("entry_wl").and_then(|e| e.as_str()),
            Some("main0_wl")
        );
        assert_eq!(minify_msl(&min), minify_msl(&plain));
        // the whole function went into the wide line's copy, and the dropped entry went whole
        assert!(
            min.contains("\n}\nout.m_2 = in.m_0;\nreturn out;\n}\n\nvertex main0_out main0_wl("),
            "{min}"
        );
        assert!(
            !min.contains("main0_t") && !min.contains("out.gl_Position[i]"),
            "{min}"
        );
        assert!(min.contains("r.m_2 = mix(a.m_2, b.m_2, t);"), "{min}");
    }

    /// The line-by-line removal is the whole-text one, for each form of the idiom, their near misses and what follows them directly
    #[test]
    fn the_fmnmx_idioms_go_as_with_a_search_of_the_whole_text() {
        let whole = crate::pyre::compile(&format!("(?m){}", FMNMX_RE.as_str()));
        let one = "    int _1 = as_type<int>(in.m_0.x) << 1;\n    bool _2 = _1 == 0;\n";
        let two = "\tint _3 = as_type<int>(a) | as_type<int>(b);\n    int _4 = _3 << 1;\n    bool _5 = _4 == 0;\n";
        let tail = "    float _6 = precise::min(a, b);\n    int _7 = as_type<int>(a) & as_type<int>(b);\n    int _8 = _5 ? _7 : as_type<int>(_6);\n";
        let other = "    int _9 = _5 ? 1 : 2;\n    float4 v = in.m_0;\n";
        let mut parts = vec![
            one,
            two,
            tail,
            other,
            "",
            "{\n",
            "\n",
            "int _1 = as_type<int>(x) << 1;\n",
        ];
        let miss = one.replace("bool _2 = _1", "bool _2 = _9");
        parts.push(&miss);
        let mut changed = 0;
        for a in &parts {
            for b in &parts {
                for c in &parts {
                    for end in [
                        "",
                        "    return out;\n}",
                        "    int _1 = as_type<int>(x) << 1;",
                    ] {
                        let t = format!("{a}{b}{c}{end}");
                        let want = whole.replace_all(&t, "");
                        assert_eq!(without_fmnmx(&t), want, "{t}");
                        changed += usize::from(want != t);
                    }
                }
            }
        }
        assert!(changed > 1000, "{changed}");
        // the longest form is as long as the window
        let long = format!("{two}{tail}");
        assert_eq!(long.lines().count(), FMNMX_LINES);
        assert_eq!(without_fmnmx(&long), "");
    }

    #[test]
    fn pull_fetch_decodes_rgb10a2ui() {
        assert!(texts::PULL_FETCH.contains("if (fmt == 0x3eu)"));
        assert!(
            texts::PULL_FETCH.contains(
                "return uint4(v & 1023u, (v >> 10) & 1023u, (v >> 20) & 1023u, v >> 30);"
            )
        );
    }
}
