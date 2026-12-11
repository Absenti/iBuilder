import struct,subprocess,sys
from unicorn import *
from unicorn.arm64_const import *
syms={}
for l in subprocess.run(['llvm-nm','coop.elf'],capture_output=True,text=True).stdout.split('\n'):
    p=l.split()
    if len(p)==3: syms[p[2]]=int(p[0],16)
cave=open('coop.bin','rb').read()
CAVE=0x3c461d0
ST=0x4ea4800
mu=Uc(UC_ARCH_ARM64,UC_MODE_ARM)
def mp(a,n): mu.mem_map(a,n)
mp(0x3c46000,0x2000); mu.mem_write(CAVE,cave)
for pg in (0x4c7d000,0x4c7e000,0x4c7f000,0x4e7c000): mp(pg,0x1000)
mp(0x4ea4000,0x4000)
mp(0x10000000,0x100000)    # heap
mp(0x7ff00000,0x100000)    # stack
mp(0x372000,0x1000); mp(0x36f000,0x1000); mp(0x3b4e000,0x1000)   # stubs for CREATE/TAKE/DROP/ORIG
# stubs are 'ret'
RET=0xd65f03c0
for a in (0x372a70,0x36fbd0,0x36fde0,0x3b4e304): mu.mem_write(a,struct.pack('<I',RET))
H=0x10000000
def w32(a,v): mu.mem_write(a,struct.pack('<I',v))
def w64(a,v): mu.mem_write(a,struct.pack('<Q',v))
def r32(a): return struct.unpack('<I',mu.mem_read(a,4))[0]
def r64(a): return struct.unpack('<Q',mu.mem_read(a,8))[0]
def rf(a): return struct.unpack('<f',mu.mem_read(a,4))[0]
# synthetic game data
MGR=H+0x1000; w64(0x4c7e000+0xf30,H+0x500); w64(H+0x500,MGR)   # [[PG_4c7e+0xf30]] = MGR
CTRL0=H+0x2000; CTRL1=H+0x3000
w64(MGR+0xb0,CTRL0); w64(MGR+0x110,CTRL1)
mu.mem_write(CTRL1+0x17d,b'\x01')
# GOT entries
IDENT=H+0x4000; mu.mem_write(IDENT,struct.pack('<9f',1,0,0,0,1,0,0,0,1))
w64(0x4c7d000+0xe00,IDENT)
SCALE=H+0x4100; mu.mem_write(SCALE,struct.pack('<3f',1,1,1)); w64(0x4c7e000+0xb8,SCALE)
EMPTY=H+0x4200; w64(0x4c7d000+0xad0,EMPTY)
MGRP=H+0x4300; w64(0x4c7f000+0x3e0,MGRP); w64(MGRP,H+0x4400)    # actor manager pointer
GUI=H+0x4500; w64(0x4e7c000+0xfa8,GUI); mu.mem_write(GUI+0x5c0,b'\x01')   # child
A1=H+0x5000; w32(A1+0x2c,4); mu.mem_write(A1+0x31c,struct.pack('<3f',10.0,2.0,-3.0))
A2=H+0x6000
REQ=H+0x7000
calls=[]
def hook(uc,addr,size,_):
    if addr==0x372a70:
        x=[uc.reg_read(r) for r in (UC_ARM64_REG_X0,UC_ARM64_REG_X1,UC_ARM64_REG_X2,UC_ARM64_REG_X3,UC_ARM64_REG_X4)]
        sp=uc.reg_read(UC_ARM64_REG_SP)
        calls.append(('create',x,[r64(sp+8*i) for i in range(4)]))
        w32(REQ,3); w64(REQ+8,A2); w64(x[3],REQ)      # request ready at once
    elif addr==0x36fbd0:
        calls.append(('take',uc.reg_read(UC_ARM64_REG_X0),uc.reg_read(UC_ARM64_REG_X1)))
        uc.reg_write(UC_ARM64_REG_X0,A2)
    elif addr==0x36fde0: calls.append(('drop',))
    elif addr==0x3b4e304: calls.append(('orig',uc.reg_read(UC_ARM64_REG_X0)))
