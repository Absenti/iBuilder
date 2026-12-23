#!/usr/bin/env python3
"""Prepare a native 60 FPS variant from a FINAL FANTASY VII build and 7th Heaven NX.

Adapted from nxnative/scripts/prepare_ff7_60.py for iBuilderNX: locates `dm/tools` and `dm/games`
in `target/deps/engine`, `target/deps/nx2apple/engine`, `$NXNATIVE_DIR`, or `--engine-dir`.
"""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory

REPO = Path(__file__).resolve().parents[1]
TITLE = '0100A5B00BDC6000'
LAUNCHER = 'Play FINAL FANTASY VII at 60 FPS.command'
TIMING_INPUTS = ('ff7/resources/ff7_1.02/ff7_en', 'ff7/workingdir/data/battle/battle.lgp')

BUILD_PATCH = """
import sys
import nxpaths
nxpaths.install()
import ff7nx_60fps

out, main, exe, battle = sys.argv[1:]
args = ff7nx_60fps.recommended_argv(out=out, nso=main, exe=exe, battle_lgp=battle)
sys.exit(0 if ff7nx_60fps.run(args) else 1)
"""


def resolve_dm(engine_dir: Path | None) -> Path:
    candidates: list[Path] = []
    if engine_dir:
        candidates.append(engine_dir / 'dm')
    if env_dir := os.environ.get('NXNATIVE_DIR'):
        candidates.append(Path(env_dir) / 'dm')
    candidates.extend([
        REPO / 'target/deps/engine/dm',
        REPO / 'target/deps/nx2apple/engine/dm',
    ])
    for cand in candidates:
        if (cand / 'tools/nso.py').is_file() and (cand / 'games/game.py').is_file():
            return cand
    raise FileNotFoundError(
        'dm/tools introuvable : passe --engine-dir <checkout nxnative> ou definis NXNATIVE_DIR.'
    )


def write_launcher(stage: Path, build: Path, extracted: Path, out: Path):
    run = build / 'run'
    env = dict(DM_ROOT=build, DM_ROMFS=extracted / 'RomFS.img', DM_ROMFS_OVERLAY=out / 'romfs',
               DM_SAVE=run / 'save', DM_TEMP=run / 'temp', DM_OBSOLETE=build / 'obsolete',
               DM_MSL_DIR=build / 'shader', DM_FONT_DIR=build / 'font', DM_LANG='en-US',
               DM_WINDOW=1, DM_AUDIO=1, DM_METAL_HUD=1, DM_FRAMEGEN=0, DM_FPS_TARGET=0)
    command = shlex.join(['env', *(f'{key}={value}' for key, value in env.items()),
                          str(build / 'tools/dmhost'), str(out / 'patched')])
    launcher = stage / LAUNCHER
    launcher.write_text(f'#!/bin/sh\ncd {shlex.quote(str(run))} || exit 1\nexec {command}\n')
    launcher.chmod(0o755)


def prepare(build: Path, package: str, checkout: Path, out: Path, dm_dir: Path):
    tools = dm_dir / 'tools'
    games = dm_dir / 'games'
    sys.path[:0] = [str(tools), str(games)]
    import game  # type: ignore
    import nso  # type: ignore
    import romfs  # type: ignore

    profile = game.Game(games / TITLE)
    if out.exists():
        raise FileExistsError(f'{out} already exists. Choose a new --out directory.')
    extracted = build / 'extract' / package
    exefs = extracted / 'ExeFS'
    stock = build / f'patched_{package}'
    for needed in (build / 'tools/dmhost', build / 'shader/gl/gl_shaders.metallib'):
        if not needed.is_file():
            raise FileNotFoundError(f'{needed} is missing. Finish the --platform mac build first.')

    main_id = nso.read(exefs / 'main').build_id
    upstream = checkout / 'src'
    if not (upstream / 'fps60/ff7nx_60fps.py').is_file():
        raise FileNotFoundError(f'{checkout} is missing src/fps60/ff7nx_60fps.py')
    with TemporaryDirectory(dir=out.parent, prefix=f'.{out.name}-') as scratch_dir:
        scratch = Path(scratch_dir)
        stage = scratch / 'variant'
        patched = stage / 'patched'
        patched.mkdir(parents=True)
        modules = profile.build_modules().get(main_id[:16].hex(), profile.modules_in(exefs))
        for module in modules:
            if module == 'main':
                continue
            build_id = nso.read(exefs / module).build_id[:16].hex()
            fixups = stock / f'{module}.fixups.tsv'
            if f'# BUILD_ID\t{build_id}' not in fixups.read_text().splitlines():
                raise ValueError(f'{fixups} is from a different build than {exefs / module}')
            for suffix in ('patched.bin', 'fixups.tsv', 'gates.tsv'):
                shutil.copy2(stock / f'{module}.{suffix}', patched)

        image = romfs.Path(extracted / 'RomFS.img')
        inputs = [scratch / Path(name).name for name in TIMING_INPUTS]
        for name, dest in zip(TIMING_INPUTS, inputs):
            with (image / name).open('rb') as source, dest.open('wb') as output:
                shutil.copyfileobj(source, output)
        mod_out = scratch / 'mod'
        subprocess.run([sys.executable, '-B', '-c', BUILD_PATCH, str(mod_out),
                        str(exefs / 'main'), *(str(path) for path in inputs)],
                       cwd=upstream, check=True)
        mod = mod_out / 'atmosphere/contents' / TITLE
        replacement = mod / 'exefs/main'
        if nso.read(replacement).build_id != main_id:
            raise ValueError(f'{replacement} is from a different build than {exefs / "main"}')
        subprocess.run([sys.executable, str(tools / 'patch_nso.py'), str(replacement), str(patched), 'main'],
                       env=dict(os.environ, DM_GAME=TITLE), check=True)
        for name in TIMING_INPUTS:
            dest = stage / 'romfs' / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            (mod / 'romfs' / name).rename(dest)
        write_launcher(stage, build, extracted, out)
        stage.rename(out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--engine-dir', type=Path, default=None, help='Path to nxnative checkout (or set NXNATIVE_DIR)')
    parser.add_argument('build', type=Path, help='FINAL FANTASY VII build folder from --platform mac')
    parser.add_argument('checkout', type=Path, help='checkout of https://github.com/ppkantorski/7th-Heaven-NX')
    parser.add_argument('--package', default=None, help='extracted package (default: the profile package)')
    parser.add_argument('--out', type=Path, help='new variant directory (default: <build>/60fps-<package>)')
    args = parser.parse_args()
    try:
        dm_dir = resolve_dm(args.engine_dir)
    except (OSError, ValueError) as exc:
        sys.exit(f'[RED] {exc}')
    package = args.package
    if package is None:
        sys.path[:0] = [str(dm_dir / 'tools'), str(dm_dir / 'games')]
        import game  # type: ignore
        package = game.Game(dm_dir / 'games' / TITLE).get('package')
    if not (isinstance(package, str) and package.startswith('v') and package[1:].isascii() and package[1:].isdigit()):
        parser.error('--package must be v followed by a package number (the profile names none)')
    build = args.build.resolve()
    out = args.out.resolve() if args.out else build / f'60fps-{package}'
    try:
        prepare(build, package, args.checkout.resolve(), out, dm_dir)
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        sys.exit(f'[RED] {exc}')
    print(f'Open {out / LAUNCHER}')


if __name__ == '__main__':
    main()
