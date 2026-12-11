// Local co-op, iteration 1: a second Player (Link 2) on controller 1, one shared camera.
// Linked at the module offset of the free page padding after main's text: 0x3c461d0.
// Offsets below are main (module) offsets; build e0f3ccfaf50065ae4ea01eb5aeb13b1a.

// ST (our scratch, inside the host's zeroed 16 KB frame-step state page 0x4ea4000) and the GOT/data pages come from --defsym
.extern ST
.extern PG_4c7d
.extern PG_4c7e
.extern PG_4c7f
.extern PG_4e7c
.equ ST_P1,     0x00             // Link 1's actor (last Player actor the input step saw that is not Link 2)
.equ ST_P2,     0x08             // Link 2's actor (0 = none)
.equ ST_PHASE,  0x10             // 0 idle, 1 create, 2 wait, 3 running
.equ ST_TIMER,  0x14             // frames in the current phase
.equ ST_SLOT,   0x18             // create handle slot (create request pointer)
.equ ST_NAME,   0x30             // name struct { char *p; int len }
.equ ST_NAMEBUF,0x40             // 16 bytes, the actor name, writable
.equ ST_ARG,    0x100            // 0x100 bytes, create argument

.extern CREATE         // requestCreateActorAsync
.extern TAKE         // take the created actor (request, 1, 0)
.extern DROP         // drop a request (request)

.text
.balign 4
.global start
start:

