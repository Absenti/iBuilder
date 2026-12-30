//! The small steps of `finish()`: precise, tg_fence, max_threads, check_msl, raw_noinline, mesh_subgroup_noinline (and membar_fence, which the engine's chain no longer runs:
//! SPIRV-Cross writes MEMBAR's fences itself at MSL 3.2).
use crate::templates as t;
use crate::text::*;
use crate::{PostError, failed};
use std::borrow::Cow;

/// dmsh_atomic.check_msl: fail closed on SPIRV-Cross's pointer emulation of image atomics; 64-bit image atomics (`_rg32ui`) made native (`atomic::wide_atomics`)
pub fn check_msl(src: &str) -> Result<Cow<'_, str>, PostError> {
    let b = src.as_bytes();
    if contains(src, "tomic") && emulated(b) {
        return Err(failed(
            "check_msl",
            "image atomics emulated through a raw pointer; they must be native texture atomics (MSL 3.1)",
        ));
    }
    crate::atomic::wide_atomics(src)
}

/// `\bspvImage2DAtomicCoord\b|device\s+atomic_u?int\s*\*\s*\w+_atomic\b`
fn emulated(b: &[u8]) -> bool {
    let n1 = b"spvImage2DAtomicCoord";
    let mut from = 0;
    while let Some(p) = find_b(b, n1, from) {
        if !in_word(b, p) && !(p + n1.len() < b.len() && is_word(b[p + n1.len()])) {
            return true;
        }
        from = p + 1;
    }
    // the second alternative has no \b before `device`, so every `device` counts
    let mut from = 0;
    while let Some(p) = find_b(b, b"device", from) {
        from = p + 1;
        let mut i = p + 6;
        let s = skip_space(b, i);
        if s == i {
            continue;
        }
        i = s;
        if !starts(b, i, "atomic_") {
            continue;
        }
        i += 7;
        if i < b.len() && b[i] == b'u' {
            i += 1;
        }
        if !starts(b, i, "int") {
            continue;
        }
        i += 3;
        i = skip_space(b, i);
        if i >= b.len() || b[i] != b'*' {
            continue;
        }
        i = skip_space(b, i + 1);
        let e = word_end(b, i);
        // `\w+_atomic\b`: the identifier ends with `_atomic` and has at least one character before it
        if e - i >= 8 && &b[e - 7..e] == b"_atomic" {
            return true;
        }
    }
    false
}

/// dmsh_rewrite.precise: `\bfast::(min|max|clamp)\(` -> `precise::\1(`
pub fn precise(src: &str) -> Cow<'_, str> {
    let b = src.as_bytes();
    let mut out: Option<String> = None;
    let mut at = 0;
    let mut from = 0;
    while let Some(p) = find_b(b, b"fast::", from) {
        from = p + 6;
        if in_word(b, p) {
            continue;
        }
        let q = p + 6;
        if !(starts(b, q, "min(") || starts(b, q, "max(") || starts(b, q, "clamp(")) {
            continue;
        }
        let o = out.get_or_insert_with(|| String::with_capacity(src.len() + 64));
        o.push_str(&src[at..p]);
        o.push_str("precise::");
        at = q;
    }
    match out {
        Some(mut o) => {
            o.push_str(&src[at..]);
            Cow::Owned(o)
        }
        None => Cow::Borrowed(src),
    }
}

/// the 2026-11-16 engine's dmsh_rewrite.membar_fence (no longer a step of `finish()`)
pub fn membar_fence(src: &str) -> Cow<'_, str> {
    if !contains(src, t::MEMBAR) {
        return Cow::Borrowed(src);
    }
    let b = src.as_bytes();
    let m = t::MEMBAR.as_bytes();
    // `^([ \t]*)M\n\1M$` (re.M) -> `\1M`, left to right, non-overlapping
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize; // scan position
    let mut copied = 0usize;
    while i <= b.len() {
        if i == 0 || b[i - 1] == b'\n' {
            let mut k = i;
            while k < b.len() && (b[k] == b' ' || b[k] == b'\t') {
                k += 1;
            }
            let ind = &b[i..k];
            if starts(b, k, t::MEMBAR) {
                let mut e = k + m.len();
                if e < b.len() && b[e] == b'\n' {
                    e += 1;
                    if b.len() >= e + ind.len()
                        && &b[e..e + ind.len()] == ind
                        && starts(b, e + ind.len(), t::MEMBAR)
                    {
                        let e2 = e + ind.len() + m.len();
                        if e2 == b.len() || b[e2] == b'\n' {
                            out.push_str(&src[copied..i]);
                            out.push_str(&src[i..k]);
                            out.push_str(t::MEMBAR);
                            copied = e2;
                            i = e2;
                            continue;
                        }
                    }
                }
            }
        }
        i += 1;
    }
    out.push_str(&src[copied..]);
    Cow::Owned(out.replace(t::MEMBAR, t::MEMBAR_FENCE))
}

