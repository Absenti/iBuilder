//! METAL GEAR SOLID: Peace Walker - Master Collection Version, Program 1 (Western 010099801C4FA001, Japanese 0100C6F01C4F8001): `MATCH_STUBS` of their
//! `dm/games/<id>/patches.py`, which import engine_patches.py's render-thread synchronization rule (its stub is ported in `engine.rs`).
//!
//! Their code digest covers only the import (`tools/gen_patch_tables.py` digests the statements of the profile's own file): a change of the stub in
//! engine_patches.py does not change it, so the port of `engine::peace_walker_render_thread_sync_stub` is checked against engine_patches.py by hand.

use crate::stubs::RulePort;
use crate::stubs_games::GamePort;
use crate::stubs_games::engine::{
    locate_peace_walker_render_thread_sync, peace_walker_render_thread_sync_stub,
};

const RULES: &[(&str, &[RulePort])] = &[(
    "main",
    &[RulePort {
        stub: peace_walker_render_thread_sync_stub,
        find: None,
        locate: Some(locate_peace_walker_render_thread_sync),
    }],
)];

pub static PORT: GamePort = GamePort {
    profile: "010099801C4FA001",
    digest: "0705de0a3a9783a0",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};

pub static PORT_JP: GamePort = GamePort {
    profile: "0100C6F01C4F8001",
    digest: "0705de0a3a9783a0",
    frame_step: &[],
    stubs: &[],
    match_frame_step: &[],
    match_stubs: RULES,
};
