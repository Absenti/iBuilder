#!/usr/bin/env python3
"""Writes tests/data/games/sync154-* : synthetic games for what nxnative 100a5f2 (NX2Apple v1.5.4)
added or changed in shader_split.py, split by the UPSTREAM 100a5f2 engine's own `shader_split.py`
(J=2), every byte generated deterministically here.

  PYTHONDONTWRITEBYTECODE=1 DM_YAZ0_NATIVE=0 <python 3.14 with lz4> -I gen_sync154.py <upstream 100a5f2> <crate folder>
"""
import base64, hashlib, io, json, lzma, os, shutil, struct, subprocess, sys, tempfile, zipfile, zlib
from compression import zstd
import lz4.block

engine, crate = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
out_root = crate + '/tests/data/games'
GAME = '0100TESTTEST0000'
GAME_TSV = f'title_id\t{GAME}\nshader_groups\t/Data/=data /Content/=content\nshader_note\tsynthetic game\n'
PORT_LINE2 = '# column 5 records where each key first appears, a copy in the game before one in an add-on; no PC shader pairing supplied\n'
CTL, GFX, CS, GLSLC = bytes.fromhex('34127698'), bytes.fromhex('78563412'), bytes.fromhex('79563412'), bytes.fromhex('91688619')
SPH = {'vs': 1, 'hs': 2, 'ds': 3, 'gs': 4, 'ps': 5}
STAGES = ['vs', 'hs', 'ds', 'gs', 'ps', 'cs']
u16, u32, u64 = (lambda v: struct.pack('<H', v)), (lambda v: struct.pack('<I', v)), (lambda v: struct.pack('<Q', v))
def sha(b): return hashlib.sha256(b).hexdigest()

sys.path.insert(0, engine + '/dm/tools')
sys.path.insert(0, engine + '/dm/gfx/tools')
import drp as up_drp
import halley_pack as up_halley
import rpf6 as up_rpf6
import ttdat as up_ttdat


class Rng:
    def __init__(self, s): self.s = s or 1
    def u64(self):
        x = self.s; x ^= x >> 12; x ^= (x << 25) & (2**64 - 1); x ^= x >> 27; self.s = x
        return (x * 0x2545F4914F6CDD1D) & (2**64 - 1)
    def bytes(self, n): return bytes(self.u64() >> 56 for _ in range(n))


MAGICS = (CTL, GLSLC, GFX, CS, b'\x28\xb5\x2f\xfd', b'BTCD', b'BNSH', b'BAHS', b'MGFX', b'HNSH', b'SLCT', b'NVNsh', b'Ninty',
          b'NXVS', b'NXFS', b'NXCS', b'NXGS', b'NXHS', b'NXDS', b'ZCTT', b'RAHS', b'Yaz0', b'SARC', b'PACx', b'NSGZ', b'UNIS',
          b'GPUC', b'#EMZ', b'VFS2', b'VFS3', b'SHAD', b'HSPK', b'DMPA', b'DMXM', b'HCPS', b'xbc1', b'scim', b'\x33\xaa\xfb\x57',
          b'\xc1\x83\x2a\x9e', b'BMSG', b'VSH\x05', b'FSH\x05', b'RSC0', b'PK\x03\x04', b'RDHS', b'spel2', b'HBH1', b'SLLZ',
          b'PARC', b'BPAK', b'IDCL', b'IGA\x1a', b'DNBC', b'VPAK', b'\0\0\0\0\0\0')


def clean(b):
    b = bytearray(b)
    for m in MAGICS:
        i = b.find(m)
        while i >= 0: b[i] ^= 0x55; i = b.find(m, i + 1)
    return bytes(b)


def program(st, seed, nctl=0x880, ncode=None):
    r = Rng(seed * 7919 + 13)
    code = bytearray(CS if st == 'cs' else GFX) + clean(r.bytes(0x2c))
    if st != 'cs':
        sph = bytearray(clean(r.bytes(0x50)))
        struct.pack_into('<I', sph, 0, (SPH[st] << 10) | 1 | (0x40 if st == 'vs' else 0x20))
        if st == 'ps': sph[0x18] = 1 << (seed % 4)
        code += sph
    code += clean(r.bytes((ncode or 0x40 + 8 * (seed % 5) + len(code)) - len(code)))
    ctl = bytearray(clean(r.bytes(nctl))); ctl[:4] = CTL
    struct.pack_into('<I', ctl, 0x20, nctl); struct.pack_into('<I', ctl, 0x704, len(code))
    ctl[0x748:0x758] = bytes(16)
    if st == 'cs': struct.pack_into('<3I', ctl, 0x748, 64, 1, 1); struct.pack_into('<I', ctl, 0x754, 0x100)
    return bytes(ctl), bytes(code)


def nvn2(st, seed, nctl=0xe0, ncode=0x100):
    r = Rng(seed * 104729 + 7)
    code = bytearray(clean(r.bytes(ncode)))
    if st in SPH:
        struct.pack_into('<I', code, 0, (SPH[st] << 10) | 1)
        if st == 'ps': code[0x18] = 1 << (seed % 4)
    ctl = bytearray(clean(r.bytes(nctl))); ctl[:8] = CTL + b'\xc9\0\0\0'
    struct.pack_into('<I', ctl, 0x30, nctl); struct.pack_into('<I', ctl, 0x44, len(code))
    ctl[0x56] = {'cs': 5, 'ts': 6, 'ms': 7}.get(st, 0)
    if st == 'cs': struct.pack_into('<3I', ctl, 0x58, 32, 1, 1)
    return bytes(ctl), bytes(code)


def glslc(stages, extra_meta=b''):
    d = bytearray(0x90 * (len(stages) + 1)); d[:4] = GLSLC; struct.pack_into('<I', d, 0x4c, len(stages))
    for i, (ctl, code) in enumerate(stages):
        at = len(d); d += ctl + code
        h = 0x90 + 0x90 * i; struct.pack_into('<III', d, h, len(ctl) + len(code), at, 0)
        struct.pack_into('<4I', d, h + 0x30, 0, len(ctl), len(code), len(ctl))
    d += extra_meta
    struct.pack_into('<I', d, 0x44, len(d))
    return bytes(d)


def bnsh(variations):
    d = bytearray(0x100); d[0:8] = b'BNSH\0\0\0\0'; d[0x60:0x64] = b'grsc'
    pvar = 0x100; d[0x7c:0x80] = u32(len(variations)); d[0x80:0x88] = u64(pvar)
    d += bytes(0x40 * len(variations))
    for v, stages in enumerate(variations):
        prog = len(d); d += bytes(0x50)
        d[pvar + 0x40 * v + 0x10:pvar + 0x40 * v + 0x18] = u64(prog)
        for st, (ctl, code) in stages.items():
            slot = 8 + 8 * STAGES.index(st)
            sc = len(d); d += bytes(0x20)
            pctl = len(d); d += ctl
            pcode = len(d); d += code
            d[sc + 8:sc + 0x20] = struct.pack('<QQII', pctl, pcode, len(code), len(ctl))
            d[prog + slot:prog + slot + 8] = u64(sc)
        d += bytes(-len(d) % 16)
    d[0x1c:0x20] = u32(len(d))
    return bytes(d)