/// dmsh_rewrite.tg_fence
pub fn tg_fence(src: &str) -> Result<Cow<'_, str>, PostError> {
    let b = src.as_bytes();
    let needle = b"void dmsh_tg_fence()";
    let mut from = 0;
    while let Some(p) = find_b(b, needle, from) {
        from = p + 1;
        if in_word(b, p) {
            continue;
        }
        let q = skip_space(b, p + needle.len());
        if q < b.len() && b[q] == b'{' {
            let open = q; // m.end() - 1
            let end = block_end(b, open).ok_or_else(|| failed("tg_fence", "block not closed"))?;
            let mut o = String::with_capacity(src.len() + 128);
            o.push_str(&src[..open + 1]);
            o.push_str("\n    ");
            o.push_str(t::TG_FENCE);
            o.push('\n');
            o.push_str(&src[end..]);
            return Ok(Cow::Owned(o));
        }
    }
    Ok(Cow::Borrowed(src))
}

/// dmsh_rewrite.max_threads
pub fn max_threads<'a>(src: &'a str, local: Option<&[i64]>) -> Cow<'a, str> {
    let Some(l) = local else {
        return Cow::Borrowed(src);
    };
    if l.len() != 3 || l.iter().any(|&v| v < 1) {
        return Cow::Borrowed(src);
    }
    let n = l[0].saturating_mul(l[1]).saturating_mul(l[2]);
    if n <= 384 || n > 1024 || contains(src, "[[max_total_threads_per_threadgroup(") {
        return Cow::Borrowed(src);
    }
    let b = src.as_bytes();
    let needle = "kernel void main0(";
    let mut from = 0;
    while let Some(p) = find_b(b, needle.as_bytes(), from) {
        if p == 0 || b[p - 1] == b'\n' {
            let mut o = String::with_capacity(src.len() + 64);
            o.push_str(&src[..p]);
            o.push_str(&format!("[[max_total_threads_per_threadgroup({n})]]\n"));
            o.push_str(&src[p..]);
            return Cow::Owned(o);
        }
        from = p + 1;
    }
    Cow::Borrowed(src)
}

/// dmsh_rewrite.raw_noinline: the raw global memory lookup's search (`dmsh_raw_find*`) written `noinline`, one copy the misses branch to; a mesh stage (`ms`) keeps it
/// (or makes it again) always_inline, as Apple's M1 / M2 mesh compiler crashes on some mesh programs that call it. `stage` is the stage HEAD's finish() passes: the mesh kind
/// for a task / mesh shader, else the job's stage.
pub fn raw_noinline<'a>(src: &'a str, stage: &str) -> Cow<'a, str> {
    static RAW_FIND: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"\nstatic (?:inline __attribute__\(\(always_inline\)\)|__attribute__\(\(noinline\)\))\n(\w+ dmsh_raw_find\w*\()",
        )
        .expect("static regex")
    });
    if !contains(src, "dmsh_raw_find") {
        return Cow::Borrowed(src);
    }
    let attr = if stage == "ms" {
        "inline __attribute__((always_inline))"
    } else {
        "__attribute__((noinline))"
    };
    RAW_FIND.replace_all(src, |c: &regex::Captures| {
        format!("\nstatic {attr}\n{}", &c[1])
    })
}

/// dmsh_rewrite.ldsm_barriers (nxnative 12809b7d): LDSM's brackets order device memory as well:
/// on AGX1 (M1/M2, A14-A16) that emits the hardware memory fence `f5 96` so the barrier waits for in-flight reads.
pub fn ldsm_barriers(src: &str) -> Cow<'_, str> {
    const LDSM_BARRIER: &str = "simdgroup_barrier(mem_flags::mem_threadgroup)";
    const LDSM_BARRIER_DEVICE: &str =
        "simdgroup_barrier(mem_flags::mem_device | mem_flags::mem_threadgroup)";
    if !contains(src, LDSM_BARRIER) {
        return Cow::Borrowed(src);
    }
    Cow::Owned(src.replace(LDSM_BARRIER, LDSM_BARRIER_DEVICE))
}

