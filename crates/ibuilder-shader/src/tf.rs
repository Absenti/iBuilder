//! Transform feedback: dmsh_build.py `vs_tf` (the capture entry point of a vertex shader) and `tf_layout` (the four feedback streams of a program's control section).
use crate::text::*;
use crate::{PostError, failed};
use serde_json::Value;

/// Metal vertex buffer index of transform feedback buffer 0 (`TF_SLOT`)
pub const TF_SLOT: u32 = 8;

/// Python truthiness of a JSON value (`if not e`)
fn falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// `\bvertex\s+main0_out\s+main0\s*\((.*?)\)\s*\{` (re.S) -> (params range, end of the match)
fn main_header(src: &str) -> Option<(usize, usize, usize)> {
    let (_, pe) = crate::vs::main_entry_m(src.as_bytes(), "main0", 0)?;
    let b = src.as_bytes();
    // `(.*?)\)\s*\{`: the first `)` followed by optional whitespace and `{`
    let mut from = pe;
    loop {
        let r = memchr::memchr(b')', &b[from..])? + from;
        let q = skip_space(b, r + 1);
        if q < b.len() && b[q] == b'{' {
            return Some((pe, r, q + 1));
        }
        from = r + 1;
    }
}

/// `uint\s+(\w+)\s*\[\[<sem>\]\]` in `params`: the first match's name
fn param_named<'a>(params: &'a str, sem: &str) -> Option<&'a str> {
    let b = params.as_bytes();
    let mut from = 0;
    while let Some(p) = find_b(b, b"uint", from) {
        from = p + 1;
        let mut c = Cur::at(params, p + 4);
        if !c.ws1() {
            continue;
        }
        let Some(name) = c.word() else { continue };
        c.ws0();
        if c.lit("[[") && c.lit(sem) && c.lit("]]") {
            return Some(name);
        }
    }
    None
}