// ---------------------------------------------------------------- Link 2's state machine
// Run from `sel` on every frame Link 1's input step runs (an actor's own update: the game itself calls the create function from its AI nodes,
// SeqExecuteCreateActor 0x32bca10). The once-per-frame call in moduleCalc_ (0x3b4e300) cannot be hooked: the rewriter fingerprints it
// (editing it loses the host's frame step, dynamic resolution and aspect handling).
p2_step:
    stp   x29, x30, [sp, #-0x40]!
    mov   x29, sp
    stp   x19, x20, [sp, #0x10]
    stp   x21, x22, [sp, #0x20]
    adrp  x19, ST
    add   x19, x19, :lo12:ST
    ldr   x20, [x19, #ST_P1]
    cbz   x20, out
    // Link 1 must be present (state 4); if not, forget Link 2 and wait
    ldr   w0, [x20, #0x2c]
    cmp   w0, #4
    b.eq  p1_ok
    str   xzr, [x19, #ST_P2]
    str   xzr, [x19, #ST_SLOT]
    str   wzr, [x19, #ST_PHASE]
    str   wzr, [x19, #ST_TIMER]
    b     out
p1_ok:
    ldr   w0, [x19, #ST_TIMER]
    add   w0, w0, #1
    str   w0, [x19, #ST_TIMER]
    ldr   w1, [x19, #ST_PHASE]
    cbz   w1, ph0
    cmp   w1, #1
    b.eq  ph1
    cmp   w1, #2
    b.eq  ph2
    b     out                       // phase 3: running

ph0:                                // idle: wait 3 s of a steady Link 1 and a connected controller 1
    cmp   w0, #180
    b.lo  out
    adrp  x2, PG_4c7e
    ldr   x2, [x2, #0xf30]
    ldr   x2, [x2]
    cbz   x2, out
    ldr   x2, [x2, #0x110]          // controller 1
    cbz   x2, out
    ldrb  w3, [x2, #0x17d]          // its Npad style: 0 = no pad
    cbz   w3, out
    mov   w1, #1
    str   w1, [x19, #ST_PHASE]
    str   wzr, [x19, #ST_TIMER]
    b     out

ph1:                                // build the create argument and ask for Player_<Age>
    add   x21, x19, #ST_ARG
    mov   x1, x21
    mov   w2, #8
1:  stp   xzr, xzr, [x1], #0x20     // zero 0x100 bytes (8 x 32)
    stp   xzr, xzr, [x1, #-0x10]
    subs  w2, w2, #1
    b.ne  1b
    // position: Link 1's place + 1 m on x
    ldr   s0, [x20, #0x31c]
    fmov  s1, #1.0
    fadd  s0, s0, s1
    str   s0, [x21]
    ldr   w1, [x20, #0x320]
    str   w1, [x21, #4]
    ldr   w1, [x20, #0x324]
    str   w1, [x21, #8]
    // rotation: identity, 0x24 bytes from the game's table (GOT 0x4c7de00)
    adrp  x1, PG_4c7d
    ldr   x1, [x1, #0xe00]
    .irp  i, 0, 4, 8, 12, 16, 20, 24, 28, 32
    ldr   w2, [x1, #\i]
    str   w2, [x21, #(0xc + \i)]
    .endr
    // scale: 12 bytes at [GOT 0x4c7e0b8]
    adrp  x1, PG_4c7e
    ldr   x1, [x1, #0xb8]
    ldr   x2, [x1]
    ldr   w3, [x1, #8]
    str   x2, [x21, #0x30]
    str   w3, [x21, #0x38]
    // +0x40: the game's empty string, as the other callers set it
    adrp  x1, PG_4c7d
    ldr   x1, [x1, #0xad0]
    str   x1, [x21, #0x40]
    mov   w1, #1
    strb  w1, [x21, #0x98]
    // age from GameUI (+0x5c0: 1 = child); default child
    adrp  x1, PG_4e7c
    ldr   x1, [x1, #0xfa8]
    adrp  x4, name_child
    add   x4, x4, :lo12:name_child
    cbz   x1, 2f
    ldrb  w2, [x1, #0x5c0]
    cbnz  w2, 2f
    adrp  x4, name_adult
    add   x4, x4, :lo12:name_adult
2:  ldr   q0, [x4]
    str   q0, [x19, #ST_NAMEBUF]
    add   x1, x19, #ST_NAMEBUF
    str   x1, [x19, #ST_NAME]
    mov   w1, #13
    str   w1, [x19, #(ST_NAME + 8)]
    str   xzr, [x19, #ST_SLOT]
    // create(manager, &name, &arg, &slot, 1, 0, 0, 0), three zero stack words
    adrp  x0, PG_4c7f
    ldr   x0, [x0, #0x3e0]
    ldr   x0, [x0]
    add   x1, x19, #ST_NAME
    mov   x2, x21
    add   x3, x19, #ST_SLOT
    mov   w4, #1
    mov   x5, xzr
    mov   x6, xzr
    mov   x7, xzr
    sub   sp, sp, #0x20
    stp   xzr, xzr, [sp]
    stp   xzr, xzr, [sp, #0x10]
    bl    CREATE
    add   sp, sp, #0x20
    mov   w1, #2
    str   w1, [x19, #ST_PHASE]
    str   wzr, [x19, #ST_TIMER]
    b     out

ph2:                                // wait for the request to be ready (state 3), take the actor
    ldr   x21, [x19, #ST_SLOT]
    cbz   x21, 4f
    ldr   w1, [x21]
    and   w1, w1, #0xffff
    cmp   w1, #3
    b.eq  3f
    cmp   w1, #4                    // dropped or failed: let go, retry later
    b.lo  5f
    mov   x0, x21
    bl    DROP
    b     4f
5:  ldr   w0, [x19, #ST_TIMER]      // still working: give up after ten seconds
    cmp   w0, #600
    b.lo  out
4:  str   xzr, [x19, #ST_SLOT]
    str   wzr, [x19, #ST_PHASE]
    str   wzr, [x19, #ST_TIMER]
    b     out
3:  mov   x0, x21
    mov   w1, #1
    mov   x2, xzr
    bl    TAKE
    str   xzr, [x19, #ST_SLOT]
    cbz   x0, 4b
    str   x0, [x19, #ST_P2]
    mov   w1, #3
    str   w1, [x19, #ST_PHASE]
    str   wzr, [x19, #ST_TIMER]
out:
    ldp   x19, x20, [sp, #0x10]
    ldp   x21, x22, [sp, #0x20]
    ldp   x29, x30, [sp], #0x40
    ret

// ---------------------------------------------------------------- controller select (replaces `ldr x20,[x22,#0xb0]` at 0x574b44)
// In: x19 = Player component, x22 = input manager. Out: x20 = controller. Clobbers x16, x17.
sel:
    ldr   x16, [x19, #0x18]         // this Player's actor
    adrp  x17, ST
    add   x17, x17, :lo12:ST
    ldr   x20, [x17, #ST_P2]
    cmp   x20, x16
    b.eq  sel_p2
    str   x16, [x17, #ST_P1]        // not Link 2: remember it as Link 1 and run the state machine
    stp   x29, x30, [sp, #-0x20]!   // (x0 is the result of the call just before this site: kept; all else caller-saved is dead there)
    mov   x29, sp
    str   x0, [sp, #0x10]
    bl    p2_step
    ldr   x0, [sp, #0x10]
    ldp   x29, x30, [sp], #0x20
    ldr   x20, [x22, #0xb0]
    ret
sel_p2:
    ldr   x20, [x22, #0x110]        // controller 1
    cbnz  x20, 6f
    ldr   x20, [x22, #0xb0]         // no controller 1: fall back to controller 0
6:  ret

// ---------------------------------------------------------------- guards: only Link 1 writes the game-wide player slots
// x21 = the actor in the Player's frame step. Each keeps the original instruction's effect, then blanks it for Link 2.
g_pos:                              // 0x608220: movk w3,#0xbf03,lsl #16
    movk  w3, #0xbf03, lsl #16
    b     g_w3
g_dir:                              // 0x60827c: movk w3,#0xadf5,lsl #16
    movk  w3, #0xadf5, lsl #16
g_w3:
    str   x16, [sp, #-16]!
    adrp  x16, ST
    add   x16, x16, :lo12:ST
    ldr   x16, [x16, #ST_P2]
    cmp   x16, x21
    csel  w3, wzr, w3, eq
    ldr   x16, [sp], #16
    ret
g_slot:                             // 0x6082c4: ldr x8,[x24,#0x1f0]
    ldr   x8, [x24, #0x1f0]
    str   x16, [sp, #-16]!
    adrp  x16, ST
    add   x16, x16, :lo12:ST
    ldr   x16, [x16, #ST_P2]
    cmp   x16, x21
    csel  x8, xzr, x8, eq
    ldr   x16, [sp], #16
    ret

.balign 16
name_child: .asciz "Player_Child"
.balign 16
name_adult: .asciz "Player_Adult"
.balign 16
.global end
end:
