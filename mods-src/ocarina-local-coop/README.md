# Ocarina local co-op, iteration 1

Second Link on controller 2, in one app instance, sharing one camera. Split view is a later iteration.

Game: Ocarina of Time remake, title `0400486024DEC000`, `main` build id `e0f3ccfaf50065ae4ea01eb5aeb13b1a` (other builds are not patched).

## Use
Copy `mod/` as a mod folder (it holds `exefs/e0f3ccfa….ips`) into the game's mods, enable it, then rebuild in iBuilder (code patches apply at build time).
Needs the fork's `grow_into_gaps` change: the code lives in the free padding after `main`'s text (0x3c461d0..0x3c47000). It shares that padding with Snail's Character Select, so the two cannot be enabled together.

## What it does (all offsets are `main` module offsets)
- `0x574b44` (Player input step): `bl sel`. Link 1 reads controller 0 as before; Link 2 reads controller 1 (`[mgr+0x110]`, the game's own `getController(1)`), falling back to controller 0 if there is none. For Link 1 it also runs the state machine.
- State machine (`p2_step`): when Link 1 has been present for 3 s and controller 1 reports a pad (`+0x17d` non-zero), it creates `Player_Child` / `Player_Adult` (by GameUI `+0x5c0`) 1 m beside Link 1 with the game's own create call `0x372a70`, as the walker `0x9456b0` does, polls the request, and takes the actor with `0x36fbd0`. If Link 1 leaves (state not 4) it forgets Link 2 and spawns again later.
- `0x608220`, `0x60827c`, `0x6082c4` (Player frame step): only Link 1 writes the game-wide position, facing and save-position slots (Squadala patches 0078/0080).
- State is kept at `0x4ea4800` inside the host's zeroed frame-step page.

## Not here
No split view, no per-player camera, no puppet pack (local players are the game's own `Player_<Age>`), and the guards for online remote copies.

## Rebuild / test
`./build.sh` (clang + ld.lld) makes `coop.bin`; `python3 mkips.py <main NSO> mod/exefs/<id>.ips` writes the patch and checks the original words; `python3 emu_test.py` runs the stubs in a Unicorn ARM64 emulator against synthetic game state (28 checks).

## Verified / not verified
Verified: the stubs pass the emulator tests; the real iBuilder patch step plus the rewriter on the real `main` leave every rewriter table identical (frame step 23, cuts 27, gates 66) apart from TEXT_END, and the output image differs from the baseline only at the 4 sites and the cave.
Not verified: anything on a device. Unknown until a run: whether controller 1 is fed by Npad No2, whether the game accepts a second Player, and what a second Player needs beyond these guards.
Do not hook `0x3b4e300` or `moduleCalc_` (`0x6e6be0`): the rewriter fingerprints them and the host frame step is lost.