/// dmsh_build.vs_tf(src, tf, geometry=False): the transform feedback capture entry point appended to the vertex shader's source `src` (main0 only)
pub fn vs_tf(src: &str, tf: &Value, geometry: bool) -> Result<String, PostError> {
    let Some((pe, pend, body_at)) = main_header(src) else {
        return Err(failed(
            "vs_tf",
            "[RED] vertex shader without a main0 main function, cannot add the transform feedback entry point",
        ));
    };
    let params = &src[pe..pend];
    let body = &src[body_at..];
    let vm = param_named(params, "vertex_id");
    let im = param_named(params, "instance_id");
    let vid = vm.unwrap_or("dm_vid");
    let iid = im.unwrap_or("dm_iid");
    // st = re.search(r'struct main0_out\s*\{(.*?)\};', src, re.S); names = {int(l): nm for nm, l in findall(r'float4 (\w+) \[\[user\(locn(\d+)\)\]\]', group 1)}
    let mut names: Vec<(i64, &str)> = Vec::new();
    if let Some(st) = crate::blend::out_struct(src) {
        let sb = st.as_bytes();
        let mut from = 0;
        while let Some(p) = find_b(sb, b"float4 ", from) {
            from = p + 1;
            let mut c = Cur::at(st, p + 7);
            let Some(nm) = c.word() else { continue };
            if !c.lit(" [[user(locn") {
                continue;
            }
            let Some(d) = c.digits() else { continue };
            if !c.lit(")]]") {
                continue;
            }
            let l: i64 = d.parse().unwrap_or(i64::MAX);
            if let Some(e) = names.iter_mut().find(|(k, _)| *k == l) {
                e.1 = nm;
            } else {
                names.push((l, nm));
            }
            from = c.i;
        }
    }
    let tf_arr: &[Value] = tf.as_array().map(|a| a.as_slice()).unwrap_or(&[]);
    let mut stores: Vec<String> = Vec::new();
    for (b, e) in tf_arr.iter().enumerate() {
        if falsy(e) {
            continue;
        }
        let stride = e.get("stride").and_then(|v| v.as_i64()).unwrap_or(0);
        let mut offset = 0i64;
        for out in e
            .get("outputs")
            .and_then(|v| v.as_array())
            .map(|a| a.as_slice())
            .unwrap_or(&[])
        {
            let o = out.get(0).and_then(|v| v.as_i64()).unwrap_or(0);
            let (start, n) = if out.as_array().is_some_and(|a| a.len() == 2) {
                (0i64, out.get(1).and_then(|v| v.as_i64()).unwrap_or(0))
            } else {
                (
                    out.get(1).and_then(|v| v.as_i64()).unwrap_or(0),
                    out.get(2).and_then(|v| v.as_i64()).unwrap_or(0),
                )
            };
            let s = start.max(0) as usize;
            let e = (start + n).clamp(0, 4) as usize;
            for (i, c) in "xyzw"[s.min(4)..e].chars().enumerate() {
                let value = match names.iter().find(|(k, _)| *k == o) {
                    Some((_, nm)) => format!("as_type<uint>(out.{nm}.{c})"),
                    None => {
                        if c == 'w' {
                            "0x3f800000u".to_string()
                        } else {
                            "0u".to_string()
                        }
                    }
                };
                stores.push(format!(
                    "dm_tf{b}[dm_tf.offset[{b}] / 4 + dm_linear * {} + {}] = {value};",
                    stride.div_euclid(4),
                    offset + i as i64
                ));
            }
            offset += n;
        }
    }
    let mut extra = String::new();
    if vm.is_none() {
        extra.push_str(", uint dm_vid [[vertex_id]]");
    }
    if im.is_none() {
        extra.push_str(", uint dm_iid [[instance_id]]");
    }
    for (b, e) in tf_arr.iter().enumerate() {
        if !falsy(e) {
            extra.push_str(&format!(
                ", device uint* dm_tf{b} [[buffer({})]]",
                TF_SLOT as usize + b
            ));
        }
    }
    extra.push_str(", constant dm_tf_capture& dm_tf [[buffer(14)]]");
    let mut pro = format!(
        "uint dm_linear = ({iid} - dm_tf.base_instance) * dm_tf.count + {vid} - dm_tf.first;\n"
    );
    if geometry {
        pro.push_str(&format!("{vid} = dm_tf.order[dm_linear];\n"));
    }
    let decl = "\nstruct dm_tf_capture { uint4 offset; uint4 args; device const uint* order; uint first, count, base_instance, pad; ulong reserved; };\n";
    let ret = format!(
        "{{ if (dm_linear < dm_tf.args.x) {{ {} }} return; }}",
        stores.join(" ")
    );
    Ok(format!(
        "{decl}\nvertex void main0_tf({params}{extra})\n{{\n{pro}{}",
        body.replace("return out;", &ret)
    ))
}

/// dmsh_build.tf_layout(key, ctl): the four feedback streams of the control section `ctl` (the program record from its control magic on) as the job's `tf` value
/// (a JSON array of four entries, `[]` for an unused stream or `{stride, outputs: [[location - 0x20, components], ...]}`), or None when the program has none or the layout
/// is of an unknown form. The second value is the `[RED] ...` line the Python prints for an unknown form. Err when `ctl` is too short to hold the table (Python: struct.error / IndexError).
pub fn tf_layout(key: &str, ctl: &[u8]) -> Result<(Option<Value>, Option<String>), String> {
    if ctl.len() < 0x6dc + 8 {
        return Err("unpack_from requires a buffer of at least 1766 bytes".into());
    }
    let strides: Vec<u32> = (0..4)
        .map(|b| u16::from_le_bytes([ctl[0x6dc + 2 * b], ctl[0x6dc + 2 * b + 1]]) as u32)
        .collect();
    if strides.iter().all(|&s| s == 0) {
        return Ok((None, None));
    }
    let mut out: Vec<Value> = Vec::new();
    #[allow(clippy::needless_range_loop)] // `b` also indexes `ctl` and offsets the per-buffer reads
    for b in 0..4usize {
        if strides[b] == 0 {
            out.push(Value::Array(vec![]));
            continue;
        }
        let count = *ctl.get(0x6e8 + b).ok_or("index out of range")? as usize;
        let sl = |base: usize| -> Vec<u8> {
            let a = (base + 0x80 * b).min(ctl.len());
            let e = (base + 0x80 * b + count).min(ctl.len());
            ctl[a..e].to_vec()
        };
        let locs = sl(0xdc);
        let sizes = sl(0x4dc);
        let sum: u32 = sizes.iter().map(|&x| x as u32).sum();
        if !(1..=128).contains(&count)
            || locs.iter().any(|&x| !(0x20..0x40).contains(&x))
            || sizes.iter().any(|&n| !(1..=4).contains(&n))
            || strides[b] != 4 * sum
        {
            let l: Vec<String> = locs.iter().map(|x| x.to_string()).collect();
            let s: Vec<String> = sizes.iter().map(|x| x.to_string()).collect();
            return Ok((
                None,
                Some(format!(
                    "[RED] {key}: transform feedback buffer {b} has a layout of unknown form (stride {}, outputs [{}], components [{}]): no capture entry point; see tf_layout",
                    strides[b],
                    l.join(", "),
                    s.join(", ")
                )),
            ));
        }
        let outputs: Vec<Value> = locs
            .iter()
            .zip(sizes.iter())
            .map(|(&o, &n)| serde_json::json!([o as i64 - 0x20, 0, n]))
            .collect();
        out.push(serde_json::json!({"stride": strides[b], "outputs": outputs}));
    }
    Ok((Some(Value::Array(out)), None))
}

