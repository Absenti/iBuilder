#!/usr/bin/env python3
"""Differential test of the ported per-game stub functions (src/stubs_games/) against the REAL Python (`patch_nso.py` of the engine, run in the reference venv).

For every code-valued entry of the engine's `dm/games/*/patches.py` (FRAME_STEP / STUBS by build ID, MATCH_FRAME_STEP / MATCH_STUBS by rule):
  1. the entry's own stub function is run once with a recording context to learn the sites it asserts (offset, original bytes) and the data addresses it reads;
  2. a synthetic NSO is built (stubsynth.py) with the registered build ID (or, for a matched rule, functions of the rule's sizes at fixed offsets: nops and a ret, with
     the original bytes at the sites; their fingerprints are computed by the engine's own `nso_match.Image` and put in a scratch copy of `patches.py` in place of the
     registered ones, since a real function's fingerprint cannot be made without the game), and run through `patch_nso.py` (a scratch copy of the engine's tools);
  3. the cases: `ok` (everything in place), `mismatch` (one site's original bytes changed: both must stop with the same message), for matched rules `miss` (no function
     has the fingerprint), `dup` (two functions do: "2 matching functions"), `miss-other<i>` (an `others` function missing), `far` (a patch area before the base: a
     128 MB bss);
  4. every file `patch_nso.py` wrote and what it printed is compared with the Rust rewriter (`ibuilder-rewrite` CLI) for the entries found by build ID; for matched
     rules (which need the substituted fingerprints) `--export` writes the NSO fixtures and the SHA-256 of the Python's outputs for `cargo test -p ibuilder-rewrite stub_ports`.

usage: stubtest.py --engine <dm dir> --python <venv python> --rust <ibuilder-rewrite binary> [--work DIR] [--only PROFILE] [--jobs N] [--export DIR]
The engine copy is copied (tools + the games' patches.py) per worker; the engine is never written.
"""
import argparse, hashlib, importlib.util, os, shutil, struct, subprocess, sys, threading
from concurrent.futures import ThreadPoolExecutor

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import stubsynth
from stubsynth import NOP, RET

FAKE_PAGE = 0x2000000
# ctx.unity_qs of the `qs-*` cases: Unity's QualitySettings as unity_fps.py finds them (PTR, IDX, ARR, SIZE, VSYNC), which a synthetic module does not have. patch_nso.py gets
# them in its stub ctx (a scratch copy of the text), the Rust the same through `stubs::TEST_UNITY_QS` (the manifest's `unity_qs` meta row)
FAKE_QS = (0x2000108, 0x18, 0x30, 0x40, 0x2c)


def fake_address(off):
    """the data address the recorder hands `ctx.address(off)`, and that the synthetic adrp / ldr pair at `off` makes"""
    return FAKE_PAGE + ((off >> 12) & 0xfff) * 0x1000 + 0x100


# games whose stub asserts that two of its ctx.address reads name one datum (Luigi's Mansion 3: the handle table, read by RenderFrame and by the handle-free routine):
# every ctx.address of their recording hands out the one fake address, which each synthetic adrp / ldr pair then makes
SHARED_ADDRESS = {'0100DCA0064A6000'}


