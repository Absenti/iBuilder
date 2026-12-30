/* The C shim the Swift app calls: app/gameapp_shim_rust.c, built by `SHIM_ONLY=1 scripts/build-app.sh`.
 *
 * It brings the pieces the Rust core cannot do by itself and that are not .NET: SPIRV-Cross (SPIR-V
 * to MSL), glslang (GLSL games), zsign + OpenSSL (signing a framework with the user's .p12).
 * The shader translator is NOT here: it is the NativeAOT bridge, registered through
 * gameapp_set_xlate().
 */
#ifndef GAMEAPP_SHIM_H
#define GAMEAPP_SHIM_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Same contract as ibuilder_tool_fn / ibuilder_sign_fn in ibuilder.h. */
typedef int (*gameapp_tool_fn)(int argc, const char **argv, char **out_stdout, char **out_stderr);

/* The settings.tsv rows a profile sets for a game, in the game sheet's own vocabulary ("row\tvalue\n" per line: rows among fps, render_scale, mode, upscaler, mip_skip, memless, prewarm;
 * values among the ones the sheet accepts). Empty for "standard" or an unknown profile. Returns the length needed (buf/cap protocol of ibuilder.h); <0 on bad arguments.
 * Defined by the Rust core (declared again in ibuilder.h by the same change; an identical redeclaration is legal C). */
int ibuilder_preset_rows(const char *preset, const char *title_id, char *buf, int cap);

void gameapp_set_xlate(gameapp_tool_fn fn);
int gameapp_spirv_cross(int argc, const char **argv, char **out_stdout, char **out_stderr);
int gameapp_spirv_cross_mem(const uint8_t *spv_bytes, size_t spv_len, int argc, const char **argv, char **out_msl, char **out_stderr);
int gameapp_glslang(int argc, const char **argv, char **out_stdout, char **out_stderr);

int gameapp_sign(void *user, const char *framework_dir, const char *exe, char *mode, int mode_cap,
                 char *identifier, int identifier_cap, char *err, int err_cap);
/* The same with the Keychain's certificate or not at all: an exported app signed ad hoc in its place would lose its memory rights without a word. */
int gameapp_sign_identity(void *user, const char *framework_dir, const char *exe, char *mode, int mode_cap,
                          char *identifier, int identifier_cap, char *err, int err_cap);
int gameapp_sign_adhoc(void *user, const char *framework_dir, const char *exe, char *mode, int mode_cap,
                       char *identifier, int identifier_cap, char *err, int err_cap);
/* Re-sign an already-built framework in place with the Keychain .p12 without reassembling the engine. */
int gameapp_sign_framework_again(const char *framework_dir, const char *exe);

/* Extract leaf X.509 certificate DER from a .p12 using OpenSSL (including legacy provider and MAC-less SideStore exports). */
#define NXPOCKET_P12_WRONG_PASSWORD 1
#define NXPOCKET_P12_UNREADABLE 2
#define NXPOCKET_P12_NO_CERTIFICATE 3
#define NXPOCKET_P12_TOO_LARGE 4
int nxpocket_p12_certificate(const unsigned char *p12, int p12Length, const char *passphrase,
                             unsigned char *der, int derCapacity, int *derLength,
                             char *error, int errorLength);

/* 1 on a GPU without BC textures (iPhone 12-15 and A14-A16 iPads): every boot decodes them on the CPU. */
int gameapp_gpu_bc_textures(void);

/* The signing identity kept in the Keychain: 0 none, 1 present (*p12Len gets its size). */
int gameapp_identity_status(size_t *p12Len);
/* Whether the profile iOS checks this app against lists that certificate: 1 yes, 0 no (iOS refuses every game signed with it, whatever its team), -1 not known (no certificate, a locked
 * phone, no profile). */
int gameapp_certificate_in_profile(void);
/* Where iOS lets a game start without a certificate: "jit", "trollstore", "mac"; "" everywhere else. */
const char *gameapp_relaxed_signing_env(void);
int gameapp_identity_store_bytes(const uint8_t *p12, size_t len, const char *passphrase);

/* The game's CAMetalLayer, before the boot; and the whole chain the way the shim runs it itself
 * (options, callbacks, in-process boot).  The Swift app prefers ibuilder_run_chain with its own
 * options; these are for the player path, which needs the shim's boot bookkeeping. */
void gameapp_set_game_layer(void *layer);
int gameapp_run_chain(void);

#ifdef __cplusplus
}
#endif
#endif /* GAMEAPP_SHIM_H */