/// dmsh_rewrite.raw_cache_by_value (nxnative 12809b7d): copy the 10 or 12 caller-owned cache words
/// (`thread uint& _N`) of a two-entry raw global memory helper to local uints on entry and write them
/// back before every return (and at the end of a void helper). `dmsh_raw_base*` is left untouched.
pub fn raw_cache_by_value(src: &str) -> Cow<'_, str> {
    static HELPER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?m)^(int|uint|float|void) (\w+)\(([^)\n]*\b(?:const )?device \w+& \w+(?:, (?:const )?device \w+& \w+)*(?:, thread uint& _\d+){10,12}[^)\n]*)\)\n\{\n",
        )
        .expect("static regex")
    });
    static REF_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"thread uint& (_\d+)").expect("static regex")
    });
    static RET_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^(\s+)return\b").expect("static regex")
    });

    if !contains(src, "dmsh_raw_find(") {
        return Cow::Borrowed(src);
    }
    let mut out = String::new();
    let mut pos = 0usize;
    let mut changed = false;
    for caps in HELPER.captures_iter(src) {
        let m = caps.get(0).unwrap();
        let ret_ty = &caps[1];
        let fn_name = &caps[2];
        let params = &caps[3];
        if fn_name.starts_with("dmsh_raw_base") || m.start() < pos {
            continue;
        }
        let Some(rel_end) = src[m.end()..].find("\n}\n") else {
            continue;
        };
        let end = m.end() + rel_end + 1;
        let body = &src[m.end()..end];
        if !contains(body, "dmsh_raw_find(") {
            continue;
        }
        let refs: Vec<&str> = REF_RE
            .captures_iter(params)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        if refs.len() != 10 && refs.len() != 12 {
            continue;
        }
        let mut head = m.as_str().to_string();
        for &r in &refs {
            let needle = format!("thread uint& {r}");
            let mut h = String::with_capacity(head.len() + 8);
            let hb = head.as_bytes();
            let nb = needle.as_bytes();
            let mut i = 0;
            let mut at = 0;
            while let Some(p) = find_b(hb, nb, i) {
                let after = p + nb.len();
                if after < hb.len() && is_word(hb[after]) {
                    i = p + 1;
                    continue;
                }
                h.push_str(&head[at..p]);
                h.push_str("thread uint& p");
                h.push_str(r);
                at = after;
                i = after;
            }
            h.push_str(&head[at..]);
            head = h;
        }
        let back: String = refs
            .iter()
            .map(|r| format!("p{r} = {r};"))
            .collect::<Vec<_>>()
            .join(" ");
        let mut new_body = RET_RE
            .replace_all(body, |c: &regex::Captures| {
                let ind = &c[1];
                format!("{ind}{back}\n{ind}return")
            })
            .into_owned();
        if ret_ty == "void" {
            let last_nonempty = new_body.lines().map(str::trim).rfind(|s| !s.is_empty());
            if !matches!(last_nonempty, Some(s) if s.starts_with("return")) {
                new_body.push_str("    ");
                new_body.push_str(&back);
                new_body.push('\n');
            }
        }
        out.push_str(&src[pos..m.start()]);
        out.push_str(&head);
        for &r in &refs {
            out.push_str("    uint ");
            out.push_str(r);
            out.push_str(" = p");
            out.push_str(r);
            out.push_str(";\n");
        }
        out.push_str(&new_body);
        pos = end;
        changed = true;
    }
    if !changed {
        return Cow::Borrowed(src);
    }
    out.push_str(&src[pos..]);
    Cow::Owned(out)
}