/// `dmsh_ampere.transform_feedback(ctl)` (nxnative fdbc3d0d): read an NVN2 layout 1 transform feedback table
/// (1..=4 buffers; raw scalar varyings when `ctl[0xa7] != 0`, or packed vec4 attribute slices otherwise).
pub fn nvn2_transform_feedback(ctl: &[u8]) -> Result<Option<Value>, String> {
    const STREAM_OUT_RAW: usize = 0xa7;
    if ctl.len() < 0xcc {
        return Ok(None);
    }
    let start = u32::from_le_bytes([ctl[0xc4], ctl[0xc5], ctl[0xc6], ctl[0xc7]]) as usize;
    let end = u32::from_le_bytes([ctl[0xc8], ctl[0xc9], ctl[0xca], ctl[0xcb]]) as usize;
    if start == 0 || end == 0 || start == end {
        return Ok(None);
    }
    if !(0xcc <= start && start <= end.saturating_sub(4) && end <= ctl.len()) {
        return Err("transform feedback table extends outside its control section".into());
    }
    let buffers = ctl[0x54] as usize;
    let raw_scalar = ctl[STREAM_OUT_RAW] != 0;
    let mut table = start + 4 + 4 * buffers;
    let layout_ver =
        u32::from_le_bytes([ctl[start], ctl[start + 1], ctl[start + 2], ctl[start + 3]]);
    if layout_ver != 1 || !(1..=4).contains(&buffers) || table > end {
        return Err(format!(
            "unsupported transform feedback layout ({buffers} buffers)"
        ));
    }
    let mut strides = [0usize; 4];
    for (i, slot) in strides.iter_mut().take(buffers).enumerate() {
        let off = start + 4 + 2 * i;
        *slot = u16::from_le_bytes([ctl[off], ctl[off + 1]]) as usize;
    }
    let streams = &ctl[start + 4 + 2 * buffers..start + 4 + 3 * buffers];
    let counts = &ctl[start + 4 + 3 * buffers..table];

    let mut feedback: Vec<Value> = vec![Value::Array(vec![]); 4];
    for index in 0..buffers {
        let stride = strides[index];
        let stream = streams[index];
        let count = counts[index] as usize;
        if stream != 0 || !(1..=128).contains(&count) || table + 3 * count > end {
            return Err(format!(
                "unsupported transform feedback layout (buffer {index}, stream {stream}, stride {stride}, {count} outputs)"
            ));
        }
        let attributes = &ctl[table..table + count];
        let starts = &ctl[table + count..table + 2 * count];
        let widths = &ctl[table + 2 * count..table + 3 * count];
        let outputs: Vec<Value> = if raw_scalar {
            if stride != count * 4 {
                return Err(format!(
                    "unsupported transform feedback layout (buffer {index}, stream {stream}, stride {stride}, {count} scalar outputs)"
                ));
            }
            if attributes.iter().any(|&a| !(0x20..0xa0).contains(&a))
                || starts.iter().any(|&s| s != 0)
                || widths.iter().any(|&w| w != 1)
            {
                return Err("unsupported transform feedback varying table".into());
            }
            attributes
                .iter()
                .map(|&a| serde_json::json!([(a as i64 - 0x20) / 4, a as i64 % 4, 1]))
                .collect()
        } else {
            if attributes.iter().any(|&a| !(0x20..0x40).contains(&a))
                || starts
                    .iter()
                    .zip(widths.iter())
                    .any(|(&s, &w)| !(1..=4).contains(&w) || (s as usize + w as usize) > 4)
            {
                return Err("unsupported transform feedback varying table".into());
            }
            let total_scalars: usize = widths.iter().map(|&w| w as usize).sum();
            if total_scalars * 4 != stride {
                return Err(format!(
                    "unsupported transform feedback layout (buffer {index}, stream {stream}, stride {stride}, {total_scalars} scalar outputs)"
                ));
            }
            attributes
                .iter()
                .zip(starts.iter())
                .zip(widths.iter())
                .map(|((&a, &s), &w)| serde_json::json!([a as i64 - 0x20, s as i64, w as i64]))
                .collect()
        };
        feedback[index] = serde_json::json!({"stride": stride, "outputs": outputs});
        table += 3 * count;
    }
    Ok(Some(Value::Array(feedback)))
}

