#!/usr/bin/env python3
"""The engine's own stage 3 (shader_split.py, then dmsh_build.py) on the Mac, as the phone's Python driver runs it (gameapp/shader_device.py: in process, source mode), for
the differential check of the Rust stage 3 against a given engine tree (docs/SHADER-CHAIN-PORT.md). Nothing of the engine tree is written (bytecode is not written: run with -B).

  oracle.py split --engine E --romfs RomFS.img --main ExeFS/main --pkg DIR --tables DIR --profile DIR --game ID [--jobs N]
  oracle.py build --engine E --pkg DIR --profile DIR --game ID --out DIR --chain V [--jobs N] [--pulling 0|1] [--tables 0|1] [--keys FILE]

--profile: the folder holding <game id>/game.tsv (the split reads the game's profile there; the build copies it). The build's translator and SPIRV-Cross are the engine tree's own Mac
binaries (dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate, spirv_cross_bin/spirv-cross), run as child processes behind shader_device's tool callables.
SHADER_DEVICE: the driver (default $IBUILDER_FIXTURES_WORKTREE/gameapp/shader_device.py). Its ctypes stand-in lacks ctypes.util, which nxnative 34a7b06's forge.py imports: the real
ctypes.util is imported first and the stand-in given a `util` with no library, as the phone has none (forge.py then takes its pure-Python path)."""
import argparse, os, subprocess, sys, time, types

ap = argparse.ArgumentParser()
ap.add_argument('cmd', choices=['split', 'build'])
ap.add_argument('--engine', required=True); ap.add_argument('--game', required=True); ap.add_argument('--profile', required=True)
ap.add_argument('--romfs'); ap.add_argument('--main'); ap.add_argument('--pkg', required=True); ap.add_argument('--tables')
ap.add_argument('--out'); ap.add_argument('--chain'); ap.add_argument('--jobs', type=int, default=6)
ap.add_argument('--pulling', default='0'); ap.add_argument('--tables-out', dest='tables_out', default='1'); ap.add_argument('--keys')
a = ap.parse_args()

sd_path = os.environ.get('SHADER_DEVICE') or os.path.join(os.environ.get('IBUILDER_FIXTURES_WORKTREE', ''), 'gameapp', 'shader_device.py')
if not os.path.isfile(sd_path): sys.exit(f'no shader_device.py at {sd_path!r} (SHADER_DEVICE or IBUILDER_FIXTURES_WORKTREE)')
sys.path.insert(0, os.path.dirname(os.path.abspath(sd_path)))
import ctypes.util, multiprocessing.util  # noqa: E402,F401  (the real ones, in sys.modules before the sandbox replaces ctypes and multiprocessing: 34a7b06's shader_split.py imports multiprocessing.util)
import shader_device as sd  # noqa: E402
_util = types.ModuleType('ctypes.util'); _util.find_library = lambda name: None
sd._FakeCtypes.util = _util

engine = os.path.abspath(a.engine)
t0 = time.time()
if a.cmd == 'split':
    n = sd.split(os.path.abspath(a.romfs), os.path.abspath(a.main), os.path.abspath(a.pkg), os.path.abspath(a.tables), log=print, jobs=a.jobs,
                 profile_dir=os.path.abspath(a.profile), game_id=a.game, engine=engine)
    print(f'oracle split: {n} shaders, {time.time() - t0:.0f} s')
else:
    tl = os.path.join(engine, 'dm/gfx/tools')
    XB, SB = os.path.join(tl, 'dmsh_xlate_bin/dmsh_xlate'), os.path.join(tl, 'spirv_cross_bin/spirv-cross')
    def run(b, args):
        p = subprocess.run([b, *args], capture_output=True, text=True, errors='replace')
        return p.returncode, p.stdout, p.stderr
    tools = {'xlate': lambda x: run(XB, x), 'spirv_cross': lambda x: run(SB, x)}
    keys = [l.strip() for l in open(a.keys) if l.strip()] if a.keys else None
    img = sd.build(os.path.abspath(a.pkg), os.path.abspath(a.profile), a.game, os.path.abspath(a.out), a.chain, tools, log=print, keys=keys, jobs=a.jobs, engine=engine,
                   pulling=a.pulling == '1', tables=a.tables_out == '1')
    print(f'oracle build: {img}, {time.time() - t0:.0f} s')