def nso(text, ro=b''):
    h = bytearray(0x100); h[:4] = b'NSO0'
    t_end = (len(text) + 0xfff) & ~0xfff
    r_end = t_end + ((len(ro) + 0xfff) & ~0xfff)
    segs = [(0x100, 0, len(text)), (0x100 + len(text), t_end, len(ro)), (0x100 + len(text) + len(ro), r_end, 0)]
    for i, (fo, mo, sz) in enumerate(segs):
        h[0x10 + 0x10 * i:0x1c + 0x10 * i] = struct.pack('<III', fo, mo, sz)
    return bytes(h) + text + ro


def make_game(name, files, main_text=None, main_ro=b''):
    g = f'{out_root}/{name}'; shutil.rmtree(g, ignore_errors=True); os.makedirs(g + '/RomFS')
    for p, b in files.items():
        os.makedirs(os.path.dirname(f'{g}/RomFS/{p}'), exist_ok=True); open(f'{g}/RomFS/{p}', 'wb').write(b)
    if main_text is None:
        main_text = clean(Rng(9).bytes(0x1200))
    open(g + '/main', 'wb').write(nso(main_text, main_ro))
    os.makedirs(f'{g}/profile/{GAME}'); open(f'{g}/profile/{GAME}/game.tsv', 'w').write(GAME_TSV)
    work = tempfile.mkdtemp(); os.makedirs(work + '/tables')
    tables = ['shader_map.tsv', 'shader_facts.tsv', 'shader_pairs.tsv', 'pso_pairs.tsv']
    env = dict(os.environ, DM_GAMES_DIR=g + '/profile', DM_GAMES_FIRST='1', DM_GAME=GAME, J='2', PYTHONDONTWRITEBYTECODE='1')
    env.pop('DM_OODLE_HOST', None); env.pop('DM_OODLE_MODULES', None)
    p = subprocess.run([sys.executable, '-I', engine + '/dm/gfx/tools/shader_split.py', g + '/RomFS', g + '/main', work + '/pkg'] + [f'{work}/tables/{t}' for t in tables],
                       env=env, capture_output=True, text=True)
    if p.returncode: sys.exit(f'{name}: Python split failed ({p.returncode}):\nSTDOUT:\n{p.stdout[-2000:]}\nSTDERR:\n{p.stderr[-2000:]}')
    log = [l.replace(g + '/RomFS', '@ROMFS@').replace(g, '@GAME@') for l in p.stdout.splitlines() if not l.startswith('progress')]
    expected = {}
    for sub in ('pkg', 'tables'):
        for fn in sorted(os.listdir(f'{work}/{sub}')):
            b = open(f'{work}/{sub}/{fn}', 'rb').read()
            if fn == 'shader_map.tsv':
                lines = b.decode().splitlines(keepends=True); lines[1] = PORT_LINE2; b = ''.join(lines).encode()
            expected[f'{sub}/{fn}'] = sha(b)
    n = sum(1 for l in open(f'{work}/tables/shader_map.tsv') if not l.startswith(('#', 'package\t')))
    json.dump({'shaders': n, 'files': expected, 'dlc': [], 'updates': [], 'log': log}, open(g + '/expected.json', 'w'), indent=1, sort_keys=True)
    shutil.rmtree(work)
    print(f'{name}: {n} shaders, {len(expected)} files')
    for l in log: print(' ', l)


S, N2 = program, nvn2


# ---- 1. DRP, GLSLCOBJ, HBH1, IGA v13, PARC v2 (+ main SLLZ), BPAK, HVP6, KTGL databin ----

def make_drp(entries):
    """entries: [(name, cat, kind, flags, raw_payload)]"""
    seed = (4 << 14) | 0x12345
    hdr = bytearray(0x60)
    struct.pack_into('>H', hdr, 0x16, len(entries))
    struct.pack_into('>I', hdr, 0x1c, seed)
    body = bytearray(hdr)
    for name, cat, kind, flags, raw in entries:
        eh = bytearray(0x60)
        nb = name.encode('latin-1')[:0x3f]
        eh[:len(nb)] = nb
        struct.pack_into('>HH', eh, 0x40, cat, kind)
        struct.pack_into('>HH', eh, 0x48, flags, 1)
        payload = zlib.compress(raw, 9) if flags == 1 else raw
        part = struct.pack('>I', len(raw)) + payload
        pad = (-len(part)) % 4
        struct.pack_into('>I', eh, 0x44, 0x60 + len(part) + pad)
        struct.pack_into('>I', eh, 0x50, len(part))
        body += eh + part + bytes(pad)
    # drp.decode is an involution (XOR stream seeded by word 7, leaving word 7 intact)
    return up_drp.decode(bytes(body))


def make_glslcobj(name, vs_pair, ps_pair):
    (vc, vk), (pc, pk) = vs_pair, ps_pair
    nb = name.encode() + b'\0'
    first = 24 + len(nb)
    v_ctl_at = first + 16 + len(vk)
    second = v_ctl_at + len(vc)
    p_ctl_at = second + 16 + len(pk)
    out = bytearray(struct.pack('<IIQQ', 2, len(nb), first, second) + nb)
    out += struct.pack('<4I', 0, len(vk), len(vc), v_ctl_at) + vk + vc
    out += struct.pack('<4I', 1, len(pk), len(pc), p_ctl_at) + pk + pc
    return bytes(out)


def make_hbh1(ctl, code):
    nxgl = bytearray(struct.pack('<4s5I8x', b'NXGL', 1, 0x20, len(code), 0x20 + len(code), len(ctl))) + code + ctl
    hdr = bytearray(0x40); hdr[:4] = b'HBH1'
    struct.pack_into('<2I', hdr, 0x24, 0x40, len(nxgl))
    return bytes(hdr + nxgl)


