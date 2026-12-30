#!/usr/bin/env python3
"""What tools/make_vk_fixtures.sh cannot make with glslang alone, all of it made up here.

    more.py modes <in.spv> <out.spv> <mode>...   the module with those execution modes on its entry point, as DXVK puts them on a tessellation control stage
    more.py boxes <module folder> <out folder>   1.spv .. 7.spv in every container vk_shaders.py opens: a UCFB archive, two FSL binaries, a Hovercraft .dtz (and a
                                                 cut one), a bgfx v6 and a v8 material"""
import struct
import subprocess
import sys
import zlib


def modes(source, out, names):
    text = subprocess.run(['spirv-dis', source], capture_output=True, text=True, check=True).stdout.split('\n')
    at = next(i for i, l in enumerate(text) if 'OpExecutionMode' in l)
    entry = text[at].split()[1]
    text[at:at] = [f'OpExecutionMode {entry} {m}' for m in names]
    subprocess.run(['spirv-as', '--preserve-numeric-ids', '-o', out], input='\n'.join(text), text=True, check=True)


def chunk(tag, payload):
    return tag + struct.pack('<I', len(payload)) + payload + b'\0' * (-len(payload) % 4)


def shader(tag, spv):
    return chunk(tag, struct.pack('<I', len(spv)) + spv)


def ucfb(vs, ps):
    pipe = chunk(b'PIPE', chunk(b'VSP_', chunk(b'BIN_', shader(b'VS__', vs))) + chunk(b'PSP_', shader(b'PS__', ps)) + chunk(b'PS__', b'tiny'))
    return chunk(b'ucfb', chunk(b'tex_', b'odd') + chunk(b'SHDR', pipe) + shader(b'VS__', ps)[:8])


def fsl(header, modules):
    entries, body, at = [], b'', header + 24 * len(modules)
    for i, m in enumerate(modules):
        entries.append(struct.pack('<QQQ', i, at + len(body), len(m)))
        body += m
    return b'@FSL' + struct.pack('<I', len(modules)) + b'\0' * (header - 8) + b''.join(entries) + body


def record(name, payload):
    mark = b'\xc7\x71\x16\x3e\x00\x00\xf8\x81'
    return mark + b'\0' * 12 + struct.pack('<HHH', len(name), len(payload) >> 16, len(payload) & 0xffff) + name + payload


def material(tag, version, spv):
    uniform = bytes([5]) + b'bones' + bytes(9 - 1 if version >= 8 else 7 - 1)
    blob = tag + bytes([version]) + b'\x11\x22\x33\x44' * 2 + struct.pack('<H', 1) + uniform + struct.pack('<I', len(spv)) + spv
    return struct.pack('<Q', 0x0A11DA1A) + b'\0' * 24 + blob + b'\0' * 12


def boxes(source, out):
    m = [open(f'{source}/{i}.spv', 'rb').read() for i in range(1, 8)]
    def put(name, data):
        with open(f'{out}/{name}', 'wb') as f: f.write(data)
    put('level.lvl', ucfb(m[0], m[1]))
    put('new.fsl', fsl(36, [m[2], b'DXBC' + b'\0' * 28]))
    put('old.fsl', fsl(12, [m[3]]))
    archive = b'head' + record(b'rom.n64\0', b'\x80\x37\x12\x40' * 8) + record(b'no-end', m[0]) + record(b'shaders/n64.frag.SPV\0', m[4])
    put('title.DTZ', zlib.compress(archive))
    put('cut.dtz', zlib.compress(record(b'x.spv\0', m[0]))[:-4])
    put('v6.material.bin', material(b'VSH', 6, m[5]))
    put('v8.material.bin', material(b'FSH', 8, m[6]))


if sys.argv[1] == 'modes': modes(sys.argv[2], sys.argv[3], sys.argv[4:])
else: boxes(sys.argv[2], sys.argv[3])
