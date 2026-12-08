// The C the Swift app talks to: the Rust chain's ABI and the HyperCore contract.
// Both are hand-written headers; nothing generated is involved.
#import "ibuilder.h"
#import "hyper_abi.h"
#import "gameapp_shim.h"
// APFS cloning for the save snapshots (Storage.swift / Saves).  Hand-written, like the rest.
#import "clone_shim.h"
// The player screen and the external display: the host's touch gamepad, its TV layout, its in-game menu (External/GameScreen.swift).
#import "gameapp_ui_shim.h"