def make_iga(entries):
    """entries: [(virt_name, data, compress_lzma)]"""
    sector = 0x100
    count = len(entries)
    small_blocks = bytearray()
    payload = bytearray()
    entry_rows = []
    # Reserve space: 56 + toc_size rounded to sector
    # Pre-encode members
    encoded_members = []
    for vname, data, comp in entries:
        if not comp:
            encoded_members.append((vname, data, 0xf, 0, len(data)))
        else:
            # 1 or more 32 KiB blocks using raw LZMA1
            first_idx = len(small_blocks)
            mem_buf = bytearray()
            for off in range(0, len(data), 0x8000):
                chunk = data[off:off + 0x8000]
                filt = [{'id': lzma.FILTER_LZMA1, 'dict_size': 0x8000, 'lc': 3, 'lp': 0, 'pb': 2}]
                comp_data = lzma.compress(chunk, format=lzma.FORMAT_RAW, filters=filt)
                prop = (2 * 5 + 0) * 9 + 3
                blk = struct.pack('<IBI', len(comp_data), prop, 0x8000) + comp_data
                sec_off = len(mem_buf) // sector
                small_blocks.append(0x80 | sec_off)
                mem_buf += blk
                mem_buf += bytes((-len(mem_buf)) % sector)
            small_blocks.append(len(mem_buf) // sector)
            encoded_members.append((vname, bytes(mem_buf), 2, first_idx, len(data)))
    toc_size = count * 20 + len(small_blocks)
    data_base = ((56 + toc_size) + sector - 1) & ~(sector - 1)
    pad_toc = data_base - (56 + toc_size)
    toc = bytearray(count * 4)  # hashes
    cur_off = data_base
    for vname, blob, comp, first_idx, raw_len in encoded_members:
        info = (comp << 28) | first_idx
        toc += struct.pack('<IIII', cur_off, 0, raw_len, info)
        payload += blob
        pad = (-len(blob)) % sector
        payload += bytes(pad)
        cur_off += len(blob) + pad
    toc += small_blocks
    names_at = cur_off
    # Name table: count u32 offsets, then physical\0virtual\0
    ntab_offsets = bytearray(count * 4)
    ntab_strs = bytearray()
    for i, (vname, _, _, _, _) in enumerate(encoded_members):
        struct.pack_into('<I', ntab_offsets, i * 4, count * 4 + len(ntab_strs))
        ntab_strs += b'phys\0' + vname.encode() + b'\0'
    names = bytes(ntab_offsets + ntab_strs)
    # Header fields: offsets 8=toc_size,12=count,16=sector,20=0,24=0,28=large,32=medium,36=small,40=names_at,48=names_size
    hdr = bytearray(56)
    hdr[:8] = b'IGA\x1a\x0d\0\0\0'
    struct.pack_into('<IIII', hdr, 8, toc_size, count, sector, 0)
    struct.pack_into('<III', hdr, 28, 0, 0, len(small_blocks))
    struct.pack_into('<QI', hdr, 40, names_at, len(names))
    return bytes(hdr) + bytes(toc) + bytes(pad_toc) + bytes(payload) + names


def sllz_encode_literals(raw, big=False):
    """Valid SLLZ v1 stream using pure literal tokens (flag byte 0x00 every 8 bytes, obeying the quirk where the next flag byte precedes the 8th token)."""
    o = '>' if big else '<'
    body = bytearray()
    pos = 0
    bits = 0
    while pos < len(raw):
        if bits == 0:
            body.append(0)
            bits = 8
        bits -= 1
        if bits == 0:
            body.append(0)
            bits = 8
        body.append(raw[pos])
        pos += 1
    hdr = b'SLLZ' + bytes([1 if big else 0, 1]) + struct.pack(o + 'HII', 16, len(raw), 16 + len(body))
    return hdr + bytes(body)


def make_gsfx4(stages):
    hdr = bytearray(0x50); hdr[:5] = b'GSFX4'
    body = bytearray()
    for i, st_blob in enumerate(stages):
        start = 0x50 + len(body)
        struct.pack_into('<II', hdr, 0x30 + i * 8, start, len(st_blob))
        body += st_blob
    struct.pack_into('<I', hdr, 0x0c, 0x50 + len(body))
    return bytes(hdr + body)


def make_parc(members, big=False):
    """members: [(name, raw_bytes, compress_sllz)]"""
    o = '>' if big else '<'
    n = len(members)
    names_start = 32
    dir_table = names_start + n * 64
    file_table = dir_table
    data_start = file_table + n * 32
    names_buf = bytearray()
    ft_buf = bytearray()
    data_buf = bytearray()
    for nm, raw, comp in members:
        slot = bytearray(64)
        nb = nm.encode('latin-1')[:63]
        slot[:len(nb)] = nb
        names_buf += slot
        stored = sllz_encode_literals(raw, big=big) if comp else raw
        off = data_start + len(data_buf)
        flags = 0x80000000 if comp else 0
        ft_buf += struct.pack(o + 'IIIIII8x', flags, len(raw), len(stored), off & 0xffffffff, 0, (off >> 32) & 15)
        data_buf += stored
    hdr = b'PARC\x02' + bytes([1 if big else 0, 0, 0]) + struct.pack(o + 'I4xIIII', 0x20001, 0, dir_table, n, file_table)
    return hdr + bytes(names_buf) + bytes(ft_buf) + bytes(data_buf)


def make_bpak(members):
    """members: [(name, stage_id, ctl, code)]"""
    data = bytearray(struct.pack('<4s3I2I', b'BPAK', 1, 2, 1, len(members), 0))
    idx = bytearray()
    for name, sid, ctl, code in members:
        sbc = struct.pack('<4I', sid, len(ctl), len(code), 0) + code + ctl
        comp = lz4.block.compress(sbc, store_size=False)
        rel_off = len(data) - 24
        data += comp
        nb = name.encode()
        idx += struct.pack('<BI', 0, len(nb)) + nb + struct.pack('<2I8xQ', len(sbc), len(comp), rel_off)
    struct.pack_into('<I', data, 20, len(idx))
    return bytes(data + idx)


def lzo1x_encode_literals(raw):
    """Valid LZO1X stream encoding pure literals + EOF marker (0x11 0x00 0x00)."""
    assert len(raw) >= 4
    out = bytearray()
    n = len(raw)
    if n <= 238:
        out.append(n + 17)
    else:
        # First literal run > 238: emit 0x00 + (n - 18 - 0) via 255-run: actually t = 0 => len = 18 + ...
        # Simpler: first token byte = 17 + 4 = 21 (4 literals), then M4/literal? No, LZO1X literal run length t == 0:
        # At stream start: if *ip > 17 -> copy (*ip - 17) literals (up to 238). If *ip <= 17 -> literal run t = *ip; if t == 0: while (*ip == 0) t += 255; t += 15 + *ip; copy (t + 3) literals!
        t = n - 3 - 15
        out.append(0)
        while t > 255:
            out.append(0)
            t -= 255
        out.append(t)
    out += raw
    out += b'\x11\x00\x00'  # EOF marker (m_off == 1, t == 1)
    return bytes(out)


def make_hvp(entries):
    """entries: [(name, flags, stages_list)]"""
    names = bytearray()
    name_offs = []
    for nm, _, _ in entries:
        name_offs.append(len(names))
        names += nm.encode() + b'\0'
    index_end = 20 + len(names) + 28 * len(entries)
    data = bytearray()
    rows = bytearray()
    for (nm, flags, stages), noff in zip(entries, name_offs):
        body = bytearray(b'\x01\0\0\0SERZ') + clean(Rng(len(nm) + 5).bytes(16))
        for ctl, code in stages:
            body += struct.pack('<II', len(code), len(ctl)) + code + ctl
        raw = bytes(body)
        stored = lzo1x_encode_literals(raw) if flags == 1 else raw
        off = index_end + len(data)
        data += stored
        rows += struct.pack('<7I', 0, flags, 0, len(raw), noff, off, len(stored))
    hdr = struct.pack('<8sIII', b'\0\0\x06\0\0\0\0\0', len(entries), 0, len(names))
    return hdr + bytes(names) + bytes(rows) + bytes(data)


def make_databin(members, compact=False, align64k=False):
    """members: [(body_bytes, compress_zlib)]"""
    count = 1 + len(members)
    map_offset = 16 + count * 4
    start = 0x20
    table_end = start + map_offset
    rec_size = 24 if compact else 32
    # Record 0 = alias (size rec_size), records 1..count-1 = members
    ptrs = [table_end + i * rec_size for i in range(count)]
    idx = bytearray(struct.pack('<4I', count, map_offset, count, 0))
    for p in ptrs: idx += u32(p)
    idx += bytes(rec_size)  # record 0 alias
    payloads = bytearray()
    for body, comp in members:
        stored = zlib.compress(body, 9) if comp else body
        off = len(payloads)
        payloads += stored
        if compact:
            idx += struct.pack('<IIQII', 0, 0, off, len(body), len(stored))
        else:
            idx += struct.pack('<QII16x', off, len(body), len(stored))
    end = start + len(idx)
    pad = ((end + 0xffff) & ~0xffff) - end if align64k else 0
    hdr = struct.pack('<4I2I8x', 1, 0x18, 1, 0, start, len(idx))
    return hdr + bytes(idx) + bytes(pad) + bytes(payloads)


# Build sync154-archives1
drp_blob = make_drp([
    ('sh0', 0x1000, 0x02, 0, b'NSNX' + glslc([S('vs', 10), S('ps', 11)])),
    ('sh1', 0x1000, 0x18, 1, b'NSNX' + glslc([S('cs', 12)])),
    ('tex', 0x2000, 0x01, 0, b'NOTSH'),
])
glslcobj_blob = make_glslcobj('mboy_prog', S('vs', 13), S('ps', 14))
hbh1_vs = make_hbh1(*S('vs', 15))
hbh1_ps_zst = zstd.compress(make_hbh1(*S('ps', 16)))
iga_blob = make_iga([
    ('shaders\\a.igz', glslc([S('vs', 17), S('ps', 18)]), False),
    ('shaders/b.igz', glslc([S('cs', 19)]), True),
    ('textures/t.igz', b'ignored', False),
])
parc_le = make_parc([
    ('fx1.fxo', make_gsfx4([glslc([S('vs', 20)]), glslc([S('ps', 21)])]), True),
    ('c1.cso', glslc([S('cs', 22)]), False),
    ('note.txt', b'hello', False),
], big=False)
parc_be = make_parc([
    ('v1.vso', glslc([S('vs', 23)]), True),
], big=True)
main_sllz = clean(Rng(101).bytes(0x400)) + sllz_encode_literals(b'GSVS4' + glslc([S('vs', 24)])) + clean(Rng(102).bytes(0x200))
bpak_blob = make_bpak([
    ('s_vs.sbc', 0, *S('vs', 25)),
    ('s_ps.sbc', 1, *S('ps', 26)),
    ('s_cs.sbc', 5, *S('cs', 27)),
])
hvp_blob = make_hvp([
    ('a.zfx', 0, [S('vs', 28), S('ps', 29)]),
    ('b.zfx', 1, [S('vs', 30)]),
    ('skip.bin', 0, []),
])
# Team Ninja databin: wide + compact + extra CTL_MAGIC in GLSLC metadata!
tn_glslc = glslc([S('vs', 31)], extra_meta=CTL + b'\xaa\xbb\xcc\xdd')
databin_wide = make_databin([
    (b'tdpack\0\0' + tn_glslc, False),
    (b'tdpack\0\0' + glslc([S('ps', 32)]), True),
    (b'other\0\0\0' + clean(Rng(33).bytes(32)), False),
], compact=False, align64k=False)
patchbin_compact = make_databin([
    (b'tdpack\0\0' + glslc([S('cs', 34)]), True),
], compact=True, align64k=True)

make_game('sync154-archives1', {
    'Data/a.drp': drp_blob,
    'Data/p.glslcobj': glslcobj_blob,
    'Data/h1.bin': hbh1_vs,
    'Data/h2.zst': hbh1_ps_zst,
    'Data/arch.iga': iga_blob,
    'Data/p_le.par': parc_le,
    'Data/p_be.par': parc_be,
    'Data/sh.bpak': bpak_blob,
    'Data/fx.hvp': hvp_blob,
    'Data/databin': databin_wide,
    'Data/sub/patchbin': patchbin_compact,
}, main_text=main_sllz)


# ---- 2. VFS3, Halley Pack (plain + encrypted), Tiger, Liquid Engine, IDCL v12 ----

def strip_zstd_single_frame(frame):
    """Extract raw/compressed block payloads and signed block lengths from a zstd frame."""
    assert frame[:4] == b'\x28\xb5\x2f\xfd'
    fhd = frame[4]
    single = (fhd >> 5) & 1
    did_len = [0, 1, 2, 4][fhd & 3]
    fcs_len = [single, 2, 4, 8][fhd >> 6]
    pos = 5 + (1 - single) + did_len + fcs_len
    blocks = []
    while True:
        bh = int.from_bytes(frame[pos:pos + 3], 'little'); pos += 3
        last = bh & 1; btype = (bh >> 1) & 3; bsz = bh >> 3
        assert btype in (0, 2)  # raw or compressed
        payload = frame[pos:pos + bsz]; pos += bsz
        blocks.append((bsz if btype == 2 else -bsz, payload))
        if last: break
    return blocks


def make_vfs3(members, dicts=()):
    """members: [(name, raw_bytes, compress_zstd, dict_idx)]"""
    nfolders = 1
    nfiles = len(members)
    header = bytearray(b'VFS3\x10\0\0\0\x01\0\0\0') + u32(nfolders) + bytes(28 * nfolders) + u32(nfiles)
    files_at = len(header)
    header += bytes(40 * nfiles) + bytes(24)
    payload_start = (len(header) + 15) & ~15
    header += bytes(payload_start - len(header))

    payload = bytearray()
    chunk_lists = []
    for idx, (name, raw, comp, didx) in enumerate(members):
        off = len(payload)
        if not comp:
            payload += raw
            chunk_lists.append(b'')
            stored, method, d_use = len(raw), 0, -1
        else:
            if didx >= 0 and dicts[didx]:
                zd = zstd.ZstdDict(dicts[didx])
                frame = zstd.compress(raw, zstd_dict=zd)
            else:
                frame = zstd.compress(raw)
            blks = strip_zstd_single_frame(frame)
            clist = bytearray()
            stored = 0
            for sz, bdata in blks:
                clist += struct.pack('<i', sz)
                payload += bdata
                stored += len(bdata)
            chunk_lists.append(bytes(clist))
            method, d_use = 3, didx
        struct.pack_into('<QQQIiIhh', header, files_at + idx * 40, off, stored, len(raw), 0, 0, idx, method, d_use)
        # fix exact record layout: off(0:Q), stored(8:Q), decoded(16:Q), pad(24:I), index(28:I), folder(32:I), method(36:h), dict(38:h)
        struct.pack_into('<QQQIIIhh', header, files_at + idx * 40, off, stored, len(raw), 0, idx, 0, method, d_use)

    chunks_at = payload_start + len(payload)
    chunks_body = b''.join(u32(len(c)) + c for c in chunk_lists)
    chunks_sec = u32(len(chunks_body)) + chunks_body
    dicts_at = chunks_at + len(chunks_sec)
    dicts_body = b''.join(u32(len(d)) + d for d in dicts)
    dicts_sec = struct.pack('<II', len(dicts), len(dicts_body)) + dicts_body
    names_at = dicts_at + len(dicts_sec)
    names_sec = u32(nfiles) + b''.join(u32(len(nm.encode())) + nm.encode() for nm, _, _, _ in members)
    struct.pack_into('<QQQ', header, files_at + 40 * nfiles, chunks_at, dicts_at, names_at)
    return bytes(header) + bytes(payload) + chunks_sec + dicts_sec + names_sec


def aes_encrypt(key, data, iv=None):
    import ctypes
    cc = ctypes.CDLL('/usr/lib/libSystem.B.dylib').CCCrypt
    cc.restype = ctypes.c_int32
    cc.argtypes = [ctypes.c_uint32, ctypes.c_uint32, ctypes.c_uint32, ctypes.c_char_p, ctypes.c_size_t,
                   ctypes.c_void_p, ctypes.c_char_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t,
                   ctypes.POINTER(ctypes.c_size_t)]
    out, moved = ctypes.create_string_buffer(len(data)), ctypes.c_size_t()
    assert cc(0, 0, 2 if iv is None else 0, key, len(key), iv, data, len(data), out, len(data), ctypes.byref(moved)) == 0
    return out.raw[:moved.value]


def make_halley(records, seed=None, typed=False):
    """records: [(name, bnsh_bytes)]"""
    data = bytearray()
    locs = []
    for name, b in records:
        rec = struct.pack('<III', 1, 3, len(b)) + b
        locs.append((name, len(data), len(rec)))
        data += rec
    # Build asset DB
    db = bytearray()
    def put_str(s):
        b = s.encode(); db.extend(u32(len(b)) + b)
    shader_kind = 5 if typed else 4
    db += u32(1)  # 1 group
    db += u32(shader_kind)
    if typed: db += u32(shader_kind)
    db += u32(len(locs))
    for name, off, sz in locs:
        put_str(name)
        put_str(f'{off}:{sz}')
        if typed: db += u32(3)
        db += u32(0)  # 0 metadata items
    comp_db = zlib.compress(bytes(db), 9)
    iv = bytes(16)
    payload = bytes(data)
    if seed is not None:
        key = up_halley.pack_key(seed)
        iv = bytes(range(1, 17))
        pad_n = 16 - (len(payload) % 16)
        plain = payload + bytes([pad_n]) * pad_n
        payload = aes_encrypt(key, plain, iv)
    data_start = 40 + 8 + len(comp_db)
    hdr = b'HALLEYPK' + iv + struct.pack('<QQ', 40, data_start) + u64(len(db)) + comp_db
    return hdr + payload


def halley_main_stub(seed):
    lo = 0x52800001 | ((seed & 0xffff) << 5)
    hi = 0x72a00001 | (((seed >> 16) & 0xffff) << 5)
    insns = [0xd10023a0, 0xaa0803f3, 0x94000010, lo, hi, 0xd10023a0, 0x94000020, 0xa9017fff, 0xf90007ff, 0x321c03e0]
    return clean(Rng(201).bytes(0x200)) + b''.join(u32(w) for w in insns) + clean(Rng(202).bytes(0x200))


def make_tiger(shaders_v1, shaders_v2):
    """Build foo.000.tiger (index + rc + lib v1) and foo.001.tiger (lib v2)."""
    def make_baadf00d(ctl, code):
        rec_len = 24 + len(code) + len(ctl)
        return struct.pack('<IIIIII', 0xbaadf00d, rec_len, 0, 0, len(code) << 16, len(ctl)) + code + ctl
    def make_lib(ver, recs):
        # offsets stored as (at - 4)
        stride = 4 if ver == 1 else 16
        table_size = len(recs) * stride
        table_end = 12 + table_size
        body = bytearray()
        offs = []
        for r in recs:
            offs.append(table_end + len(body) - 4)
            body += r
        tbl = bytearray()
        for o in offs:
            if ver == 1: tbl += u32(o)
            else: tbl += struct.pack('<4i', o, -1, -1, -1)
        total = table_end + len(body)
        return struct.pack('<III', ver, table_size, total - 4) + bytes(tbl) + bytes(body)
    def make_cdrm(raw, compress):
        stored = zlib.compress(raw, 9) if compress else raw
        kind = 2 if compress else 1
        attr = (len(raw) << 8) | kind
        hdr = b'CDRM\0\0\0\0' + u32(1) + u32(0) + struct.pack('<II', attr, len(stored))
        hdr += bytes((-len(hdr)) % 16)
        return hdr + stored + bytes((-len(stored)) % 16)

    lib1 = make_cdrm(make_lib(1, [make_baadf00d(*s) for s in shaders_v1]), compress=False)
    lib2 = make_cdrm(make_lib(2, [make_baadf00d(*s) for s in shaders_v2]), compress=True)
    # Part 1 holds lib2 at offset 0x800
    part1 = bytearray(0x800) + lib2
    # Part 0 holds TAFS header (52 bytes) + 1 entry (16 bytes) -> aligned to 0x800: RC, then aligned to 0x1000: lib1
    rc_off = 0x800
    lib1_off = 0x1000
    # RC: version 22, includes=0, deps=0, ..., count=2 at +24, then 20*2 pad, then 2*16 resource rows
    rc = bytearray(32)
    struct.pack_into('<I', rc, 0, 22)
    struct.pack_into('<I', rc, 24, 2)
    rc += bytes(20 * 2)
    rc += struct.pack('<IIII', (9 << 24) | 1, lib1_off | 0, len(lib1), 0)
    rc += struct.pack('<IIII', (9 << 24) | 2, 0x800 | 1, len(lib2), 0)
    part0 = bytearray(52)
    part0[:8] = b'TAFS\x03\0\0\0'
    struct.pack_into('<II', part0, 8, 2, 1)  # 2 parts, 1 entry
    part0[20:23] = b'nx-'
    part0 += struct.pack('<IIII', 0, 0, len(rc), rc_off | 0)
    part0 += bytes(rc_off - len(part0)) + rc
    part0 += bytes(lib1_off - len(part0)) + lib1
    return bytes(part0), bytes(part1)


def make_liquid(members):
    """members: [(key, name, payload, packed_zstd)]"""
    hdr = b'\x00\x05\x02' + struct.pack('<II', len(members), 0)
    idx = bytearray(hdr)
    str_b = bytearray(hdr)
    dat = bytearray()
    for key, name, payload, packed in members:
        nb = name.encode()
        str_b += struct.pack('<II', key, len(nb)) + nb
        stored = zstd.compress(payload) if packed else payload
        off = len(dat)
        dat += stored
        idx += struct.pack('<IQQQB', key, len(stored), len(payload), off, 1 if packed else 0)
    return bytes(idx), bytes(str_b), bytes(dat)


def make_liquid_shader(ctl, code):
    return struct.pack('<4sIQQIII', b'\x60\x56\xbe\xcd', 4, 0, 0, len(code) + len(ctl) + 8, len(code), len(ctl)) + code + ctl


def make_idcl(members, extended=False):
    """members: [(type_name, res_name, payload_bytes)] (uncompressed)"""
    strings = []
    s_map = {}
    def add_str(s):
        if s not in s_map:
            s_map[s] = len(strings); strings.append(s.encode() + b'\0')
        return s_map[s]
    refs = []
    for t, n, _ in members:
        refs.append((add_str(t), add_str(n)))
    # Build name table: u64 count, u64 offsets[count], strings
    sdata = bytearray()
    soffs = []
    for sb in strings:
        soffs.append(len(sdata)); sdata += sb
    name_tbl = u64(len(strings)) + b''.join(u64(o) for o in soffs) + bytes(sdata)
    ref_tbl = b''.join(struct.pack('<QQ', ti, ni) for ti, ni in refs)
    hdr_sz = 0x7c if extended else 0x78
    directory = hdr_sz
    names_at = directory + len(members) * 0x90
    names_end = names_at + len(name_tbl)
    ids_at = names_end
    data_at = ids_at + len(ref_tbl)
    dir_tbl = bytearray()
    payload = bytearray()
    for i, (_, _, blob) in enumerate(members):
        row = bytearray(0x90)
        struct.pack_into('<Q', row, 0x20, i * 2)
        struct.pack_into('<QQQ', row, 0x38, data_at + len(payload), len(blob), len(blob))
        dir_tbl += row
        payload += blob
    hdr = bytearray(hdr_sz)
    hdr[:8] = b'IDCL\x0c\0\0\0'
    if extended:
        struct.pack_into('<I', hdr, 0x20, len(members))
        struct.pack_into('<II', hdr, 0x28, 0, len(refs) * 2)
        struct.pack_into('<QQQ', hdr, 0x40, names_at, names_end, directory)
        struct.pack_into('<QQ', hdr, 0x60, ids_at, data_at)
    else:
        struct.pack_into('<I', hdr, 0x28, len(members))
        struct.pack_into('<II', hdr, 0x30, 0, len(refs) * 2)
        struct.pack_into('<QQQ', hdr, 0x48, names_at, names_end, directory)
        struct.pack_into('<QQ', hdr, 0x68, ids_at, data_at)
    return bytes(hdr) + bytes(dir_tbl) + name_tbl + ref_tbl + bytes(payload)


# Build sync154-archives2
vfs3_c_glslc = glslc([S('cs', 43)])
vfs3_dict = zstd.train_dict([vfs3_c_glslc[i:i + 64] for i in range(0, len(vfs3_c_glslc) - 64, 32)], 1024).dict_content
vfs3_blob = make_vfs3([
    ('a.vfxo', glslc([S('vs', 41)]), False, -1),
    ('b.pfxo', glslc([S('ps', 42)]), True, -1),
    ('c.cfxo', vfs3_c_glslc, True, 0),
    ('skip.bin', b'not a shader', False, -1),
], dicts=(vfs3_dict,))
HALLEY_SEED = 0x13572468
halley_plain = make_halley([('s1:glsl', bnsh([{'vs': S('vs', 44), 'ps': S('ps', 45)}]))], seed=None, typed=False)
halley_enc = make_halley([('s2:glsl', bnsh([{'cs': S('cs', 46)}]))], seed=HALLEY_SEED, typed=True)
t0, t1 = make_tiger([S('vs', 47)], [S('ps', 48), S('cs', 49)])
liq_idx, liq_str, liq_dat = make_liquid([
    (1, 'sh_vs.bin', make_liquid_shader(*S('vs', 50)), False),
    (2, 'sh_ps.bin', make_liquid_shader(*S('ps', 51)), True),
    (3, 'tex.bin', clean(Rng(52).bytes(64)), False),
])
idcl_std = make_idcl([
    ('renderProgResource', 'prog0', glslc([S('vs', 53), S('ps', 54)])),
    ('image', 'img0', b'ignored'),
], extended=False)
idcl_ext = make_idcl([
    ('renderProgResource', 'prog1', glslc([S('cs', 55)])),
], extended=True)

make_game('sync154-archives2', {
    'Data/l5.vfs3': vfs3_blob,
    'Data/plain.dat': halley_plain,
    'Data/enc.dat': halley_enc,
    'Data/bigfile.000.tiger': t0,
    'Data/bigfile.001.tiger': t1,
    'Data/liq.idx': liq_idx,
    'Data/liq.str': liq_str,
    'Data/liq.dat': liq_dat,
    'Data/id0.resources': idcl_std,
    'Data/id1.resources': idcl_ext,
}, main_text=halley_main_stub(HALLEY_SEED))


# ---- 3. Saber SDC (+ padded ZIP), Snowdrop LZ4, RDHS v5 (+ skips), UE3 (wrapped, compact v2, DNBC), TTDAT -11 + RFPK, UEPak v5/v6/compact/deleted, RPF6 Ounce + NVN2 rgxd, MVGL pairing, BNSH cover, VPAK, DMXM, .pkdounce ----

def make_saber_sdc(stages, combined=True):
    body = bytearray()
    for ctl, code in stages:
        body += struct.pack('<4Q', 0x20, len(ctl), len(code), 0x20 + len(ctl)) + ctl + code
    comp = zlib.compress(bytes(body), 9)
    if combined:
        return struct.pack('<3I', 20230112, len(comp), len(body)) + comp
    else:
        # 1 block, 1 entry
        return struct.pack('<4I', 1, 1, len(comp), 1) + struct.pack('<2I12x', len(comp), 1) + comp


def make_padded_zip(members):
    """members: [(name, data, pad_extra_bytes)] where pad_extra_bytes > 0 makes compress_size > file_size for ZIP_STORED!"""
    buf = io.BytesIO()
    cd = bytearray()
    for name, data, pad in members:
        nb = name.encode()
        off = buf.tell()
        crc = zlib.crc32(data) & 0xffffffff
        csize = len(data) + pad
        buf.write(struct.pack('<4sHHHHHIIIHH', b'PK\x03\x04', 20, 0, 0, 0, 0, crc, csize, len(data), len(nb), 0))
        buf.write(nb + data + bytes(pad))
        cd += struct.pack('<4sHHHHHHIIIHHHHHII', b'PK\x01\x02', 20, 20, 0, 0, 0, 0, crc, csize, len(data), len(nb), 0, 0, 0, 0, 0, off) + nb
    cd_off = buf.tell()
    buf.write(cd)
    buf.write(struct.pack('<4sHHHHIIH', b'PK\x05\x06', 0, 0, len(members), len(members), len(cd), cd_off, 0))
    return buf.getvalue()


def make_snowdrop_lz4(stages):
    body = bytearray()
    for ctl, code in stages:
        body += ctl + code
    rec = struct.pack('<4s4I', b'\x91\xd9\xcd\xbb', 1, 0, len(body), 0) + bytes(body)
    # Encode as raw LZ4 blocks of 64 KiB
    comp = bytearray()
    for off in range(0, len(rec), 0x10000):
        comp += lz4.block.compress(rec[off:off + 0x10000], store_size=False)
    return b'BERG\x17\0\0\0' + clean(Rng(60).bytes(16)) + bytes(comp)


def make_rdhs5(stages, material=True):
    def payload_of(ctl, code):
        desc = bytearray(0x30)
        struct.pack_into('<II', desc, 8, len(code), len(ctl))
        struct.pack_into('<I', desc, 0x2c, 2)
        return bytes(desc) + code + ctl + b'\x11\x22\x33\x44\x55\x66'
    d = bytearray()
    for i, (ctl, code) in enumerate(stages):
        p = payload_of(ctl, code)
        if material:
            z = zlib.compress(p, 9)
            d += struct.pack('<QBII', 0x1000 + i, 1, len(p), len(z)) + z
        else:
            d += struct.pack('<QQI', 0x2000 + i, 0, len(p)) + p
    if material:
        idx = len(d)
        d += clean(Rng(61).bytes(16))
        d += struct.pack('<Q8xQ4sI', idx, idx, b'RDHS', 5)
    else:
        d += struct.pack('<I16x4sI', len(stages), b'RDHS', 5)
    return bytes(d)


def make_ue3_compact_v2(st, seed, csz=0x80, ksz=0x40, gsz=0):
    def module(st, n, s):
        b = bytearray(clean(Rng(s).bytes(n))); struct.pack_into('<I', b, 0, (SPH[st] << 10) | (0x41 if st == 'vs' else 0x61)); return bytes(b)
    region = module(st, csz, seed) + clean(Rng(seed + 1).bytes(ksz)) + (module('vs', gsz, seed + 2) if gsz else b'')
    meta = bytearray(clean(Rng(seed + 3).bytes(0x50)))
    struct.pack_into('<III', meta, 0, 2, csz, ksz)
    struct.pack_into('<II', meta, 0x28, 0x30, gsz)
    return struct.pack('<III', len(region), len(meta), 0) + region + bytes(meta)


def make_ue3_wrapped(inner):
    z = zlib.compress(inner, 9)
    return bytes.fromhex('c1832a9e') + struct.pack('<IIIII', 0x20000, len(z), len(inner), len(z), len(inner)) + z


def make_ue3_dnbc(stages, as_package=False):
    body = bytearray()
    for ctl, code in stages:
        refl = b'REFL'
        body += b'DNBC\x01\0\0\0' + struct.pack('<6I', len(code), 0, len(ctl), len(code), len(refl), len(code) + len(ctl)) + code + ctl + refl
    comp = lz4.block.compress(bytes(body), store_size=False)
    rec = struct.pack('<II', len(body), len(comp)) + comp
    if as_package:
        inner = bytes.fromhex('c1832a9e') + struct.pack('<HH', 727, 78) + clean(Rng(65).bytes(16)) + rec
        c_inner = lz4.block.compress(inner, store_size=False)
        return bytes.fromhex('c1832a9e') + struct.pack('<IIIII', 0x20000, len(c_inner), len(inner), len(c_inner), len(inner)) + c_inner
    return b'BMSG' + struct.pack('<II', 727, 78) + clean(Rng(66).bytes(8)) + rec


def rfpk_encode_literals_and_repeat(raw):
    """Encode raw bytes using RFPK opcodes (long literals 0xe0..0xfb, short tail 0xfc..0xff, plus an overlapping short match if repeating)."""
    out = bytearray()
    pos = 0
    while pos < len(raw):
        rem = len(raw) - pos
        if rem >= 4:
            take = min(rem // 4, 0xfb - 0xdf) * 4
            out.append(0xdf + (take // 4))
            out += raw[pos:pos + take]
            pos += take
        else:
            out.append(0xfc | rem)
            out += raw[pos:pos + rem]
            pos += rem
    return bytes(out)


def make_ttdat_m11(name, raw):
    """TT Games CC4 v2 layout -11 with RFPK compressed chunk."""
    rfpk = rfpk_encode_literals_and_repeat(raw)
    chunk = b'RFPK' + struct.pack('<II', len(rfpk), len(raw)) + rfpk
    # Place chunk at offset 8
    file_off = 8
    idx_off = file_off + len(chunk)
    # Name strings: name + \0
    s_bytes = name.encode() + b'\0'
    # 1 name record (12 bytes): str_off=0, parent=0, pad=0, pad=0, file_id=1
    nrec = struct.pack('>IHHHH', 0, 0, 0, 0, 1)
    frec = struct.pack('>QII', file_off, len(chunk), len(raw))
    hval = up_ttdat.name_hash(name, -11)
    hrec = struct.pack('>I', hval)
    body = s_bytes + bytes(4) + nrec + struct.pack('>iI', -11, 1) + frec + hrec
    idx_len = 32 + len(body)
    ihdr = struct.pack('>I8si4I', idx_len - 4, b'.CC40TAD', -11, 2, 1, 1, len(s_bytes))
    return struct.pack('<II', idx_off, idx_len) + chunk + ihdr + body


def make_uepak_v6(files, compact=False):
    """files: [(name, raw_bytes_or_None_for_deleted)] (uncompressed v6 standard or compact)"""
    data = bytearray()
    mount = b'../../../\0'
    idx = bytearray(struct.pack('<i', len(mount)) + mount + struct.pack('<i', len(files)))
    hdr_sz = 18 if compact else 53
    for name, raw in files:
        nb = name.encode() + b'\0'
        idx += struct.pack('<i', len(nb)) + nb
        if raw is None:
            if compact:
                idx += struct.pack('<qIIBB', 0, 0, 0, 0, 2)
            else:
                idx += struct.pack('<qqqi20xBI', 0, 0, 0, 0, 2, 0)
        else:
            off = len(data)
            data += bytes(hdr_sz) + raw
            if compact:
                idx += struct.pack('<qIIBB', off, len(raw), len(raw), 0, 0)
            else:
                idx += struct.pack('<qqqi20xBI', off, len(raw), len(raw), 0, 0, 0)
    ioff = len(data)
    ft = struct.pack('<BIIQQ20x', 0, 0x5a6f12e1, 6, ioff, len(idx))
    return bytes(data) + bytes(idx) + ft


def make_lslg_stored(stage_tag, ctl, code):
    # Minimal LSLG v1/v2 inline shader record: 'LSLG' + stage_tag(2) + ... wait: check uepak.lslg layout
    # Simpler: use standalone GLSLC output inside a .uexp!
    return glslc([(ctl, code)])


def make_mvgl_wide(entries):
    """entries: [(stem, ext4, raw_bytes)]"""
    n = len(entries)
    start = 0x20 + n * 16 + n * 0x80 + n * 16
    tree, names, dtab, data = bytearray(), bytearray(), bytearray(), bytearray()
    for i, (stem, ext, raw) in enumerate(entries):
        tree += struct.pack('<IIII', 0, i, 0, 0)
        nb = bytearray(0x80)
        eb = ext.encode('latin-1')[:4].ljust(4, b' ')
        sb = stem.encode('latin-1')[:0x7b]
        nb[:4] = eb; nb[4:4 + len(sb)] = sb
        names += nb
        off = len(data)
        data += raw
        dtab += struct.pack('<QII', off, len(raw), len(raw))
    hdr = b'MDB1' + struct.pack('<IIIQQ', n, n, n, start, start + len(data))
    return hdr + bytes(tree) + bytes(names) + bytes(dtab) + bytes(data)


def make_nxsh(magic, ctl, code):
    total = 0x1c + len(ctl) + len(code)
    return magic + struct.pack('<6I', total, 0, 0x1c, len(ctl), 0x1c + len(ctl), len(code)) + ctl + code


def make_rpf6_ounce_main_and_rpf(key_words, rgxd_blob):
    """Build main .text containing SETUP_OUNCE + MOVZ/MOVK/STP for 8 big-endian u32 key words, and an encrypted RPF6."""
    key = struct.pack('>8I', *key_words)
    # Build instructions: SETUP_OUNCE then movz/movk into w1..w8, stp pairs at x0+8,24,40,56
    code = bytearray(up_rpf6.SETUP_OUNCE)
    for idx, w in enumerate(key_words):
        rd = idx + 1
        code += u32(0x52800000 | ((w & 0xffff) << 5) | rd)       # movz wD, lo
        code += u32(0x72a00000 | (((w >> 16) & 0xffff) << 5) | rd) # movk wD, hi, lsl #16
    for pair_i, off in enumerate((8, 24, 40, 56)):
        rt1 = pair_i * 2 + 1
        rt2 = pair_i * 2 + 2
        code += u32(0xa9000000 | ((off // 8) << 15) | (rt2 << 10) | rt1)
    # Encrypt RPF6: root (0) with 1 child (1): file 'fx.nvn'
    def enc16(k, b):
        out = b
        for _ in range(16):
            out = aes_encrypt(k, out, None)
        return out
    # Data starts at offset 0x100 (multiple of 8)
    data_off = 0x100
    names_off = (data_off + len(rgxd_blob) + 15) & ~15
    t = bytearray()
    t += struct.pack('>5I', 0, 0, 0x80000001, 1, 0)
    t += struct.pack('>5I', up_rpf6.joaat('fx.nvn'), len(rgxd_blob), data_off // 8, len(rgxd_blob), 0)
    t += bytes((-len(t)) % 16)
    nt = b'fx.nvn\0'
    nt += bytes((-len(nt)) % 16)
    rpf = bytearray(struct.pack('>4sIII', b'RPF6', 2, names_off // 8, 0xfffffffd))
    rpf += enc16(key, bytes(t))
    rpf += bytes(data_off - len(rpf))
    rpf += rgxd_blob
    rpf += bytes(names_off - len(rpf))
    rpf += enc16(key, nt)
    return clean(Rng(80).bytes(0x200)) + bytes(code) + clean(Rng(81).bytes(0x200)), bytes(rpf)


def make_rgxd_nvn2(stages):
    d = bytearray(b'rgxd' + bytes(12))
    for ctl, code in stages:
        d += struct.pack('<4I', 16 + len(code) + len(ctl), 0x19866891, len(code), len(ctl)) + code + ctl
    return bytes(d)


def make_vpak(ctl, code):
    return b'VPAK\x03\x00\x01\x00' + struct.pack('<II', len(code), len(ctl)) + code + ctl


# Build sync154-engines
saber_zip = make_padded_zip([
    ('shadercachenx.sdc', make_saber_sdc([S('vs', 70), S('ps', 71)], combined=True), 16),
    ('common_nx64_0.sdc', make_saber_sdc([S('cs', 72)], combined=False), 8),
])
snow_lz4 = make_snowdrop_lz4([S('vs', 73), S('ps', 74)])
rdhs5_mat = make_rdhs5([N2('vs', 75), N2('ps', 76)], material=True)
rdhs5_stat = make_rdhs5([N2('cs', 77)], material=False)
ue3_v2_inner = b'BMSG' + bytes(12) + make_ue3_compact_v2('vs', 78) + make_ue3_compact_v2('ps', 79) + make_ue3_compact_v2('vs', 80, gsz=0x60)
ue3_v2_wrapped = make_ue3_wrapped(ue3_v2_inner)
ue3_dnbc_bmsg = make_ue3_dnbc([S('vs', 81), S('ps', 82)], as_package=False)
ue3_dnbc_pkg = make_ue3_dnbc([S('cs', 83)], as_package=True)
ttdat_m11 = make_ttdat_m11('SHADERS\\A.NNX_SHADERS', glslc([S('vs', 84), S('ps', 85)]))
pak_base = make_uepak_v6([
    ('Game/keep.uexp', make_lslg_stored('SV', *S('vs', 86))),
    ('Game/drop.uexp', make_lslg_stored('SP', *S('ps', 87))),
], compact=False)
pak_patch = make_uepak_v6([
    ('Game/drop.uexp', None),  # deleted in compact v6 patch pak!
    ('Game/add.uexp', make_lslg_stored('SC', *S('cs', 88))),
], compact=True)
key_words = (0x01234567, 0x89abcdef, 0x11223344, 0x55667788, 0xaabbccdd, 0xeeff0011, 0x22446688, 0x13579bdf)
rpf_main, rpf_blob = make_rpf6_ounce_main_and_rpf(key_words, make_rgxd_nvn2([N2('vs', 89), N2('ps', 90)]))
mvgl_blob = make_mvgl_wide([
    ('hero_vp', 'shad', make_nxsh(b'NXVS', *S('vs', 91))),
    ('hero_fp', 'shad', make_nxsh(b'NXFS', *S('ps', 92))),
    ('solo', 'shad', make_nxsh(b'NXVS', *S('vs', 93))),
])
# Separable unpaired BNSH vs + ps, plus a paired multi-stage BNSH
bnsh_unpaired_vs = bnsh([{'vs': S('vs', 94)}])
bnsh_unpaired_ps = bnsh([{'ps': S('ps', 95)}])
bnsh_paired = bnsh([{'vs': S('vs', 96), 'ps': S('ps', 97)}])
vpak_blob = make_vpak(*S('vs', 98))
# .pkdounce / .pkiounce
pkd_data = glslc([S('cs', 99)])
pki_data = struct.pack('<3I4I', 3, 0, 1, len(pkd_data), 0, 0, 0x12345678)

make_game('sync154-engines', {
    'Data/saber.zip': saber_zip,
    'Data/snow.sdfdata': snow_lz4,
    'Data/rdhs_mat.cache': rdhs5_mat,
    'Data/rdhs_stat.cache': rdhs5_stat,
    'Data/skip.bundle': b'POTATO70' + bytes(32),
    'Data/skip_c.cache': b'CC3W' + bytes(32),
    'Data/skip_s.cache': b'CS3W' + bytes(32),
    'Data/skip_t.cache': bytes(40) + b'HCXT' + bytes(4),
    'Data/skip.w3speech': b'CSPW' + bytes(32),
    'Data/wrapped.xxx': ue3_v2_wrapped,
    'Data/GlobalShaderCache-Dnbc.bin': ue3_dnbc_bmsg,
    'Data/dnbc_pkg.xxx': ue3_dnbc_pkg,
    'Data/lego_m11.dat': ttdat_m11,
    'Content/Paks/game.pak': pak_base,
    'Content/Paks/game_P.pak': pak_patch,
    'Data/shaders.rpf': rpf_blob,
    'Data/mvgl.mvgl': mvgl_blob,
    'Data/unpaired_vs.bnsh': bnsh_unpaired_vs,
    'Data/unpaired_ps.bnsh': bnsh_unpaired_ps,
    'Data/paired.bnsh': bnsh_paired,
    'Data/mgs4.vpak': vpak_blob,
    'Data/d11.pkdounce': pkd_data,
    'Data/d11.pkiounce': pki_data,
}, main_text=rpf_main)
