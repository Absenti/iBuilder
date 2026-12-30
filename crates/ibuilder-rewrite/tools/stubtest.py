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

  5. the rules of IMAGE_TESTS take their modules from the engine's own unit tests instead: every image such a test builds (the layouts it accepts and the ones it refuses) is
     packed as an NSO and goes the same way through both.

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


def load_shared(eng, name):
    spec = importlib.util.spec_from_file_location('p_' + name, os.path.join(eng, 'tools', name + '.py'))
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
                    if ('locate' in r or ('find' in r and 'calls' not in r)) and (prof, k, mod, i) not in CUSTOM_PLANS:
                        continue
                    out.append(dict(kind=k, profile=prof, module=mod, index=i, rule=r, fn=r['stub']))
    # the engine-wide rules (engine_patches.py) that have a plan here, run as the game the plan names
    for name, (prof, plan_fn, cases) in SHARED_PLANS.items():
        if only and prof != only: continue
        m = load_shared(eng, 'engine_patches')
        i, r = next((i, r) for i, r in enumerate(m.MATCH_STUBS['main']) if r['name'] == name)
        out.append(dict(kind='MATCH_STUBS', profile=prof, module='main', index=i, rule=r, fn=r['stub'], mod=m, shared=name))
    return out


class Layout:
    """where the synthetic functions go (matched rules) and what is poked"""
    def __init__(self):
        self.functions, self.pokes, self.imports, self.names = [], {}, [], {}
        self.rodata, self.relocs, self.post_pokes = bytearray(), [], []

    def poke(self, off, w):
        assert off % 4 == 0 and self.pokes.get(off, w) == w, f'poke conflict at {off:#x}'
        self.pokes[off] = w & 0xFFFFFFFF

    def add_rodata(self, data, align=4):
        pad = (-len(self.rodata)) % align
        self.rodata += b'\0' * pad
        off = len(self.rodata)
        self.rodata += data
        return off


def arm_b(at, to): return 0x14000000 | (((to - at) >> 2) & 0x3ffffff)
def arm_bl(at, to): return 0x94000000 | (((to - at) >> 2) & 0x3ffffff)
def arm_adrp(rd, at, target):
    imm = ((target & ~0xfff) - (at & ~0xfff)) >> 12
    return 0x90000000 | ((imm & 3) << 29) | (((imm >> 2) & 0x7ffff) << 5) | rd
