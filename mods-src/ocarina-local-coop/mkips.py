import struct,subprocess,sys
S='/tmp/claude-0/-home-claude/0b9bfe82-9e95-55ec-87be-21070fdf5c6a/scratchpad'
nso=open(sys.argv[1],'rb').read()
syms={}
for l in subprocess.run(['llvm-nm','coop.elf'],capture_output=True,text=True).stdout.split('\n'):
    p=l.split()
    if len(p)==3: syms[p[2]]=int(p[0],16)
cave=open('coop.bin','rb').read()
def enc(op,src,dst):
    off=(dst-src)>>2
    assert -(1<<25)<=off<(1<<25) and not (dst-src)&3
    return struct.pack('<I',op|(off&0x3ffffff))
B,BL=0x14000000,0x94000000
sites=[(0x574b44,0xf9405ad4,BL,'sel'),(0x608220,0x72b7e063,BL,'g_pos'),
       (0x60827c,0x72b5bea3,BL,'g_dir'),(0x6082c4,0xf940fb08,BL,'g_slot')]
recs=[(0x3c461d0,cave)]
for o,orig,op,sym in sites:
    have=struct.unpack_from('<I',nso,0x104+o)[0]
    assert have==orig,(hex(o),hex(have))
    recs.append((o,enc(op,o,syms[sym])))
out=b'IPS32'
for o,b in recs: out+=struct.pack('>IH',o+0x100,len(b))+b
out+=b'EEOF'
open(sys.argv[2],'wb').write(out); print(len(out),'bytes,',len(recs),'records')