/// dmsh_rewrite.sparse_storage_inline (nxnative fed17fe7, updated in 12809b7d): the translator's sized sparse storage helpers
/// (`dmsh_sparse_storage_load` / `_store` / `_address`) written plain `static` (or `always_inline` on `ms`), and gated behind
/// `dm_sparse_off` (`abi.SPARSE_OFF_FC`).
pub fn sparse_storage_inline<'a>(src: &'a str, stage: &str) -> Cow<'a, str> {
    static HELPER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"\nstatic(?: inline __attribute__\(\(always_inline\)\))?\n(\w+ dmsh_sparse_storage_(load|store|address)\(([^)]*)\)\n\{\n)",
        )
        .expect("static regex")
    });
    if !contains(src, "dmsh_sparse_storage_") {
        return Cow::Borrowed(src);
    }
    let attr = if stage == "ms" {
        " inline __attribute__((always_inline))"
    } else {
        ""
    };
    let mut out = String::with_capacity(src.len() + 256);
    let mut pos = 0usize;
    for caps in HELPER.captures_iter(src) {
        let m = caps.get(0).unwrap();
        let head = &caps[1];
        let kind = &caps[2];
        let params = &caps[3];
        out.push_str(&src[pos..m.start()]);
        out.push_str("\nstatic");
        out.push_str(attr);
        out.push('\n');
        out.push_str(head);
        let tail = &src[m.end()..];
        let probe_len = tail
            .char_indices()
            .nth(28)
            .map(|(i, _)| i)
            .unwrap_or(tail.len());
        if !tail[..probe_len]
            .trim_start()
            .starts_with("if (!dm_sparse_live)")
        {
            match kind {
                "load" => {
                    let parts: Vec<&str> = params.split(',').map(str::trim).collect();
                    let ret = if parts.len() >= 4 {
                        parts
                            .last()
                            .and_then(|p| p.split_whitespace().last())
                            .unwrap_or("0u")
                    } else {
                        "0u"
                    };
                    out.push_str("    if (!dm_sparse_live) return ");
                    out.push_str(ret);
                    out.push_str(";\n");
                }
                "store" => {
                    out.push_str("    if (!dm_sparse_live) return;\n");
                }
                _ => {
                    out.push_str("    if (!dm_sparse_live) return 0ul;\n");
                }
            }
        }
        pos = m.end();
    }
    out.push_str(&src[pos..]);
    if !contains(&out, "dm_sparse_off")
        && let Some(u) = out.find("using namespace metal;")
        && let Some(nl) = out[u..].find('\n')
    {
        let k = u + nl + 1;
        out.insert_str(k, t::SPARSE_LIVE_FC);
    }
    if out == src {
        Cow::Borrowed(src)
    } else {
        Cow::Owned(out)
    }
}

fn pure_shuffle_arg(expr: &str) -> bool {
    static CALL_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b([A-Za-z_]\w*)\s*(?:<[A-Za-z0-9_ ,]+>)?\s*\(").expect("static regex")
    });
    const PURE_CALLS: &[&str] = &[
        "int",
        "uint",
        "short",
        "ushort",
        "char",
        "uchar",
        "long",
        "ulong",
        "bool",
        "as_type",
        "static_cast",
    ];
    let b = expr.as_bytes();
    for i in 0..b.len() {
        match b[i] {
            b'=' => {
                let prev_ok = i > 0 && matches!(b[i - 1], b'=' | b'!' | b'<' | b'>');
                let next_ok = i + 1 < b.len() && b[i + 1] == b'=';
                if !prev_ok && !next_ok {
                    return false;
                }
            }
            b'+' if i + 1 < b.len() && b[i + 1] == b'+' => return false,
            b'-' if i + 1 < b.len() && b[i + 1] == b'-' => return false,
            _ => {}
        }
    }
    CALL_RE
        .captures_iter(expr)
        .all(|c| PURE_CALLS.contains(&&c[1]))
}