def arm_add_imm(rd, rn, imm12): return 0x91000000 | ((imm12 & 0xfff) << 10) | (rn << 5) | rd
def arm_ldr64(rt, rn, off): return 0xf9400000 | (((off & 0xfff) // 8) << 10) | (rn << 5) | rt
def arm_str64(rt, rn, off): return 0xf9000000 | (((off & 0xfff) // 8) << 10) | (rn << 5) | rt
def arm_ldr_s(rt, rn, off): return 0xbd400000 | (((off & 0xfff) // 4) << 10) | (rn << 5) | rt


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


def plan_ttyd(entry, case):
    """Paper Mario: TTYD's anchored MATCH_FRAME_STEP (calls GetProgramTotalActiveTime + ConvertToTick; find_frame_step + MATCH_CUTS floor)."""
    lay = Layout()
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    main = place('main', 0x200)
    helper = place('helper', 0x20)
    plt_active = pos; pos += 0x20
    plt_tick = pos; pos += 0x20
    lay.imports.append(('_ZN2nn2oe25GetProgramTotalActiveTimeEv', plt_active))
    lay.imports.append(('_ZN2nn2os13ConvertToTickENS_8TimeSpanE', plt_tick))
    if case != 'miss':
        lay.poke(main + 0x20, arm_bl(main + 0x20, plt_active))
    lay.poke(main + 0x24, arm_bl(main + 0x24, plt_tick))
    # MATCH_CUTS (_find_frame_step_floor): mov w9,#2; cmp w8,#2; csel w8,w8,w9,gt
    put(main + 0x40, [0x52800049, 0x7100091f, 0x1a89c108])
    # MATCH_FRAME_STEP (_find_frame_step): add x0,x19,#0x20; str s0,[x19,#0x44]; bl helper; add x0,x19,#0x58
    put(main + 0xa4, [0x91008260, 0xbd004660, arm_bl(main + 0xac, helper), 0x91016260])
    if case == 'nostore':
        lay.pokes[main + 0xa8] = NOP
    elif case == 'dup':
        put(main + 0xc4, [0x91008260, 0xbd004660, arm_bl(main + 0xcc, helper), 0x91016260])
    rec = Rec(base=main, found={'step_delta': 0xa8, 'orig': '604600bd'})
    entry['fn'](rec)
    return lay, rec, bytes(16), 'main', (pos + 0x1000 + 0xfff) & ~0xfff


def plan_grime2(entry, case):
    """GRIME II's structural MATCH_STUBS (_locate_order_first_run_loads): Bootstrap.<Preload>.MoveNext + splash coroutine."""
    lay = Layout()
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    movenext = place('main', 0x200)
    get_accepted = place('get_accepted', 0x20)
    splash = place('splash', 0x100)
    # State dispatch header: ldr w8,[x19,#0x10]; mov w0,wzr; cmp w8,#2; ldr x20,[x19,#0x28]
    put(movenext + 0x10, [0xb9401268, 0x2a1f03e0, 0x7100091f, 0xf9401674])
    # splashFinished read: ldrb w8,[x20,#0x48]
    lay.poke(movenext + 0x24, 0x39400000 | (0x48 << 10) | (20 << 5) | 8)
    # State 4 -> state 5 resume dispatch: mov w8,#4; b store_return; cmp w8,#5; b.ne +8
    store_return = movenext + 0x180
    put(movenext + 0x40, [0x52800088, arm_b(movenext + 0x44, store_return), 0x7100151f, 0x54000041])
    # preloadFinished store: strb w0,[x22,#0x49]
    lay.poke(movenext + 0x80, 0x39000000 | (0x49 << 10) | (22 << 5) | 0)
    # load_site (+0x88): adrp x8, data+0x100; ldr x0,[x8,#lo]
    def patch_load(info):
        slot = info['data_off'] + 0x100
        return {movenext + 0x88: arm_adrp(8, movenext + 0x88, slot),
                movenext + 0x8c: arm_ldr64(0, 8, slot & 0xfff)}
    lay.post_pokes.append(patch_load)
    # Priority=0x64 anchor at +0x98
    if case != 'miss':
        put(movenext + 0x98, [0x2a1f03e1, 0x2a1f03e2, 0x52800c83, 0x2a1f03e4, 0xaa1f03e5])
    # Coroutine return tail at store_return: str w8,[x19,#0x10]; mov w0,#1
    put(store_return, [0xb9001268, 0x52800020])
    # Adjacent splash coroutine calling GUI_EulaHandler.get_Accepted
    if case != 'noaccepted':
        put(splash + 0x10, [0xaa1f03e0, arm_bl(splash + 0x14, get_accepted), 0x36000040,
                            0x39000000 | (0x48 << 10) | (22 << 5) | 0])
    rec = Rec(base=movenext)
    rec.sites.append((movenext + 0x48, '1f150071'))
    return lay, rec, bytes(16), 'main', (pos + 0x1000 + 0xfff) & ~0xfff


def plan_peace_walker(entry, case):
    """Peace Walker's structural MATCH_STUBS (_locate_peace_walker_render_thread_sync, H11)."""
    lay = Layout()
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    # Event thunks (4-byte unconditional branches to PLT)
    sig_thunk = pos; pos += 0x10
    wait_thunk = pos; pos += 0x10
    clr_thunk = pos; pos += 0x10
    clr_wrap = place('clr_wrap', 8)
    sig_wrap = place('sig_wrap', 8)
    wait_wrap = place('wait_wrap', 0x20)
    wait_render = place('wait_render', 0x70)
    render_thread = place('render_thread', 0x80)
    kick_render = place('kick_render', 0x1a4)
    plt_sig = pos; pos += 0x20
    plt_wait = pos; pos += 0x20
    plt_clr = pos; pos += 0x20
    lay.imports.append(('_ZN2nn2os11SignalEventEPNS0_9EventTypeE', plt_sig))
    lay.imports.append(('_ZN2nn2os9WaitEventEPNS0_9EventTypeE', plt_wait))
    lay.imports.append(('_ZN2nn2os10ClearEventEPNS0_9EventTypeE', plt_clr))
    lay.poke(sig_thunk, arm_b(sig_thunk, plt_sig))
    lay.poke(wait_thunk, arm_b(wait_thunk, plt_wait))
    lay.poke(clr_thunk, arm_b(clr_thunk, plt_clr))
    # 8-byte wrappers (override default RET at +4)
    put(clr_wrap, [0xf9400000, NOP if case == 'miss' else arm_b(clr_wrap + 4, clr_thunk)])
    put(sig_wrap, [0xf9400000, arm_b(sig_wrap + 4, sig_thunk)])
    put(wait_wrap, [0xf9400000, arm_bl(wait_wrap + 4, wait_thunk), 0x52800020])
    # wait_render (done_off=0x480, wait_epi_off=0x60)
    put(wait_render + 0x10, [0x52800909, 0x9ba90114])
    put(wait_render + 0x50, [0x91000273 | (0x480 << 10), 0x2a1f03e1, 0xaa1303e0, arm_bl(wait_render + 0x5c, wait_wrap)])
    put(wait_render + 0x60, [0xaa1303e0, 0xa9414ff4, 0xa8c27bfd, arm_b(wait_render + 0x6c, clr_wrap)])
    # render_thread (kick_off=0x470, do_render_off=0x454)
    put(render_thread + 0x10, [0x91000014 | (0x470 << 10), 0x91000275 | (0x480 << 10)])
    put(render_thread + 0x20, [arm_bl(render_thread + 0x20, wait_wrap),
                               arm_bl(render_thread + 0x24, clr_wrap),
                               arm_bl(render_thread + 0x28, sig_wrap)])
    put(render_thread + 0x30, [0x39400268 | (0x454 << 10), 0x7100011f])
    # kick_render (end_off=0x190, slot_base=0x180 -> x23_kick_off=0x2f0)
    put(kick_render, [NOP if case == 'miss-kick' else 0xa9bc7bfd, 0xa9015ff8, 0xa90257f6, 0xa9034ff4, 0x910003fd, 0xaa0003f3])
    put(kick_render + 0x18, [0x39000001 | (0x454 << 10), 0x91000000 | (0x470 << 10), arm_bl(kick_render + 0x20, sig_wrap),
                             0xb9400268, 0xaa1303e0, 0x92400114])
    lay.poke(kick_render + 0x34, 0x91000277 | (0x180 << 10))
    put(kick_render + 0x190, [0xa9434ff4, 0xa94257f6, 0xa9415ff8, 0xa8c47bfd, arm_b(kick_render + 0x1a0, wait_render)])
    rec = Rec(base=kick_render)
    rec.sites.append((kick_render + 0x18, (0x39000001 | (0x454 << 10)).to_bytes(4, 'little').hex()))
    return lay, rec, bytes(16), 'main', (pos + 0x1000 + 0xfff) & ~0xfff


def plan_bf2_camera(entry, case):
    """Xenoblade Chronicles 2 / Torna structural MATCH_STUBS (_locate_bf2_camera_step, H11)."""
    lay = Layout()
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    orbit = place('orbit', 0x100)
    caller = place('caller', 0x20)
    caller2 = place('caller2', 0x20) if case == 'dup-caller' else None
    setter = place('setter', 0x20)
    if case != 'miss':
        put(orbit + 0x20, [0x528a5c09, 0xbc696900, NOP, NOP, NOP, 0x1e200929, 0xbd40ba60, 0x1e202900, 0xbd00be60, 0x1e212000])
    lay.poke(caller, arm_bl(caller, orbit))
    if caller2 is not None:
        lay.poke(caller2, arm_bl(caller2, orbit))
    # 32-byte Monolith interval setter: current at bss+0x100, previous at bss+0x104
    lay.relocs.append((0x100, ('bss', 0x100)))
    lay.relocs.append((0x108, ('bss', 0x104)))
    def patch_setter(info):
        s_cur = info['data_off'] + 0x100
        s_prev = info['data_off'] + 0x108
        return {
            setter + 0x00: arm_adrp(8, setter, s_cur),
            setter + 0x04: arm_ldr64(8, 8, s_cur & 0xfff),
            setter + 0x08: arm_adrp(9, setter + 8, s_prev),
            setter + 0x0c: arm_ldr64(9, 9, s_prev & 0xfff),
        }
    lay.post_pokes.append(patch_setter)
    put(setter + 0x10, [0xb940010a, 0xb9000100, 0xb900012a, NOP if case == 'miss-setter' else RET])
    rec = Rec(base=orbit)
    rec.sites.append((orbit + 0x34, '2909201e'))
    return lay, rec, bytes(16), 'main', (pos + 0x1000 + 0xfff) & ~0xfff


def plan_botw_render_scale(entry, case):
    """Breath of the Wild's structural MATCH_STUBS (locate_render_scale).
    Includes the VFR clock layout so ctx.state is allocated and render_step emits both stubs."""
    lay, _, bid, mod, text_size = plan_botw_clock(entry, 'ok')
    pos = text_size - 0x1000
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    str_off = lay.add_rodata(b'uking_dynamic_resolution_ratio\x00' if case != 'miss' else b'other_uniform\x00')
    fn = pos
    lay.functions.append((fn, 0x100)); lay.names['render_scale'] = fn
    pos = (fn + 0x200 + 0xff) & ~0xff
    put(fn + 0x10, [0x394a0268, 0x37200008 | (((0x30 - 0x14) // 4) << 5), arm_b(fn + 0x18, fn + 0x80),
                    0x1e2c1000, 0x1e2d1001, 0x1e200c28])
    put(fn + 0x30, [0xf940ae88, 0xbd400260, 0xbd400261, 0x1e280800])
    def patch_str(info):
        va = info['rodata_off'] + str_off
        return {fn + 0x40: arm_adrp(0, fn + 0x40, va), fn + 0x44: arm_add_imm(0, 0, va & 0xfff)}
    lay.post_pokes.append(patch_str)
    lay.poke(fn + 0x78, 0xb9028260)
    lay.poke(fn + 0x80, 0x52800008)
    rec = Rec(base=fn)
    rec.sites.append((fn + 0x30, '88ae40f9'))
    return lay, rec, bid, mod, (pos + 0x1000 + 0xfff) & ~0xfff


def plan_botw_clock(entry, case):
    """Breath of the Wild's anchored MATCH_FRAME_STEP (find_clock: GPU gates, vtable/setter/getter, interval floor, VFR, menu repeat, Havok worlds/bodies)."""
    lay = Layout()
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    f09_off = lay.add_rodata(struct.pack('<f', 0.9))
    f10_off = lay.add_rodata(struct.pack('<f', 1.0))

    gpu = place('main', 0x200)
    gpu_helper = place('gpu_helper', 0x20)
    getter = place('getter', 8)
    getter_read = place('getter_read', 8)
    setter = place('setter', 0x20)
    setter_write = place('setter_write', 0x20)
    freq_init = place('freq_init', 0x20)
    floor = place('interval_floor', 0x100)
    vfr_update = place('update', 0x40)
    vfr_c1 = place('vfr_c1', 0x30)
    vfr_c2 = place('vfr_c2', 0x30)
    menu = place('menu', 0x80)
    world_st = place('world_st', 0x80)
    world_mt = place('world_mt', 0x80)
    body_free = place('body_free', 0x200)
    body_constr = place('body_constr', 0x200)

    plts = {}
    for sym in ('_ZN2nn2oe25TryPopNotificationMessageEPj', '_ZN2nn2oe16GetOperationModeEv',
                '_ZN2nn2oe18GetPerformanceModeEv', '_ZN2nn2os13GetSystemTickEv',
                '_ZN2nn2os22GetSystemTickFrequencyEv', 'fmodf', 'powf'):
        plts[sym] = pos; pos += 0x20
        lay.imports.append((sym, plts[sym]))

    # Framework vtable at data+0x200, GOT slots at data+0x100/0x108, world_mt reloc at data+0x110
    lay.relocs += [
        (0x2e0, floor), (0x2e8, gpu), (0x330, setter), (0x338, getter),
        (0x100, ('bss', 0x100)), (0x108, ('rodata', f10_off)), (0x110, world_mt),
    ]

    # 1. gpu (procFrame_ anchor + 2 GPU-time gates)
    if case != 'miss':
        lay.poke(gpu + 0x20, arm_bl(gpu + 0x20, plts['_ZN2nn2oe25TryPopNotificationMessageEPj']))
    put(gpu + 0x24, [arm_bl(gpu + 0x24, plts['_ZN2nn2oe16GetOperationModeEv']),
                     arm_bl(gpu + 0x28, plts['_ZN2nn2oe18GetPerformanceModeEv']),
                     arm_bl(gpu + 0x2c, plts['_ZN2nn2os13GetSystemTickEv']),
                     arm_bl(gpu + 0x30, plts['_ZN2nn2os13GetSystemTickEv'])])
    put(gpu + 0x4c, [0xf9400280, 0xb4000080, arm_bl(gpu + 0x54, gpu_helper), 0x36000040])
    put(gpu + 0x88, [0xf9011273, 0xf9400280, 0xb40000a0, arm_bl(gpu + 0x94, gpu_helper), 0x36000060,
                     0x91088001 | (19 << 5), NOP, arm_bl(gpu + 0xa4, plts['_ZN2nn2os13GetSystemTickEv'])])

    # 2. getter / getter_read / setter / setter_write
    put(getter, [0x91000000 | (0x228 << 10), arm_b(getter + 4, getter_read)])
    put(getter_read, [0xb9400000 | ((0x40 // 4) << 10), RET])
    put(setter, [0xa9be7bfd, 0x91000000 | (0x228 << 10), arm_bl(setter + 8, setter_write), 0xa8c27bfd, RET])
    put(setter_write, [0x7100043f, 0x1e2e1000, NOP, NOP, NOP, NOP, 0xb9000000 | ((0x40 // 4) << 10) | 1, RET])

    # 3. freq_init + interval_floor
    lay.poke(freq_init, arm_bl(freq_init, plts['_ZN2nn2os22GetSystemTickFrequencyEv']))
    put(floor + 0x14, [0xf9407408, 0xf9409808, 0x1e2e100a, 0x1e20100b])
    lay.poke(floor + 0x24, 0x52800078)
    put(floor + 0x30, [0x1e204000 | (11 << 5), 0x7100081f | (27 << 5), 0x5400004b, 0x1e220001, 0x1e220000 | (27 << 5), 0x1e212000])
    put(floor + 0x50, [0x71000c1f | (8 << 5), 0xb9027000 | (19 << 5) | 8, 0x1a80c000 | (24 << 16) | (8 << 5) | 9,
                       0x51000400 | (9 << 5) | 9, 0xb9027400 | (19 << 5) | 9])
    put(floor + 0x70, [0xb9427400 | (19 << 5) | 9, 0x71000c1f | (9 << 5), 0xb9027000 | (19 << 5) | 9, 0x5400004b])

    # 4. VFR update + 2 callers
    put(vfr_update, [0xa9be7bfd, 0x3940a408, 0xb9402c09, 0x1a890028, 0xbd415000, 0xbd003000, 0xbd003c00])
    for cfn in (vfr_c1, vfr_c2):
        put(cfn + 0x08, [0xf9400134, 0xf9409c08, 0xd63f0100, 0x2a0003e1, 0xaa1403e0,
                         NOP if (case == 'miss-vfr' and cfn == vfr_c2) else arm_bl(cfn + 0x1c, vfr_update)])

    # 5. menu repeat
    put(menu + 0x18, [0xbd400108, 0x52800008, 0xbd400260])
    put(menu + 0x30, [0x1e202008, 0x1e230001, NOP if case == 'miss-menu' else arm_bl(menu + 0x38, plts['fmodf']),
                      0x1e202000 | (8 << 16), 0x54000045])

    # 6. Havok worlds (ST + MT)
    for wf in (world_st, world_mt):
        if case == 'miss-world' and wf == world_mt: continue
        put(wf + 0x10, [0x394fbd0a, 0x11000409 | (10 << 5), 0x11001400 | (10 << 5) | 10, 0x390fbd09,
                        0x394fb50a, 0x52000100 | (10 << 5) | 10, 0x521f0100 | (10 << 5) | 10,
                        0x12000d29, 0x35000069, NOP, 0x390fbd1f])

    # 7. Havok bodies (free + constrained)
    for bf, xm, load_w in ((body_free, 20, 0xf85883a8), (body_constr, 26, 0xf9401fe8)):
        if case == 'miss-body' and bf == body_constr: continue
        put(bf + 0x10, [0x39403408 | (xm << 5), 0x11000508, 0x39003408 | (xm << 5), 0x12000509,
                        0x35000009 | (((0x120 - 0x10) // 4) << 5)])
        put(bf + 0x24, [0x12000d09, 0x7104011f, 0x3900341f | (xm << 5)])
        put(bf + 0x30, [0x39433000 | (xm << 5) | 12, load_w, 0x8b001400 | (12 << 16) | (8 << 5) | 13,
                        0x91000000 | (0x74 << 10) | (13 << 5) | 13])
        put(bf + 0x130, [0x52800008, 0x52800009])

    def patch_refs(info):
        out = {}
        freq_bss = info['bss_off'] + 0x100
        vfr_bss = info['bss_off'] + 0x200
        got_freq = info['data_off'] + 0x100
        got_f10 = info['data_off'] + 0x108
        f09_va = info['rodata_off'] + f09_off
        out[freq_init + 4] = arm_adrp(8, freq_init + 4, freq_bss)
        out[freq_init + 8] = arm_str64(0, 8, freq_bss & 0xfff)
        out[floor + 4] = arm_adrp(8, floor + 4, got_freq)
        out[floor + 8] = arm_ldr64(8, 8, got_freq & 0xfff)
        out[floor + 0xc] = arm_adrp(9, floor + 0xc, f09_va)
        out[floor + 0x10] = arm_ldr_s(0, 9, f09_va & 0xfff)
        for cfn in (vfr_c1, vfr_c2):
            out[cfn] = arm_adrp(9, cfn, vfr_bss)
            out[cfn + 4] = arm_add_imm(9, 9, vfr_bss & 0xfff)
        out[menu + 0x10] = arm_adrp(8, menu + 0x10, got_f10)
        out[menu + 0x14] = arm_ldr64(8, 8, got_f10 & 0xfff)
        return out
    lay.post_pokes.append(patch_refs)

    rec = Rec(base=gpu)
    rec.sites.append((floor + 0x30, struct.pack('<I', 0x1e204000 | (11 << 5)).hex()))
    return lay, rec, bytes(16), 'main', (pos + 0x1000 + 0xfff) & ~0xfff


HAL_BAD = ['drop_add_hash', 'drop_exec_hash', 'drop_cm_hash', 'split_reg_fns', 'exec_args', 'drop_ldr10', 'drop_vt_reloc', 'runner_prologue', 'runner_layout', 'drop_onsetup_str',
           'extra_onsetup_call']


def plan_hal_basil(entry, case):
    """HAL Basil's engine-wide rule (upstream 4cf671e2; Kirby and the Forgotten Land, Dream Buffet): the functions of upstream's test_hal_basil_init.py `Locator`, as a module:
    the native-method registration (hash, then adrp + add of the method), Parallel.Manager Add / ExecuteAndWait, the task runner, UiSys.Manager.CreateMaster and
    UiSys.Master's OnSetup. `args88`: the second layout, with other registers. HAL_BAD's cases break one thing each: the rule must leave the module alone, with the same line."""
    m = entry['mod']
    lay = Layout()
    alt = case == 'args88'
    args, exec_pro, runner_pro, hr, fr, cr, ar = (0x88, 0xa9bd7bfd, 0xd10783ff, 24, 25, 9, 10) if alt else (0x80, 0xa9bd57f6, 0xd10743ff, 22, 23, 8, 8)
    if case == 'runner_prologue': runner_pro = NOP
    pos = 0x1000
    def place(label, size):
        nonlocal pos
        start = pos; pos = (pos + size + 0x100 + 0xff) & ~0xff
        lay.functions.append((start, size)); lay.names[label] = start
        return start
    def put(at, words):
        for i, w in enumerate(words): lay.poke(at + 4 * i, w)
    def pair(rd, at, target): return [arm_adrp(rd, at, target), arm_add_imm(rd, rd, target & 0xfff)]
    reg, reg2 = place('main', 0x80), place('reg2', 0x40)
    add, execute, runner, create, onsetup = place('add', 0x40), place('execute', 0x40), place('runner', 0x40), place('create', 0x40), place('onsetup', 0x40)
    def register(fn, methods):
        at = fn
        for h, target in methods:
            put(at, [0x52800000 | (h & 0xffff) << 5 | hr, 0x72a00000 | (h >> 16) << 5 | hr] + pair(fr, at + 8, target)); at += 16
    split = case == 'split_reg_fns'
    register(reg, [x for x, on in [((m._hal_basil_add_hash, add), case != 'drop_add_hash'), ((m._hal_basil_exec_hash, execute), case != 'drop_exec_hash' and not split),
                                   ((m._hal_basil_create_master_hash, create), case != 'drop_cm_hash')] if on])
    register(reg2, [(m._hal_basil_exec_hash, execute)] if split else [])
    put(add, [0xd10203ff, arm_ldr64(cr, 0, 0)])
    put(add + 16, [arm_ldr64(ar, cr, args), 0xa9402413 | ar << 5, NOP if case == 'drop_ldr10' else arm_ldr64(10, ar, 0x10)])
    put(execute, [exec_pro, arm_ldr64(cr, 0, 0), arm_ldr64(ar, cr, args + 8 if case == 'exec_args' else args), arm_ldr64(19, ar, 0)])
    put(runner, [runner_pro, 0xaa0003f3, arm_ldr64(8, 19, 0x10) if alt else 0xa9410a68, NOP if case == 'runner_layout' else 0xf85f8108, 0xf9400501])
    put(create + 8, [arm_bl(create + 8, onsetup)] + ([arm_bl(create + 12, onsetup)] if case == 'extra_onsetup_call' else []))
    lay.poke(onsetup, 0xd10703ff)
    fmt = lay.add_rodata(b'%s.Other(UiSys.Master)\0' if case == 'drop_onsetup_str' else m._hal_basil_onsetup_fmt)
    vt = 0x200
    if case != 'drop_vt_reloc': lay.relocs.append((vt + 0x18, runner))
    def refs(info):
        out = {}
        for at, rd, target in [(add + 8, 11, info['data_off'] + vt), (onsetup + 4, 0, info['rodata_off'] + fmt)]:
            out[at], out[at + 4] = pair(rd, at, target)
        return out
    lay.post_pokes.append(refs)
    rec = Rec(base=add)
    rec.sites.append((add, 'ff0302d1'))
    # `page`: the key page then ends where the patch area would start, which moves up to leave the timing page its place
    return lay, rec, bytes(16), 'main', ((pos + 0x1000 + 0xfff) & ~0xfff) + (0x4000 if case == 'page' else 0)


# engine-wide rules by name: (the game they run as, plan, cases besides ok / mismatch / far)
SHARED_PLANS = {
    'HAL Basil BaseSystem initialization precedes Info setup': ('01004D300C5AE000', plan_hal_basil, ['args88', 'page'] + HAL_BAD),
}

CUSTOM_PLANS = {
    ('0100F2C0115B6000', 'MATCH_FRAME_STEP', 'main', 0): (plan_totk, ['miss', 'dup', 'usesv16', 'v142'] + [f'miss-other{i}' for i in range(5)]),
    ('0100ECD018EBE000', 'MATCH_FRAME_STEP', 'main', 0): (plan_ttyd, ['miss', 'nostore', 'dup']),
    ('01007EF00011E000', 'MATCH_FRAME_STEP', 'main', 0): (plan_botw_clock, ['miss', 'miss-vfr', 'miss-menu', 'miss-world', 'miss-body']),
    ('01007EF00011E000', 'MATCH_STUBS', 'main', 0): (plan_botw_render_scale, ['miss']),
    ('010003402954C000', 'MATCH_STUBS', 'main', 0): (plan_grime2, ['miss', 'noaccepted']),
    ('010099801C4FA001', 'MATCH_STUBS', 'main', 0): (plan_peace_walker, ['miss', 'miss-kick']),
    ('0100C6F01C4F8001', 'MATCH_STUBS', 'main', 0): (plan_peace_walker, ['miss', 'miss-kick']),
    ('0100C9F009F7A000', 'MATCH_STUBS', 'main', 0): (plan_bf2_camera, ['miss', 'dup-caller', 'miss-setter']),
    ('0100E95004038000', 'MATCH_STUBS', 'main', 0): (plan_bf2_camera, ['miss', 'dup-caller', 'miss-setter']),
}

# (label, profile, test file of the engine, test method): the images that test hands nso_match are the cases, by number; the first one also with the patch area before the base
IMAGE_TESTS = [
    ('bf2-simulation', '0100E95004038000', 'test_patches.py', 'test_bf2_simulation_step_locator'),
    ('frame-step', '0100F2C0115B6000', 'test_nso_match.py', 'test_totk_anchored_frame_step'),
    ('screen-pick', '0100F2C0115B6000', 'test_nso_match.py', 'test_totk_screen_pick_finalization'),
    ('scheduler', '0100ABF008968000', 'test_patches.py', 'test_sword_shield_scheduler_structural_locator'),
    ('battle', '01008DB008C2C000', 'test_patches.py', 'test_sword_shield_battle_ui_and_task_structural_locators'),
]


def test_images(eng, file, method):
    """the (image, text end) pairs a unit test of the engine hands nso_match's locators, in order"""
    import nso_match, unittest
    seen = []
    def wrap(real):
        def run(img, text_end, *a, **k):
            seen.append((bytes(img), text_end))
            return real(img, text_end, *a, **k)
        return run
    names = ('locate_stub', 'locate_stubs', 'resolve')
    real = {n: getattr(nso_match, n) for n in names}
    spec = importlib.util.spec_from_file_location('t_' + file[:-3], os.path.join(eng, 'tools', 'tests', file))
    m = importlib.util.module_from_spec(spec); spec.loader.exec_module(m)
    case, = [c for c in vars(m).values() if isinstance(c, type) and issubclass(c, unittest.TestCase) and hasattr(c, method)]
    try:
        for n in names: setattr(nso_match, n, wrap(real[n]))
        case(method).debug()
    finally:
        for n in names: setattr(nso_match, n, real[n])
    return list(dict.fromkeys(seen))


def image_cases(eng, only=None):
    """[(name, profile, NSO)] of IMAGE_TESTS"""
    out = []
    for label, prof, file, method in IMAGE_TESTS:
        if only and prof != only: continue
        for i, (img, text_end) in enumerate(test_images(eng, file, method)):
            img += bytes(-len(img) % 0x1000)   # what lies past the code is the read-only segment; the data segment is a page of zeros after it
            for case, bss in [(f'{i:02}', 0x1000)] + ([('far', 0x8000000)] if i == 0 else []):
                nso = stubsynth.pack(img[:text_end], img[text_end:], bytes(0x1000), text_end, max(len(img), 0x4000), bss, bytes(16))
                out.append((f'{prof}-{label}-{case}', prof, nso))
    return out


def run_image(w, name, prof, nso):
    return dict(name=name, entry=dict(profile=prof), case=name.rsplit('-', 1)[1], module='main', nso=nso, fpmap={}, qs=None,
                py=w.run_python(nso, prof, 'main', {}), rs=w.run_rust(nso, prof, 'main'))


def custom_plan_key(entry):
    if 'rule' not in entry: return None
    if 'shared' in entry: return entry['shared']
    k = (entry['profile'], entry['kind'], entry['module'], entry['index'])
    return k if k in CUSTOM_PLANS else None


def plan(entry, case=None):
    """(layout, recording, build id, module, text size) of an entry's `ok` case; the matched rules' functions are placed and their rule data kept"""
    ck = custom_plan_key(entry)
    if 'shared' in entry: return SHARED_PLANS[ck][1](entry, case)
    if ck is not None:
        return CUSTOM_PLANS[ck][0](entry, case)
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
        paths = [p for p in [self.patches_path(prof)] if os.path.isfile(p)] + sorted(os.path.join(self.tools, f) for f in os.listdir(self.tools) if f.endswith('.py'))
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
        open(nso, 'wb').write(compress(nso_bytes))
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
    ck = custom_plan_key(entry)
    if 'shared' in entry: base += SHARED_PLANS[ck][2]
    elif ck is not None:
        base += CUSTOM_PLANS[ck][1]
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
    name = f"{'engine_patches' if 'shared' in entry else entry['profile']}-{entry['kind'].lower()}-{entry.get('key', '')[:8] or entry['module'] + str(entry['index'])}-{case}"
    qs = FAKE_QS if case.startswith('qs-') else None
    if qs: case = case[3:]
    lay, rec, bid, module, text_size = plan(entry, case)
    own_plan = custom_plan_key(entry) is not None   # the plan made its cases
    if case == 'sdkname': module = 'sdk'
    subst = {}
    funcs = list(lay.functions)
    bss = 0x1000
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
    if 'rule' in entry and 'fingerprints' in entry['rule']:
        mark_functions(lay, funcs)
        if case == 'dup':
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
    nso, info = stubsynth.build(funcs, lay.pokes, text_size, bid, bss=bss, imports=lay.imports,
                                rodata=bytes(lay.rodata), relocs=lay.relocs, post_pokes=lay.post_pokes)
    fpmap = {}
    if 'rule' in entry and 'fingerprints' in entry['rule']:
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
    if not args.cases: todo += image_cases(args.engine, args.only)
    workers = [Worker(args, n) for n in range(args.jobs)]
    free = list(range(args.jobs)); lock = threading.Lock()
    results = []
    def job(ec):
        with lock: n = free.pop()
        try: return run_image(workers[n], *ec) if len(ec) == 3 else run_case(workers[n], *ec, args.export)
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
