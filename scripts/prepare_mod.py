#!/usr/bin/env python3
"""Rewrite Atmosphère mod code plugins (exefs/subsdk<N>) once into <mod>/exefs/nxnative/.

Adapted from nxnative/scripts/prepare_mod.py for iBuilderNX: locates `dm/tools/patch_nso.py`
in `target/deps/engine`, `target/deps/nx2apple/engine`, `$NXNATIVE_DIR`, or `--engine-dir`.

Usage:
    python3 scripts/prepare_mod.py [--engine-dir <nxnative>] <mod folder> [<mod folder> ...]
"""
from __future__ import annotations

import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

REPO = Path(__file__).resolve().parents[1]
SUBSDK_RE = re.compile(r'^subsdk([0-9]+)$')


def resolve_patch_nso(engine_dir: Path | None) -> Path:
    candidates: list[Path] = []
    if engine_dir:
        candidates.append(engine_dir / 'dm/tools/patch_nso.py')
    if env_dir := os.environ.get('NXNATIVE_DIR'):
        candidates.append(Path(env_dir) / 'dm/tools/patch_nso.py')
    candidates.extend([
        REPO / 'target/deps/engine/dm/tools/patch_nso.py',
        REPO / 'target/deps/nx2apple/engine/dm/tools/patch_nso.py',
    ])
    for cand in candidates:
        if cand.is_file():
            return cand
    raise FileNotFoundError(
        'dm/tools/patch_nso.py introuvable : passe --engine-dir <checkout nxnative> ou definis NXNATIVE_DIR.'
    )


def find_plugins(exefs: Path) -> list[Path]:
    """Return regular subsdk<N> files under exefs in numeric order."""
    found: list[tuple[int, str, Path]] = []
    for entry in exefs.iterdir():
        m = SUBSDK_RE.match(entry.name)
        if not m or not entry.is_file():
            continue
        if len(entry.name) >= 16:
            raise ValueError(f'{entry}: module name is too long ({len(entry.name)} >= 16)')
        found.append((int(m.group(1)), entry.name, entry))
    found.sort()
    return [p for _, _, p in found]


def prepare_mod(mod_dir: Path, patch_nso: Path, python: str = sys.executable) -> int:
    """Rewrite every subsdk<N> NSO in <mod_dir>/exefs into <mod_dir>/exefs/nxnative."""
    exefs = mod_dir / 'exefs'
    if not exefs.is_dir():
        raise FileNotFoundError(f'{mod_dir} has no exefs folder')
    if (exefs / 'main').is_file():
        print(f'[RED] {exefs / "main"} replaces the game binary, which is not supported: skipping main', file=sys.stderr)
    plugins = find_plugins(exefs)
    if not plugins:
        raise FileNotFoundError(f'{exefs} has no subsdk<N> plugin')

    for plugin in plugins:
        with plugin.open('rb') as f:
            magic = f.read(4)
        if magic != b'NSO0':
            raise ValueError(f'{plugin} is not an NSO binary (magic {magic!r})')

    out = exefs / 'nxnative'
    tmp = exefs / 'nxnative.tmp'
    if tmp.exists():
        shutil.rmtree(tmp)
    tmp.mkdir(parents=True)

    # Clear DM_GAME so a game's MATCH_CUTS / build rows never attach to a mod's subsdk plugin.
    env = {k: v for k, v in os.environ.items() if k != 'DM_GAME'}
    try:
        for plugin in plugins:
            subprocess.run([python, str(patch_nso), str(plugin), str(tmp), plugin.name], env=env, check=True)
    except Exception:
        shutil.rmtree(tmp, ignore_errors=True)
        raise

    if out.exists():
        shutil.rmtree(out)
    tmp.rename(out)
    print(f'prepared {len(plugins)} plugin(s) in {out}')
    return len(plugins)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description='Rewrite Atmosphère mod exefs/subsdk<N> plugins for nxnative / iBuilderNX.')
    parser.add_argument('--engine-dir', type=Path, default=None, help='Path to nxnative checkout (or set NXNATIVE_DIR)')
    parser.add_argument('mods', nargs='+', type=Path, help='Mod folder(s) containing exefs/ (and optionally romfs/)')
    args = parser.parse_args(argv)
    try:
        patch_nso = resolve_patch_nso(args.engine_dir)
    except FileNotFoundError as exc:
        print(f'[RED] {exc}', file=sys.stderr)
        return 1
    for mod in args.mods:
        try:
            prepare_mod(mod, patch_nso)
        except (FileNotFoundError, ValueError, subprocess.CalledProcessError) as exc:
            print(f'[RED] {exc}', file=sys.stderr)
            return 1
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