/// dmsh_rewrite.const_subgroup_shuffle (nxnative 12809b7d): fold `spvSubgroupShuffle*(C, lane)` and
/// `spvSubgroupBroadcast*(C[, lane])` to `C` for compile-time scalar literals `C` and side-effect-free lane expressions.
pub fn const_subgroup_shuffle(src: &str) -> Cow<'_, str> {
    static CALL_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\bspvSubgroup(?:Shuffle(?:Xor|Up|Down)?|Broadcast(?:First)?)\(")
            .expect("static regex")
    });
    static LITERAL_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^(?:\(\s*-(?:0[xX][0-9a-fA-F]+|\d+(?:\.\d*)?(?:[eE][-+]?\d+)?[fhFH]?)(?:[uU][lL]?|[lL][uU]?)?\s*\)|-?(?:\d+\.\d*|\.\d+)(?:[eE][-+]?\d+)?[fhFH]?|-?\d+[eE][-+]?\d+[fhFH]?|-?0[xX](?:[0-9a-fA-F]+\.[0-9a-fA-F]*|\.[0-9a-fA-F]+|[0-9a-fA-F]+)[pP][-+]?\d+[fhFH]?|-?(?:0[xX][0-9a-fA-F]+|\d+)(?:[uU][lL]?|[lL][uU]?)?|true|false)$",
        )
        .expect("static regex")
    });
    if !contains(src, "spvSubgroup") {
        return Cow::Borrowed(src);
    }
    let b = src.as_bytes();
    let n = b.len();
    let mut out = String::new();
    let mut pos = 0usize;
    let mut changed = false;
    for m in CALL_RE.find_iter(src) {
        if m.start() < pos {
            continue;
        }
        let mut depth = 1usize;
        let mut args: Vec<&str> = Vec::new();
        let mut arg_start = m.end();
        let mut i = m.end();
        while depth > 0 && i < n {
            match b[i] {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        args.push(src[arg_start..i].trim());
                    }
                }
                b',' if depth == 1 => {
                    args.push(src[arg_start..i].trim());
                    arg_start = i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        if depth != 0 {
            continue;
        }
        let unary = m.as_str().ends_with("BroadcastFirst(");
        if args.len() != if unary { 1 } else { 2 } {
            continue;
        }
        let val = args[0];
        if !LITERAL_RE.is_match(val) {
            continue;
        }
        if !unary && !pure_shuffle_arg(args[1]) {
            continue;
        }
        out.push_str(&src[pos..m.start()]);
        if val.starts_with('-') {
            out.push('(');
            out.push_str(val);
            out.push(')');
        } else {
            out.push_str(val);
        }
        pos = i;
        changed = true;
    }
    if !changed {
        return Cow::Borrowed(src);
    }
    out.push_str(&src[pos..]);
    Cow::Owned(out)
}

/// dmsh_rewrite.mesh_subgroup_noinline: SPIRV-Cross's helpers that take a subgroup input (`gl_Subgroup*`) out of line in a mesh shader (Apple's mesh backend crashes inlining them),
/// and every `thread T& gl_Subgroup*` parameter passed by value (out of line, the backend reads the lane ID through the reference as one value for the whole SIMD group).
pub fn mesh_subgroup_noinline(src: &str) -> Cow<'_, str> {
    // MESH_SUBGROUP_HELPER `(?m)^static inline __attribute__\(\(always_inline\)\)(?=\n\w+ \w+\([^\n]*\bgl_Subgroup\w*\b)`: the look-ahead is the group after the prefix,
    // kept as it is (its text holds no line start, so no other match can begin inside it)
    static HELPER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?m)^static inline __attribute__\(\(always_inline\)\)(\n\w+ \w+\([^\n]*\bgl_Subgroup)",
        )
        .expect("static regex")
    });
    static REF: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\bthread (\w+)& (gl_Subgroup\w+)\b").expect("static regex")
    });
    let a = HELPER.replace_all(src, "static __attribute__((noinline))$1");
    match REF.replace_all(&a, "$1 $2") {
        Cow::Owned(o) => Cow::Owned(o),
        Cow::Borrowed(_) => match a {
            Cow::Owned(o) => Cow::Owned(o),
            Cow::Borrowed(_) => Cow::Borrowed(src),
        },
    }
}