mu.hook_add(UC_HOOK_CODE,hook,None,0x372a70,0x372a70)
mu.hook_add(UC_HOOK_CODE,hook,None,0x36fbd0,0x36fbd0)
mu.hook_add(UC_HOOK_CODE,hook,None,0x36fde0,0x36fde0)
mu.hook_add(UC_HOOK_CODE,hook,None,0x3b4e304,0x3b4e304)
SP=0x7ff80000; LR=0x3c46000   # return address: a 'ret to nowhere' sentinel
mu.mem_write(LR,struct.pack('<I',0xd4200000)) # brk
CALLEE=[UC_ARM64_REG_X19,UC_ARM64_REG_X20,UC_ARM64_REG_X21,UC_ARM64_REG_X22,UC_ARM64_REG_X23,UC_ARM64_REG_X24,UC_ARM64_REG_X25,UC_ARM64_REG_X26,UC_ARM64_REG_X27,UC_ARM64_REG_X28,UC_ARM64_REG_X29]
def run(entry,regs):
    for i in range(0,31): mu.reg_write(UC_ARM64_REG_X0+i,0)
    for k,v in regs.items(): mu.reg_write(k,v)
    mu.reg_write(UC_ARM64_REG_SP,SP); mu.reg_write(UC_ARM64_REG_X30,LR)
    mu.reg_write(UC_ARM64_REG_Q0,0)
    try: mu.emu_start(entry,LR,count=5000)
    except UcError as e: print('ERR',e,hex(mu.reg_read(UC_ARM64_REG_PC))); raise
    assert mu.reg_read(UC_ARM64_REG_SP)==SP,'sp unbalanced'
cal={r:0x1000+i for i,r in enumerate(CALLEE)}
ok=True
def chk(c,m):
    global ok
    print(('PASS ' if c else 'FAIL ')+m); ok&=bool(c)
# --- sel before spawn: any actor becomes Link 1, controller 0
for a in (A1,):
    w64(H+0x8000+0x18,a)
    run(syms['sel'],{UC_ARM64_REG_X19:H+0x8000,UC_ARM64_REG_X22:MGR})
    chk(mu.reg_read(UC_ARM64_REG_X20)==CTRL0,'sel: normal Link -> controller 0')
    chk(r64(ST+0)==A1,'sel: Link 1 recorded')
# --- frame hook: drive the state machine
x0v=0xabcd
for f in range(1,400):
    run(syms['sel'],{**cal, UC_ARM64_REG_X0:x0v, UC_ARM64_REG_X19:H+0x8000, UC_ARM64_REG_X22:MGR}); assert mu.reg_read(UC_ARM64_REG_X0)==x0v
    for r in CALLEE:
        if r not in (UC_ARM64_REG_X19,UC_ARM64_REG_X20,UC_ARM64_REG_X22): assert mu.reg_read(r)==cal[r],f'callee reg {r} clobbered at frame {f}'
    assert mu.reg_read(UC_ARM64_REG_X19)==H+0x8000 and mu.reg_read(UC_ARM64_REG_X22)==MGR
    if r64(ST+8): break
chk(r64(ST+8)==A2,'frame hook: Link 2 actor stored (frame %d)'%f)
cr=[c for c in calls if c[0]=='create']
chk(len(cr)==1,'create called once')
if cr:
    x=cr[0][1]; 
    chk(x[0]==H+0x4400,'create: manager = [[GOT]]'); chk(x[4]==1,'create: w4=1')
    chk(cr[0][2]==[0,0,0,0],'create: stack args zero')
    arg=x[2]
    chk(abs(rf(arg)-11.0)<1e-6 and rf(arg+4)==2.0 and rf(arg+8)==-3.0,'arg: position = Link 1 + 1 m x')
    chk(mu.mem_read(arg+0xc,36)==mu.mem_read(IDENT,36),'arg: identity rotation')
    chk(mu.mem_read(arg+0x30,12)==mu.mem_read(SCALE,12),'arg: scale 1,1,1')
    chk(r64(arg+0x40)==EMPTY,'arg: +0x40 empty string')
    chk(mu.mem_read(arg+0x98,1)==b'\x01','arg: +0x98 = 1')
    nm=r64(x[1]); chk(bytes(mu.mem_read(nm,13))==b'Player_Child\x00' and r32(x[1]+8)==13,'name = Player_Child (child)')
    chk(x[3]==ST+0x18,'handle slot in state page')
