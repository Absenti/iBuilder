//! SPIR-V words: `struct.unpack('<%dI')` and back, an instruction's string operand (`OpName`'s literal), and the dead code an entry point taken out leaves.

use std::collections::{HashMap, HashSet};

/// `struct.unpack(f'<{len(data) // 4}I', data)`: the caller checks `len % 4` first (the Python's `struct.error`)
pub fn words(data: &[u8]) -> Vec<u32> {
    data.as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect()
}

/// `struct.pack(f'<{len(w)}I', *w)`
pub fn bytes(w: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(w.len() * 4);
    for x in w {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

/// `struct.pack(f'<{n}I', *w).split(b'\0')[0]`: the literal string a run of words holds, up to its first NUL
pub fn literal(w: &[u32]) -> Vec<u8> {
    let b = bytes(w);
    match b.iter().position(|&c| c == 0) {
        Some(z) => b[..z].to_vec(),
        None => b,
    }
}

/// The words of a NUL-terminated string padded to whole words, as SPIR-V stores a literal
pub fn string_words(s: &[u8]) -> Vec<u32> {
    let mut b = s.to_vec();
    b.push(0);
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    words(&b)
}

/// What `spirv-opt --eliminate-dead-functions --eliminate-dead-variables` does to a module `vk::only_entry` cut down to one entry point (the phone has no spirv-opt):
/// the functions no entry point calls go, then the module-scope variables nothing left uses, each with its names and decorations. Without it SPIRV-Cross still writes
/// the globals of the other entry points' functions (a fragment output at the location of a vertex output). `words` is a well-formed module.
pub fn drop_dead(words: &[u32]) -> Vec<u32> {
    const NAME: u32 = 5;
    const MEMBER_NAME: u32 = 6;
    const ENTRY_POINT: u32 = 15;
    const FUNCTION: u32 = 54;
    const PARAMETER: u32 = 55;
    const FUNCTION_END: u32 = 56;
    const CALL: u32 = 57;
    const VARIABLE: u32 = 59;
    const LABEL: u32 = 248;
    let mut ins: Vec<&[u32]> = Vec::new();
    let mut at = 5;
    while at < words.len() {
        let n = ((words[at] >> 16) as usize).clamp(1, words.len() - at);
        ins.push(&words[at..at + n]);
        at += n;
    }
    let w = |i: &[u32], k: usize| i.get(k).copied().unwrap_or(0);
    let op = |i: &[u32]| i[0] & 0xffff;
    // names and decorations, by their first operand
    let about = |o: u32| matches!(o, NAME | MEMBER_NAME | 71..=75 | 332 | 5632 | 5633);

    // the function each instruction belongs to (0: the module's scope), the types and the calls
    let mut owner = Vec::with_capacity(ins.len());
    let mut types = HashSet::new();
    let mut calls: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut current = 0;
    for i in &ins {
        if op(i) == FUNCTION {
            current = w(i, 2);
        }
        owner.push(current);
        match op(i) {
            19..=39 => {
                types.insert(w(i, 1));
            }
            CALL => calls.entry(current).or_default().push(w(i, 3)),
            FUNCTION_END => current = 0,
            _ => {}
        }
    }
    let mut live = HashSet::new();
    let mut todo: Vec<u32> = ins
        .iter()
        .filter(|i| op(i) == ENTRY_POINT)
        .map(|i| w(i, 2))
        .collect();
    while let Some(f) = todo.pop() {
        if live.insert(f) {
            todo.extend(calls.get(&f).into_iter().flatten());
        }
    }
    let dead_code = |k: usize| owner[k] != 0 && !live.contains(&owner[k]);
    let mut dead = HashSet::new();
    for (k, i) in ins.iter().enumerate() {
        if !dead_code(k) {
            continue;
        }
        let id = match op(i) {
            FUNCTION | PARAMETER => w(i, 2),
            LABEL => w(i, 1),
            // a result: the first operand is its type
            _ if types.contains(&w(i, 1)) => w(i, 2),
            _ => continue,
        };
        dead.insert(id);
    }

    // a variable nothing uses goes, and with it what only its initializer used
    loop {
        let mut used = HashSet::new();
        for (k, i) in ins.iter().enumerate() {
            if !dead_code(k) && !(op(i) == VARIABLE && dead.contains(&w(i, 2))) {
                used_ids(i, &mut used);
            }
        }
        let before = dead.len();
        for (k, i) in ins.iter().enumerate() {
            if op(i) == VARIABLE && owner[k] == 0 && !used.contains(&w(i, 2)) {
                dead.insert(w(i, 2));
            }
        }
        if dead.len() == before {
            break;
        }
    }

    let mut out = words[..5.min(words.len())].to_vec();
    for (k, i) in ins.iter().enumerate() {
        let gone = dead_code(k)
            || (op(i) == VARIABLE && dead.contains(&w(i, 2)))
            || (about(op(i)) && dead.contains(&w(i, 1)));
        if !gone {
            out.extend_from_slice(i);
        }
    }
    out
}

/// The operands of one instruction that can name a variable, into `used`: the literals and result ids are left out where the opcode has them, so that a literal equal
/// to a variable's id does not keep it. An opcode not listed counts every operand (which only ever keeps a variable).
fn used_ids(i: &[u32], used: &mut HashSet<u32>) {
    let mut take = |from: usize, to: usize| {
        if let Some(words) = i.get(from..to.min(i.len())) {
            used.extend(words.iter().copied());
        }
    };
    let all = usize::MAX;
    match i[0] & 0xffff {
        // debug, preamble, types, constants, a function's frame, annotations, control flow that takes no pointer
        2..=8 | 10 | 11 | 14 | 16 | 17 | 19..=46 | 48..=52 | 54..=56 | 71..=75 => {}
        246..=250 | 252 | 253 | 255 | 317 | 330..=332 | 5632 | 5633 => {}
        // OpImageTexelPointer takes the image variable; the other image instructions take loaded images
        60 => take(3, 4),
        86..=107 | 305..=320 => {}
        // OpEntryPoint: the interface, after the name
        15 => {
            let end = i
                .iter()
                .skip(3)
                .position(|w| w.to_le_bytes().contains(&0))
                .map_or(i.len(), |p| 3 + p + 1);
            take(end, all);
        }
        // OpVariable: its initializer
        59 => take(4, all),
        // OpLoad, OpArrayLength, OpCompositeExtract: one operand, then literals
        61 | 68 | 81 => take(3, 4),
        62 | 63 => take(1, 3),
        64 => take(1, 4),
        79 | 82 => take(3, 5),
        251 => take(1, 2),
        // OpExtInst: the instruction number is a literal
        12 => {
            take(3, 4);
            take(5, all);
        }
        _ => take(1, all),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dead entry's function, output and names go, and so does a variable whose id only a literal of the kept code repeats.
    #[test]
    fn dead_functions_and_variables_go() {
        let i = |op: u32, operands: &[u32]| -> Vec<u32> {
            let mut v = vec![((operands.len() as u32 + 1) << 16) | op];
            v.extend_from_slice(operands);
            v
        };
        let module = |parts: &[Vec<u32>]| -> Vec<u32> {
            [vec![0x0723_0203, 0x0001_0000, 0, 30, 0], parts.concat()].concat()
        };
        let main = string_words(b"main");
        let entry: Vec<u32> = [&[4, 20][..], &main, &[8]].concat();
        let head = [
            i(15, &entry),
            i(5, &[8, 0x6B]),
            i(5, &[9, 0x6C]),
            i(71, &[9, 30, 0]),
            // %1 void, %2 fn, %3 float, %4 vec4, %5 pointer, %10 constant
            i(19, &[1]),
            i(33, &[2, 1]),
            i(22, &[3, 32]),
            i(23, &[4, 3, 4]),
            i(32, &[5, 3, 4]),
            i(43, &[3, 10, 0]),
            i(59, &[5, 8, 3]),
            i(59, &[5, 9, 3]),
        ];
        let kept = [
            i(54, &[1, 20, 0, 2]),
            i(248, &[21]),
            i(61, &[4, 22, 8]),
            // the literal index 9 is not a use of variable %9
            i(81, &[3, 23, 22, 9]),
            i(253, &[]),
            i(56, &[]),
        ];
        let gone = [
            i(54, &[1, 24, 0, 2]),
            i(248, &[25]),
            i(62, &[9, 10]),
            i(253, &[]),
            i(56, &[]),
        ];
        let input = module(&[head.to_vec(), kept.to_vec(), gone.to_vec()].concat());
        let mut want = head.to_vec();
        want.remove(11); // OpVariable %9
        want.remove(3); // its decoration
        want.remove(2); // its name
        assert_eq!(drop_dead(&input), module(&[want, kept.to_vec()].concat()));
    }

    #[test]
    fn literal_round_trip() {
        let w = string_words(b"main");
        assert_eq!(w.len(), 2);
        assert_eq!(literal(&w), b"main");
        assert_eq!(literal(&string_words(b"abc")), b"abc");
    }
}