#[cfg(test)]
mod nvn2_tf_tests {
    use super::*;

    #[test]
    fn nvn2_tf_reads_multi_buffer_packed_vec4_and_raw_scalar() {
        // Packed vec4 (2 buffers): buffer 0 has 1 vec3 at loc 0x21 comp 1 (stride 12), buffer 1 has 1 vec4 at loc 0x22 comp 0 (stride 16)
        let mut ctl = vec![0u8; 0x100];
        ctl[0x54] = 2; // 2 buffers
        ctl[0xa7] = 0; // packed vec4
        let start = 0xd0usize;
        let table = start + 4 + 4 * 2;
        let end = table + 6;
        ctl[0xc4..0xc8].copy_from_slice(&(start as u32).to_le_bytes());
        ctl[0xc8..0xcc].copy_from_slice(&(end as u32).to_le_bytes());
        ctl[start..start + 4].copy_from_slice(&1u32.to_le_bytes());
        ctl[start + 4..start + 6].copy_from_slice(&12u16.to_le_bytes());
        ctl[start + 6..start + 8].copy_from_slice(&16u16.to_le_bytes());
        ctl[start + 8] = 0;
        ctl[start + 9] = 0;
        ctl[start + 10] = 1;
        ctl[start + 11] = 1;
        // buffer 0
        ctl[table] = 0x21;
        ctl[table + 1] = 1;
        ctl[table + 2] = 3;
        // buffer 1
        ctl[table + 3] = 0x22;
        ctl[table + 4] = 0;
        ctl[table + 5] = 4;
        let got = nvn2_transform_feedback(&ctl).unwrap().unwrap();
        assert_eq!(
            got,
            serde_json::json!([
                {"stride": 12, "outputs": [[1, 1, 3]]},
                {"stride": 16, "outputs": [[2, 0, 4]]},
                [],
                []
            ])
        );

        // Raw scalar (1 buffer, 2 scalars: 0x20, 0x25)
        let mut raw = vec![0u8; 0x100];
        raw[0x54] = 1;
        raw[0xa7] = 1;
        let rstart = 0xd0usize;
        let rtable = rstart + 8;
        let rend = rtable + 6;
        raw[0xc4..0xc8].copy_from_slice(&(rstart as u32).to_le_bytes());
        raw[0xc8..0xcc].copy_from_slice(&(rend as u32).to_le_bytes());
        raw[rstart..rstart + 4].copy_from_slice(&1u32.to_le_bytes());
        raw[rstart + 4..rstart + 6].copy_from_slice(&8u16.to_le_bytes());
        raw[rstart + 6] = 0;
        raw[rstart + 7] = 2;
        raw[rtable] = 0x20;
        raw[rtable + 1] = 0x25;
        raw[rtable + 2] = 0;
        raw[rtable + 3] = 0;
        raw[rtable + 4] = 1;
        raw[rtable + 5] = 1;
        let got_raw = nvn2_transform_feedback(&raw).unwrap().unwrap();
        assert_eq!(
            got_raw,
            serde_json::json!([
                {"stride": 8, "outputs": [[0, 0, 1], [1, 1, 1]]},
                [],
                [],
                []
            ])
        );
    }
}