/// dmsh_rewrite.storage_subword_msl (nxnative fdbc3d0d): preserve byte and half-word alignment
/// in bounded storage stores lowered to read/modify/CAS loops on 32-bit words.
pub fn storage_subword_msl(src: &str) -> Cow<'_, str> {
    if !contains(src, "dmsh_sparse_storage_load") || !contains(src, "insert_bits") {
        return Cow::Borrowed(src);
    }
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(concat!(
            r"(?m)^(?P<i> *)uint (?P<word>_\d+) = uint\(int\(uint\((?P<offset>\w+)\) >> uint\(2\)\)\);\n",
            r"(?P<i2> *)int (?P<lane>_\d+) = (?P<offset2>\w+) & 3;\n",
            // the shift plain or wrapped (`finish::spv::wrap_signed_integers`)
            r"(?P<i3> *)int (?P<shift>_\d+) = (?:int\(uint\()?(?P<lane2>_\d+)(?:\) << uint\(3\)\)| << 3);\n",
            r"(?P<i4> *)bool (?P<again>_\d+);\n",
            r"(?P<i5> *)do\n",
            r"(?P<i6> *)\{\n",
            r"(?P<i7> *)    int (?P<index>_\d+) = int\((?P<word2>_\d+)\);\n",
            r"(?P<i8> *)    bool (?P<valid>_\d+) = \(uint\((?P<index2>_\d+)\) (?P<lower>\+ [^;\n]+)\) < (?P<upper>[^;\n]+);\n",
            r"(?P<i9> *)    float (?P<old>_\d+) = as_type<float>\(dmsh_sparse_storage_load\((?P<valid2>_\d+), uint\((?P<index3>_\d+)\), ",
            r"(?P<meta>[^,\n]+), (?P<valid3>_\d+) \? (?P<buf>[^?\n]+?)\[(?P<valid4>_\d+) \? (?P<index4>_\d+) : 0\] : 0u\)\);\n",
            r"(?P<i10> *)    int (?P<new>_\d+) = int\(insert_bits\(as_type<uint>\((?P<old2>_\d+)\), uint\((?P<value>\w+)\), uint\((?P<shift2>_\d+)\), (?P<bits>8|16)u\)\);\n",
            r"(?P<i11> *)    int (?P<swapindex>_\d+) = int\((?P<word3>_\d+)\);\n",
            r"(?P<i12> *)    bool (?P<swapvalid>_\d+) = \(uint\((?P<swapindex2>_\d+)\) (?P<lower2>\+ [^;\n]+)\) < (?P<upper2>[^;\n]+);\n",
            r"(?P<i13> *)    uint (?P<want>_\d+) = as_type<uint>\((?P<old3>_\d+)\);\n",
            r"(?P<i14> *)    uint (?P<replacement>_\d+) = uint\((?P<new2>_\d+)\);\n",
            r"(?P<i15> *)    uint (?P<result>_\d+);\n",
            r"(?P<i16> *)    if \((?P<swapvalid2>_\d+)\)\s*\{\s*",
            r"uint (?P<seen>_\d+);\s*do\s*\{\s*(?P<seen2>_\d+) = (?P<want2>_\d+);\s*\} while \(",
            r"!atomic_compare_exchange_weak_explicit\(\(device atomic_uint\*\)&(?P<buf2>[^?\n]+?)\[(?P<swapvalid3>_\d+) \? (?P<swapindex3>_\d+) : 0\], ",
            r"&(?P<seen3>_\d+), (?P<replacement2>_\d+), memory_order_relaxed, memory_order_relaxed\) && (?P<seen4>_\d+) == (?P<want3>_\d+)\);\s*",
            r"(?P<result2>_\d+) = (?P<seen5>_\d+);\s*\}\s*else\s*\{\s*",
            r"ulong (?P<address>_\d+) = dmsh_sparse_storage_address\(uint\((?P<swapindex4>_\d+)\), (?P<meta2>[^,\n]+)\);\s*",
            r"uint (?P<fallback>_\d+);\s*if \((?P<address2>_\d+) != 0ul\)\s*\{\s*",
            r"uint (?P<sparse_seen>_\d+);\s*do\s*\{\s*(?P<sparse_seen2>_\d+) = (?P<want4>_\d+);\s*\} while \(",
            r"!atomic_compare_exchange_weak_explicit\(\(device atomic_uint\*\)\(reinterpret_cast<device uint\*>\((?P<address3>_\d+)\)\), ",
            r"&(?P<sparse_seen3>_\d+), (?P<replacement3>_\d+), memory_order_relaxed, memory_order_relaxed\) && (?P<sparse_seen4>_\d+) == (?P<want5>_\d+)\);\s*",
            r"(?P<fallback2>_\d+) = (?P<sparse_seen5>_\d+);\s*\}\s*else\s*\{\s*(?P<fallback3>_\d+) = 0u;\s*\}\s*(?P<result3>_\d+) = (?P<fallback4>_\d+);\s*\}\n",
            r"(?P<i17> *)    uint (?P<found>_\d+) = (?P<result4>_\d+);\n",
            r"(?P<i18> *)    (?P<again2>_\d+) = int\((?P<found2>_\d+)\) != as_type<int>\((?P<old4>_\d+)\);\n",
            r"(?P<i19> *)\} while \((?P<again3>_\d+)\);",
        ))
        .expect("static regex")
    });
    let mut out = String::new();
    let mut pos = 0usize;
    let mut changed = false;
    let mut need_ushort_typedef = false;
    for cap in RE.captures_iter(src) {
        let m = cap.get(0).unwrap();
        // Check Python's lookahead `(?=\n\})`
        if !src[m.end()..].starts_with("\n}") {
            continue;
        }
        let i = &cap["i"];
        let indent_ok = [
            "i2", "i3", "i4", "i5", "i6", "i7", "i8", "i9", "i10", "i11", "i12", "i13", "i14",
            "i15", "i16", "i17", "i18", "i19",
        ]
        .iter()
        .all(|k| &cap[*k] == i);
        let same = |a: &str, b: &str| cap[a] == cap[b];
        if !indent_ok
            || !same("offset", "offset2")
            || !same("lane", "lane2")
            || !same("word", "word2")
            || !same("word", "word3")
            || !same("index", "index2")
            || !same("index", "index3")
            || !same("index", "index4")
            || !same("valid", "valid2")
            || !same("valid", "valid3")
            || !same("valid", "valid4")
            || !same("old", "old2")
            || !same("old", "old3")
            || !same("old", "old4")
            || !same("shift", "shift2")
            || !same("new", "new2")
            || !same("swapindex", "swapindex2")
            || !same("swapindex", "swapindex3")
            || !same("swapindex", "swapindex4")
            || !same("swapvalid", "swapvalid2")
            || !same("swapvalid", "swapvalid3")
            || !same("lower", "lower2")
            || !same("upper", "upper2")
            || !same("buf", "buf2")
            || !same("meta", "meta2")
            || !same("want", "want2")
            || !same("want", "want3")
            || !same("want", "want4")
            || !same("want", "want5")
            || !same("replacement", "replacement2")
            || !same("replacement", "replacement3")
            || !same("result", "result2")
            || !same("result", "result3")
            || !same("result", "result4")
            || !same("seen", "seen2")
            || !same("seen", "seen3")
            || !same("seen", "seen4")
            || !same("seen", "seen5")
            || !same("address", "address2")
            || !same("address", "address3")
            || !same("fallback", "fallback2")
            || !same("fallback", "fallback3")
            || !same("fallback", "fallback4")
            || !same("sparse_seen", "sparse_seen2")
            || !same("sparse_seen", "sparse_seen3")
            || !same("sparse_seen", "sparse_seen4")
            || !same("sparse_seen", "sparse_seen5")
            || !same("found", "found2")
            || !same("again", "again2")
            || !same("again", "again3")
        {
            continue;
        }
        let typ = if &cap["bits"] == "8" {
            "uchar"
        } else {
            need_ushort_typedef = true;
            "dm_storage_ushort"
        };
        let offset = &cap["offset"];
        let word = &cap["word"];
        let address = &cap["address"];
        let lower = &cap["lower"];
        let upper = &cap["upper"];
        let buf = &cap["buf"];
        let meta = &cap["meta"];
        let value = &cap["value"];
        out.push_str(&src[pos..m.start()]);
        out.push_str(&format!(
            "{i}{{\n\
{i}    uint {word} = uint({offset}) >> 2u;\n\
{i}    ulong {address};\n\
{i}    if ({word} {lower} < {upper})\n\
{i}        {address} = reinterpret_cast<ulong>(&{buf}[0]) + uint({offset});\n\
{i}    else {{\n\
{i}        {address} = dmsh_sparse_storage_address({word}, {meta});\n\
{i}        if ({address}) {address} += uint({offset}) & 3u;\n\
{i}    }}\n\
{i}    if ({address}) *reinterpret_cast<device {typ}*>({address}) = {typ}({value});\n\
{i}}}"
        ));
        pos = m.end();
        changed = true;
    }
    if !changed {
        return Cow::Borrowed(src);
    }
    out.push_str(&src[pos..]);
    if need_ushort_typedef && let Some(idx) = out.find("using namespace metal;\n") {
        let ins = idx + "using namespace metal;\n".len();
        out.insert_str(
            ins,
            "typedef ushort __attribute__((may_alias)) dm_storage_ushort;\n",
        );
    }
    Cow::Owned(out)
}