chk([c for c in calls if c[0]=='take']==[('take',REQ,1)],'take(request,1)')
chk(r32(ST+0x10)==3,'phase 3 running')
# --- sel for Link 2 and Link 1
w64(H+0x8000+0x18,A2); run(syms['sel'],{UC_ARM64_REG_X19:H+0x8000,UC_ARM64_REG_X22:MGR})
chk(mu.reg_read(UC_ARM64_REG_X20)==CTRL1,'sel: Link 2 -> controller 1')
w64(MGR+0x110,0); run(syms['sel'],{UC_ARM64_REG_X19:H+0x8000,UC_ARM64_REG_X22:MGR})
chk(mu.reg_read(UC_ARM64_REG_X20)==CTRL0,'sel: Link 2 without controller 1 -> falls back to 0'); w64(MGR+0x110,CTRL1)
w64(H+0x8000+0x18,A1); run(syms['sel'],{UC_ARM64_REG_X19:H+0x8000,UC_ARM64_REG_X22:MGR})
chk(mu.reg_read(UC_ARM64_REG_X20)==CTRL0 and r64(ST)==A1,'sel: Link 1 still controller 0 after spawn')
# --- guards
for name,movk,val in (('g_pos',0xbf03,0x1fb5),('g_dir',0xadf5,0x0650)):
    run(syms[name],{UC_ARM64_REG_X21:A2,UC_ARM64_REG_X3:val})
    chk(mu.reg_read(UC_ARM64_REG_X3)&0xffffffff==0,name+': Link 2 -> hash 0')
    run(syms[name],{UC_ARM64_REG_X21:A1,UC_ARM64_REG_X3:val})
    chk(mu.reg_read(UC_ARM64_REG_X3)&0xffffffff==(movk<<16|val),name+': Link 1 -> full hash')
w64(H+0x9000+0x1f0,0x1234)
run(syms['g_slot'],{UC_ARM64_REG_X21:A2,UC_ARM64_REG_X24:H+0x9000,UC_ARM64_REG_X8:7})
chk(mu.reg_read(UC_ARM64_REG_X8)==0,'g_slot: Link 2 -> 0')
run(syms['g_slot'],{UC_ARM64_REG_X21:A1,UC_ARM64_REG_X24:H+0x9000,UC_ARM64_REG_X8:7})
chk(mu.reg_read(UC_ARM64_REG_X8)==0x1234,'g_slot: Link 1 -> original value')
# --- Link 1 loses state 4 (scene change): forget Link 2
w32(A1+0x2c,6)
run(syms['sel'],{**cal, UC_ARM64_REG_X0:1, UC_ARM64_REG_X19:H+0x8000, UC_ARM64_REG_X22:MGR})
chk(r64(ST+8)==0 and r32(ST+0x10)==0,'Link 1 gone: Link 2 forgotten, phase 0')
# --- adult age
w32(A1+0x2c,4); mu.mem_write(GUI+0x5c0,b'\x00'); calls.clear()
for f in range(400):
    run(syms['sel'],{**cal, UC_ARM64_REG_X0:1, UC_ARM64_REG_X19:H+0x8000, UC_ARM64_REG_X22:MGR})
    if r64(ST+8): break
cr=[c for c in calls if c[0]=='create']
chk(cr and bytes(mu.mem_read(r64(cr[0][1][1]),13))==b'Player_Adult\x00','adult name when GameUI says adult')
print('ALL PASS' if ok else 'FAILURES')
sys.exit(0 if ok else 1)