class Rec:
    """the ctx of a stub function (patch_nso.py's `fs` / `st` namespace) that records instead of writing"""
    def __init__(self, base=0, others=None, found=None, state=0x6000000, shared_address=False):
        self.base, self.others, self.found, self.state = base, others or {}, found, state
        self.shared_address = shared_address
        self.words, self.sites, self.puts, self.addrs = [], [], [], []
        self.capabilities, self.render_scale, self.step_max, self.fps_ready = set(), 0, 0, False
        self.no_step, self.unity_qs, self.unity_target, self.ue_cvars = False, FAKE_QS, None, {}   # a stub that needs the QualitySettings (Romancing SaGa 3) records its sites
        self._here = 0x7000000

    def here(self): return self._here + 4 * len(self.words)
    def emit(self, w): self.words.append(w)
    def site(self, off, orig): self.sites.append((off, orig))
    def put(self, off, words, why): self.puts.append((off, list(words), why))

    def address(self, off, lo_off=None):
        lo = off + 4 if lo_off is None else lo_off
        for s_off, orig in self.sites:   # the stub asserted the adrp itself (GRIME II's load site): keep its page and register, the low load points into that page
            if s_off <= off < s_off + len(orig) // 2:
                a = le(orig)[(off - s_off) // 4]
                if a & 0x9f000000 == 0x90000000:
                    imm = (((a >> 5) & 0x7ffff) << 2 | (a >> 29) & 3) << 12
                    page = (off & ~0xfff) + (imm - (1 << 33) if imm & 1 << 32 else imm)
                    self.addrs.append((off, lo, page + 0x100, a & 31))
                    return page + 0x100
        addr = fake_address(0) if self.shared_address else fake_address(off)
        self.addrs.append((off, lo, addr, None))
        return addr


def load_patch_file(eng, profile):
    spec = importlib.util.spec_from_file_location('p_' + profile, os.path.join(eng, 'games', profile, 'patches.py'))
    m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
    return m


def entries(eng, only=None):
    out = []
    for prof in sorted(os.listdir(os.path.join(eng, 'games'))):
        path = os.path.join(eng, 'games', prof, 'patches.py')
        if not os.path.isfile(path) or (only and prof != only): continue
        m = load_patch_file(eng, prof)
        for k in ('FRAME_STEP', 'STUBS'):
            for bid, fn in sorted(getattr(m, k, {}).items()): out.append(dict(kind=k, profile=prof, key=bid, fn=fn, mod=m))
        for k in ('MATCH_FRAME_STEP', 'MATCH_STUBS'):
            for mod, rules in getattr(m, k, {}).items():
                for i, r in enumerate(rules):
                    if 'locate' in r or ('find' in r and 'calls' not in r): continue
                    out.append(dict(kind=k, profile=prof, module=mod, index=i, rule=r, fn=r['stub']))
    return out


class Layout:
    """where the synthetic functions go (matched rules) and what is poked"""
    def __init__(self): self.functions, self.pokes, self.imports, self.names = [], {}, [], {}

    def poke(self, off, w):
        assert off % 4 == 0 and self.pokes.get(off, w) == w, f'poke conflict at {off:#x}'
        self.pokes[off] = w & 0xFFFFFFFF


def le(hexs): return [struct.unpack('<I', bytes.fromhex(hexs[i:i + 8]))[0] for i in range(0, len(hexs), 8)]


def poke_recording(lay, rec):
    for off, orig in rec.sites:
        for i, w in enumerate(le(orig)): lay.poke(off + 4 * i, w)
    for off, lo, addr, rd in rec.addrs:
        if rd is None:
            rd = 9
            imm = ((addr & ~0xfff) - (off & ~0xfff)) >> 12
            lay.poke(off, 0x90000009 | (imm & 3) << 29 | ((imm >> 2) & 0x7ffff) << 5)   # adrp x9
        lay.poke(lo, 0xf9400000 | rd << 5 | rd | ((addr & 0xfff) // 8) << 10)        # ldr xD,[xD,#lo]


def plan_totk(entry, case):
    """Tears of the Kingdom's anchored MATCH_FRAME_STEP: its find locates six functions by their code (no fingerprints), so the synthetic module holds the instructions it
    checks (read1, which calls the anchor and the frame step; the frame step's prologue, timing stores and epilogue; the second fps reader; the D-pad menu fade; the
    triple-buffer setter, its caller and the interval setter; the view render size and its dynamic-resolution branch), laid out at the offsets of the reviewed 1.4.3 build
    (`v142`: 1.4.2's x25/s9 fade registers). Cases: `miss-other<i>` breaks the i-th other's pattern, `dup` adds a second fps reader, `usesv16` a scratch vector register in
    the frame step: each a red line of find"""
    rule = entry['rule']
    lay = Layout()
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    def bl(at, to): return 0x94000000 | (((to - at) >> 2) & 0x3ffffff)
    read1 = place('main', 0x400)
    plt = pos; pos += 0x40
    lay.imports.append((rule['calls'], plt))
    step = place('frame step', 0x128)                    # one ret, its last word
    read2 = place('game step reader 2', 0x100)
    fade = place('menu fade', 0x200)
    swap = place('swapchain argument', 0x200)
    setter = place('setter', 20)
    interval = place('interval', 0x20)
    view = place('view render size', 0x200)
    dup = place('dup reader', 0x100) if case == 'dup' else None
    # read1: add x0,x19,#0x200; mov x1,x19; bl step; ldr s0,[x19,#0x250]; mov w8,#0x42700000; fmov s1,#0.5; scvtf s0,s0 (+0x4c); fmov s2,w8; fdiv s0,s2,s0
    lay.poke(read1 + 0x100, bl(read1 + 0x100, plt))    # the one call of the anchor
    put(read1 + 0x20, [0x91080260, 0xaa1303e1]); lay.poke(read1 + 0x30, bl(read1 + 0x30, step))
    put(read1 + 0x34, [0xbd425260, 0x52a84e08, 0x1e2c1001]); put(read1 + 0x4c, [0x5e21d800, 0x1e270102, 0x1e201840])
    # frame step: sub sp,sp,#0x40; stp x29,x30 / x20,x19 / x22,x21; str x23; add x29,sp,#0x30; ldrb w9,[x0,#0x58] (+0x18); mov x20,x1; mov x19,x0; ldr x8,[x1,#0x118]
    put(step, [0xd10103ff, 0xa9037bfd, 0xa9024ff4, 0xa90157f6, 0xf90007f7, 0x9100c3fd, 0x39416009, 0xaa0103f4, 0xaa0003f3, 0xf9408c28])
    put(step + 0x40, [0x52800780, 0x1ac90c08, 0xb9005268])                                   # mov w0,#60; sdiv w8,w0,w9; str w8,[x19,#0x50]
    put(step + 0x110, [0xf94007f7, 0xa94157f6, 0xa9424ff4, 0xa9437bfd, 0x910103ff, RET])     # the epilogue (+0x110)
    if case == 'usesv16': lay.poke(step + 0x100, 0x1e204210)                                 # fmov s16,s16
    # the second reader (+0x4c, x22, scvtf at +0x58)
    for r2 in [read2] + ([dup] if dup else []):
        put(r2 + 0x4c, [0xbd4252c0, 0x52a84e08, 0x1e2c1001, 0x5e21d800, 0x1e201840])
    base, dst = (25, 9) if case == 'v142' else (24, 10)
    put(fade + 0x128, [0xbc5e0001 | base << 5])                                                 # ldur s1,[x<base>,#-0x20]
    put(fade + 0x130, [0x1e202008, 0x1f080400 | dst, 0x79402808 | base << 5, 0x121c6d08, 0x79002808 | base << 5])
    put(fade + 0x148, [0xbc1e0000 | base << 5 | dst])                                           # stur s<dst>,[x<base>,#-0x20]
    # swapchain argument: ldrb w1,[x19,#0x28]; bl setter; bl interval. setter: tst w1,#1; mov w8,#2; cinc w8,w8,ne; strb w8,[x0,#0x30]; ret. interval: ldrb w8,[x0,#0x2f]
    lay.poke(swap + 0x1a4, 0x3940a261); lay.poke(swap + 0x1a8, bl(swap + 0x1a8, setter)); lay.poke(swap + 0x1ac, bl(swap + 0x1ac, interval))
    put(setter, [0x7200003f, 0x52800048, 0x1a880508, 0x3900c008, RET]); lay.poke(interval, 0x3940bc08)
    # view render size (+0x9c) and the write of w8 after it; the dynamic multiplier (+0x15c) and its branch to a write of w8
    put(view + 0x9c, [0x52a8d008, 0x1e250840, 0x1e240861, 0x1e270104, 0x1e241006, 0x52800028])
    put(view + 0x15c, [0xbd402906, 0x1e2608a5, 0x1e260884, 0x14000004]); lay.poke(view + 0x178, 0x52800008)
    rec = Rec(base=read1, others={l: lay.names[l] for l in rule['others']}, found=dict(rule['reviewed'][1 if case == 'v142' else 0]))
    entry['fn'](rec)
    poke_recording(lay, rec)
    breaks = {'miss-other0': (step + 0x124, NOP), 'miss-other1': (read2 + 0x4c, NOP), 'miss-other2': (fade + 0x13c, NOP),
              'miss-other3': (swap + 0x1ac, NOP), 'miss-other4': (view + 0x168, NOP)}
    if case in breaks: lay.pokes[breaks[case][0]] = breaks[case][1]
    if case == 'miss': lay.pokes[read1 + 0x100] = NOP                                          # no call of the anchor
    return lay, rec, bytes(16), 'main', (pos + 0x1000 + 0xfff) & ~0xfff


ANCHORED_PLANS = {'0100F2C0115B6000': (plan_totk, ['miss', 'dup', 'usesv16', 'v142'] + [f'miss-other{i}' for i in range(5)])}


def plan(entry, case=None):
    """(layout, recording, build id, module, text size) of an entry's `ok` case; the matched rules' functions are placed and their rule data kept"""
    if 'rule' in entry and 'calls' in entry['rule'] and entry['profile'] in ANCHORED_PLANS:
        return ANCHORED_PLANS[entry['profile']][0](entry, case)
    lay = Layout()
    if 'key' in entry:
        bid = bytes.fromhex(entry['key'])
        rec = Rec()
        entry['fn'](rec)
        poke_recording(lay, rec)
        # the build's registered cuts and observation gates assert their original bytes too
        extra = []
        for off, old, new, why in getattr(entry['mod'], 'CUTS', {}).get(entry['key'], []):
            for i, w in enumerate(le(old)): lay.poke(off + 4 * i, w)
            extra.append(off + len(old) // 2)
        for off, number, word, why in getattr(entry['mod'], 'OBS', {}).get(entry['key'], []):
            lay.poke(off, int(word, 16) if not isinstance(word, bytes) else struct.unpack('<I', word)[0]); extra.append(off + 4)
        top = max([o + 4 * len(le(h)) for o, h in rec.sites] + [lo + 4 for _, lo, _, _ in rec.addrs] + extra + [0x1000])
        lay.functions.append((0x100, 0x20))
        return lay, rec, bid, 'main', (top + 0x1000 + 0xfff) & ~0xfff
    rule = entry['rule']
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    if 'calls' in rule:
        start = place('main', 0x400)
        plt = pos; pos += 0x40
        lay.imports.append((rule['calls'], plt))
        # what Hades II's find reviewed: one call to the anchor, then the one movz / movk pair (reviewed site +0x190, x8)
        lay.poke(start + 0x100, 0x94000000 | (((plt - (start + 0x100)) >> 2) & 0x3ffffff))
        off, rd = rule['reviewed'][0]
        lay.poke(start + off, 0xd280a000 | rd); lay.poke(start + off + 4, 0xf2c05a00 | rd)
        rec = Rec(base=start, found=(off, rd), others={})
    else:
        start = place('main', rule['size'])
        others = {}
        for label, fn in rule.get('others', {}).items(): others[label] = place(label, fn['size'])
        if 'called_by' in rule:   # nso_match.locate_rule: the caller's one direct call at `call` names the function
            cb = rule['called_by']
            caller = place('called_by', cb['size'])
            lay.poke(caller + cb['call'], 0x94000000 | (((start - (caller + cb['call'])) >> 2) & 0x3ffffff))
        rec = Rec(base=start, others=others, shared_address=entry['profile'] in SHARED_ADDRESS)
    entry['fn'](rec)
    poke_recording(lay, rec)
    return lay, rec, bytes(16), 'main', (pos + 0x1000 + 0xfff) & ~0xfff


def flip_bit(w):
    """a bit of a site word whose flip leaves an instruction (a matched function must stay decodable for its fingerprint): bit 0 where it can"""
    import capstone
    md = capstone.Cs(capstone.CS_ARCH_ARM64, capstone.CS_MODE_ARM)
    for b in range(32):
        if list(md.disasm(struct.pack('<I', w ^ (1 << b)), 0)): return 1 << b
    return 1


def mark_functions(lay, nso_funcs):
    """a marker word in each function that tells functions of one size apart (the nops of two functions would have one fingerprint)"""
    for n, (start, size) in enumerate(nso_funcs):
        i = max(0, size // 4 - 2)   # a one-instruction function (Peace Walker's nn event thunks) is all marker
        while (start + 4 * i) in lay.pokes and i > 0: i -= 1
        if (start + 4 * i) in lay.pokes: continue                 # a function that is all sites (FFT's 8-byte job pool wake): its sites tell it apart
        lay.pokes[start + 4 * i] = 0x52800000 | (n + 1) << 5      # mov w0,#n+1
        # the poked words of a function are part of its fingerprint: keep the marker out of site words


def compress(nso):
    import lz4.block
    h = bytearray(nso[:0x100]); segs = []
    for i in range(3):
        fo, mo, sz = struct.unpack_from('<III', h, 0x10 + 0x10 * i)
        segs.append((mo, sz, nso[fo:fo + sz]))
    body = b''; flags = 0
    for i, (mo, sz, raw) in enumerate(segs):
        c = lz4.block.compress(raw, store_size=False)
        fo = 0x100 + len(body); body += c
        struct.pack_into('<III', h, 0x10 + 0x10 * i, fo, mo, sz)
        struct.pack_into('<I', h, 0x60 + 4 * i, len(c))
        flags |= 1 << i
    struct.pack_into('<I', h, 0xc, flags)
    return bytes(h) + body


def sha(b): return hashlib.sha256(b).hexdigest()


class Worker:
    def __init__(self, args, n):
        self.root = os.path.join(args.work, f'w{n}')
        shutil.rmtree(self.root, ignore_errors=True)
        os.makedirs(self.root)
        shutil.copytree(os.path.join(args.engine, 'tools'), os.path.join(self.root, 'dm', 'tools'), ignore=shutil.ignore_patterns('__pycache__', 'tests', 'fuzz', 'ghidra'))
        for prof in os.listdir(os.path.join(args.engine, 'games')):
            src = os.path.join(args.engine, 'games', prof, 'patches.py')
            if os.path.isfile(src):
                os.makedirs(os.path.join(self.root, 'dm', 'games', prof), exist_ok=True)
                shutil.copy(src, os.path.join(self.root, 'dm', 'games', prof, 'patches.py'))
        self.args, self.n = args, n
        self.tools = os.path.join(self.root, 'dm', 'tools')
        sys.path.insert(0, self.tools)

    def patches_path(self, prof): return os.path.join(self.root, 'dm', 'games', prof, 'patches.py')

    def fingerprints(self, nso_bytes, funcs):
        """the engine's own fingerprint of each synthetic function (by start)"""
        path = os.path.join(self.root, 'fp.nso')
        open(path, 'wb').write(nso_bytes)
        import subprocess as sp
        code = ('import sys,json; sys.path.insert(0, %r); import nso, nso_match; m = nso.read(%r); im = nso_match.Image(m.image, m.text_end); '
                'print(json.dumps({str(s): im.fingerprint(s) for s in %r}))' % (self.tools, path, [s for s, _ in funcs]))
        r = sp.run([self.args.python, '-B', '-c', code], capture_output=True, text=True, env=dict(os.environ, PYTHONDONTWRITEBYTECODE='1'), cwd=self.root)
        assert r.returncode == 0, r.stderr
        import json
        return {int(k): v for k, v in json.loads(r.stdout).items()}

    def run_python(self, nso_bytes, prof, module, subst, qs=None):
        # a registered fingerprint is in the game's patches.py, or in the engine file it imports the rule or function from (engine_patches.py, monolith_fps.py)
        paths = [self.patches_path(prof)] + sorted(os.path.join(self.tools, f) for f in os.listdir(self.tools) if f.endswith('.py'))
        origs = {path: open(path, encoding='utf-8').read() for path in paths}
        texts = dict(origs)
        for a, b in subst.items():
            hit = [path for path in paths if a in texts[path]]
            assert hit, f'fingerprint {a} is in neither {prof}/patches.py nor dm/tools'
            for path in hit: texts[path] = texts[path].replace(a, b)
        if qs:
            pn = os.path.join(self.tools, 'patch_nso.py')
            assert texts[pn].count("unity_qs=UNITY_FPS.get('qs')") >= 2
            texts[pn] = texts[pn].replace("unity_qs=UNITY_FPS.get('qs')", f'unity_qs={qs!r}')
        for path in paths:
            if texts[path] != origs[path]: open(path, 'w', encoding='utf-8').write(texts[path])
        try:
            nso = os.path.join(self.root, 'in.nso'); out = os.path.join(self.root, 'py')
            open(nso, 'wb').write(nso_bytes)
            shutil.rmtree(out, ignore_errors=True)
            env = dict(os.environ, PYTHONDONTWRITEBYTECODE='1', DM_REWRITE_J='1', DM_GAME=prof)
            env.pop('DM_GAMES_DIR', None)
            p = subprocess.run([self.args.python, '-B', 'patch_nso.py', nso, out, module], capture_output=True, text=True, env=env, cwd=self.tools)
        finally:
            for path in paths:
                if texts[path] != origs[path]: open(path, 'w', encoding='utf-8').write(origs[path])
        files = {}
        if os.path.isdir(out):
            for f in sorted(os.listdir(out)):
                if f != 'build_src.sha256': files[f.split('.', 1)[1]] = open(os.path.join(out, f), 'rb').read()
        err = (p.stderr.strip().splitlines() or [''])[-1]
        if err.startswith('AssertionError: '): err = err[len('AssertionError: '):]
        return dict(rc=p.returncode, stdout=p.stdout, err=err, files=files)

    def run_rust(self, nso_bytes, prof, module):   # --no-relayout: the engine's patch_nso.py has no mod_layout (src/layout.rs, tests/layout.rs)
        nso = os.path.join(self.root, 'in-rs.nso'); out = os.path.join(self.root, 'rs')
        open(nso, 'wb').write(nso_bytes)
        shutil.rmtree(out, ignore_errors=True)
        env = dict(os.environ); env.pop('DM_GAMES_DIR', None)
        p = subprocess.run([self.args.rust, '--threads', '2', '--no-relayout', '--game', prof, nso, out, module], capture_output=True, text=True, env=env)
        files = {}
        if os.path.isdir(out):
            for f in sorted(os.listdir(out)):
                if f != 'build_src.sha256': files[f.split('.', 1)[1]] = open(os.path.join(out, f), 'rb').read()
        return dict(rc=p.returncode, stdout=p.stdout, err=p.stderr.strip().splitlines()[-1] if p.stderr.strip() else '', files=files)


def uses_unity_qs(entry):
    import inspect
    try: return 'unity_qs' in open(inspect.getsourcefile(entry['fn']), encoding='utf-8').read()
    except (OSError, TypeError): return False


def cases_of(entry):
    base = ['ok', 'mismatch']
    if 'rule' in entry and 'calls' in entry['rule'] and entry['profile'] in ANCHORED_PLANS:
        base += ANCHORED_PLANS[entry['profile']][1]
    elif 'rule' in entry:
        rule = entry['rule']
        base += ['miss', 'dup'] if 'calls' not in rule else ['miss', 'nosize', 'usesx16']
        base += [f'miss-other{i}' for i in range(len(rule.get('others', {})))]
        if 'called_by' in rule: base += ['miss-caller', 'nocall']
    if entry['kind'] == 'STUBS': base.append('sdkname')   # a build ID's STUBS apply to any module that carries it (the module name is not asked)
    base.append('far')
    if uses_unity_qs(entry) and 'rule' in entry: base += ['qs-ok', 'qs-mismatch', 'qs-far']   # the stub with Unity's QualitySettings (else it does nothing)
    return base


def run_case(w, entry, case, export):
    name = f"{entry['profile']}-{entry['kind'].lower()}-{entry.get('key', '')[:8] or entry['module'] + str(entry['index'])}-{case}"
    qs = FAKE_QS if case.startswith('qs-') else None
    if qs: case = case[3:]
    lay, rec, bid, module, text_size = plan(entry, case)
    own_plan = 'rule' in entry and 'calls' in entry['rule'] and entry['profile'] in ANCHORED_PLANS   # the plan made its cases
    if case == 'sdkname': module = 'sdk'
    subst = {}
    funcs = list(lay.functions)
    bss = 0x1000
    pokes_extra = {}
    if case == 'far': bss = 0x8000000
    if 'rule' in entry and 'calls' in entry['rule'] and not own_plan:
        main_start = lay.names['main']
        if case == 'miss': lay.pokes[main_start + 0x100] = NOP                       # no call of the anchor
        if case == 'nosize': lay.pokes[main_start + entry['rule']['reviewed'][0][0] + 4] = NOP   # a movz without its movk
        if case == 'usesx16': lay.pokes[main_start + 0x200] = 0xd2800030            # mov x16,#1
    if case == 'nocall': lay.pokes[lay.names['called_by'] + entry['rule']['called_by']['call']] = NOP   # "expected a direct call at ..."
    if case == 'mismatch' and rec.sites:
        off, orig = rec.sites[0]
        lay.pokes[off] ^= flip_bit(lay.pokes[off])      # one bit of the first site word
    if 'rule' in entry:
        mark_functions(lay, funcs)
        if case == 'dup' and 'calls' not in entry['rule']:
            main_start, main_size = funcs[0]
            copy_start = (text_size + 0xff) & ~0xff
            text_size = (copy_start + main_size + 0x1000 + 0xfff) & ~0xfff
            funcs.append((copy_start, main_size))
            for o in [o for o in list(lay.pokes) if main_start <= o < main_start + main_size]:
                word = lay.pokes[o]
                if word & 0x7c000000 == 0x14000000:   # a b / bl site (Romancing SaGa 3's script calls): the copy calls the same function
                    to = o + 4 * ((word & 0x3ffffff) - ((word & 0x2000000) << 1))
                    word = (word & 0xfc000000) | (((to - (copy_start + (o - main_start))) >> 2) & 0x3ffffff)
                lay.pokes[copy_start + (o - main_start)] = word
    nso, info = stubsynth.build(funcs, lay.pokes, text_size, bid, bss=bss, imports=lay.imports)
    fpmap = {}
    if 'rule' in entry and 'calls' not in entry['rule']:
        fp = w.fingerprints(nso, funcs)
        rule = entry['rule']
        main_start = lay.names['main']
        if case != 'miss': subst[rule['fingerprints'][0]] = fp[main_start]; fpmap[rule['fingerprints'][0]] = fp[main_start]
        for i, (label, fn) in enumerate(rule.get('others', {}).items()):
            if case == f'miss-other{i}': continue
            subst[fn['fingerprints'][0]] = fp[lay.names[label]]; fpmap[fn['fingerprints'][0]] = fp[lay.names[label]]
        if 'called_by' in rule and case != 'miss-caller':
            cfp = rule['called_by']['fingerprints'][0]
            subst[cfp] = fp[lay.names['called_by']]; fpmap[cfp] = fp[lay.names['called_by']]
    elif 'rule' in entry and case == 'miss':
        pass
    py = w.run_python(nso, entry['profile'], module, subst, qs)
    res = dict(name=name, entry=entry, case=case, module=module, py=py, nso=nso, fpmap=fpmap, qs=qs)
    if 'key' in entry and not qs:
        res['rs'] = w.run_rust(nso, entry['profile'], module)
    return res


def compare(a, b):
    if a['rc'] != 0 and b['rc'] != 0:
        # a bare `assert` has no message in the Python: only the fact that both stop is comparable then
        return 'SAME-FAIL' if a['err'] in ('', 'AssertionError') or a['err'] == b['err'] else f"MISMATCH both fail: py {a['err'][:90]!r} | rs {b['err'][:90]!r}"
    if a['rc'] != 0 or b['rc'] != 0:
        return f"MISMATCH py rc={a['rc']} {a['err'][:80]!r} | rs rc={b['rc']} {b['err'][:80]!r}"
    bad = [f for f in sorted(set(a['files']) | set(b['files'])) if a['files'].get(f) != b['files'].get(f)]
    if a['stdout'] != b['stdout']: bad.append('stdout')
    return 'SAME' if not bad else f'DIFF {bad}'


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--engine', required=True); ap.add_argument('--python', required=True); ap.add_argument('--rust', required=True)
    ap.add_argument('--work', required=True, help='scratch folder (copies of the engine tools are made in it)'); ap.add_argument('--only'); ap.add_argument('--jobs', type=int, default=4); ap.add_argument('--export')
    ap.add_argument('--cases', help='comma-separated list of cases to run (default: all)')
    args = ap.parse_args()
    sys.path.insert(0, os.path.join(args.engine, 'tools'))
    os.makedirs(args.work, exist_ok=True)
    todo = [(e, c) for e in entries(args.engine, args.only) for c in cases_of(e) if not args.cases or c in args.cases.split(',')]
    workers = [Worker(args, n) for n in range(args.jobs)]
    free = list(range(args.jobs)); lock = threading.Lock()
    results = []
    def job(ec):
        with lock: n = free.pop()
        try: return run_case(workers[n], *ec, args.export)
        except Exception as e:   # the synthetic module could not be made for this entry (plan() does not know its rule's shape): say so, run the others
            entry, case = ec
            name = f"{entry['profile']}-{entry['kind'].lower()}-{entry.get('key', '')[:8] or entry['module'] + str(entry['index'])}-{case}"
            return dict(name=name, case=case, setup_error=f'{type(e).__name__}: {str(e).strip().splitlines()[-1] if str(e).strip() else ""}')
        finally:
            with lock: free.append(n)
    tally = {}
    with ThreadPoolExecutor(args.jobs) as ex:
        for r in ex.map(job, todo):
            if 'setup_error' in r:
                tally['SETUP-ERROR'] = tally.get('SETUP-ERROR', 0) + 1
                print(f"{r['name']:70s} SETUP-ERROR {r['setup_error'][:150]}", flush=True)
                continue
            results.append(r)
            if 'rs' in r:
                verdict = compare(r['py'], r['rs'])
            else:
                verdict = f"py rc={r['py']['rc']} (matched rule: run `cargo test` on the exported fixtures)"
            if 'rs' in r and verdict.startswith('SAME') and r['py']['rc'] == 0 and 'mismatch' in r['case']: verdict = 'MISMATCH (case mismatch passed)'
            if r['case'] == 'mismatch' and r['py']['rc'] == 0: verdict += ' [!] py did not fail'
            key = verdict.split(' ')[0]
            tally[key] = tally.get(key, 0) + 1
            print(f"{r['name']:70s} {verdict}  ({len(r['py']['files'].get('cuts.tsv', b'').splitlines())} cut rows)", flush=True)
            if r['py']['rc'] != 0 and (os.environ.get('STUBTEST_VERBOSE') or r['case'] not in ('mismatch',)): print(f"    py: {r['py']['err'][:200]}" + (f"\n    rs: {r['rs']['err'][:200]}" if 'rs' in r else ''))
    print('TALLY', tally)
    if args.export:
        os.makedirs(args.export, exist_ok=True)
        with open(os.path.join(args.export, 'manifest.tsv'), 'w') as m:
            m.write('# case\tkind\tname\tvalue: meta rows (profile, module, fpmap = registered fingerprint=synthetic one, result, error) and, for a case the Python finished, the SHA-256 of what it wrote and printed\n')
            for r in results:
                c = r['name']
                open(os.path.join(args.export, c + '.nso'), 'wb').write(compress(r['nso']))
                m.write(f"{c}\tmeta\tprofile\t{r['entry']['profile']}\n{c}\tmeta\tmodule\t{r['module']}\n")
                m.write(f"{c}\tmeta\tfpmap\t{','.join(a + '=' + b for a, b in r['fpmap'].items()) or '-'}\n")
                if r['qs']: m.write(f"{c}\tmeta\tunity_qs\t{','.join(f'{v:#x}' for v in r['qs'])}\n")
                py = r['py']
                if py['rc'] == 0:
                    m.write(f"{c}\tmeta\tresult\tok\n{c}\tstdout\t-\t{sha(py['stdout'].encode())}\n")
                    for f, data in py['files'].items(): m.write(f"{c}\tfile\t{f}\t{sha(data)}\n")
                else:
                    m.write(f"{c}\tmeta\tresult\tfail\n{c}\tmeta\terror\t{py['err']}\n")
    bad = [r for r in results if 'rs' in r and not compare(r['py'], r['rs']).startswith('SAME')]
    sys.exit(1 if bad or 'SETUP-ERROR' in tally else 0)


if __name__ == '__main__':
    main()
