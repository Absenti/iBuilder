#!/usr/bin/env python3
"""The CRAB archives of tests/fixtures/vk/bar, all of it made up here (upstream's own `pack_crab`, dm/tools/tests/test_vk_shaders.py).

    crab.py <module folder> <out folder>"""
import struct
import sys


def pack_crab(entries):
    body, toc = bytearray(b'CRAB' + struct.pack('<I', 1)), bytearray(struct.pack('<I', len(entries)))
    for name, payload, flags in entries:
        raw = name.encode() + b'\0'
        toc += struct.pack('<IIBH', len(body), len(payload), flags, len(raw)) + raw + struct.pack('<I', 0)
        body += payload
    return bytes(body + toc + struct.pack('<I4s', len(body), b'CAOE'))


source, out = sys.argv[1:]
m = {n: open(f'{source}/{n}.spv', 'rb').read() for n in ('lit', 'pass', 'same', 'split')}
def put(name, data):
    with open(f'{out}/{name}', 'wb') as f: f.write(data)
put('shaders_glsl.bar', pack_crab([
    ('shaders_glsl/lit.frag.spv', m['lit'], 0),
    ('shaders_glsl/pass.vert.SPV', m['pass'], 0),
    ('shaders_glsl/note.txt', b'hello', 0),
    ('shaders_glsl/packed.spv', m['lit'][::-1], 1),   # a compressed member: not one of these
    ('shaders_glsl/again.frag.spv', m['lit'], 0),     # the same module: listed once, under its first name
    ('shaders_glsl/same.frag.spv', m['same'], 0),
    ('shaders_glsl/split.frag.spv', m['split'], 0),
    ('shaders_glsl/cut.frag.spv', m['split'][:-16], 0)]))   # cut inside an instruction
put('data.bar', pack_crab([('data/tex.pvr', b'PVR!' * 8, 0)]))
put('bad.bar', b'CRAB' + struct.pack('<I', 1) + b'truncated')
