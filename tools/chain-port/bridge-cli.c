// bridge-cli.c -- the NativeAOT shader bridge (shader-bridge/, the translator the app embeds) driven as the engine's `dmsh_xlate` command line, on the Mac:
//   bridge-cli <RyujinxShaderBridge dylib built for osx-arm64> <dmsh_xlate arguments...>
// It dlopens the bridge, calls hc_ryujinx_translate(argc, argv, &out, &err) with a program name and the arguments after the dylib, prints what the translator
// printed and exits with its status. With a wrapper named dmsh_xlate in an engine-shaped folder, the Rust build runs the bridge's own code where it ran upstream's binary, so the
// two translators can be compared on a whole game (docs/SHADER-CHAIN-PORT.md).
// Build: cc -O2 -o bridge-cli tools/chain-port/bridge-cli.c
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>

typedef int (*translate_fn)(int argc, char **argv, char **out_stdout, char **out_stderr);
typedef void (*free_fn)(char *text);

int main(int argc, char **argv) {
    if (argc < 2) { fprintf(stderr, "usage: bridge-cli <bridge dylib> <dmsh_xlate arguments...>\n"); return 2; }
    void *h = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!h) { fprintf(stderr, "bridge-cli: dlopen %s: %s\n", argv[1], dlerror()); return 2; }
    translate_fn tr = (translate_fn)dlsym(h, "hc_ryujinx_translate");
    free_fn fr = (free_fn)dlsym(h, "hyper_shader_bridge_free");
    if (!tr || !fr) { fprintf(stderr, "bridge-cli: the bridge exports no hc_ryujinx_translate / hyper_shader_bridge_free\n"); return 2; }
    char *out = NULL, *err = NULL;
    int rc = tr(argc - 1, argv + 1, &out, &err);   // the program name first (the dylib path stands for it), as ibuilder_tool_fn passes it: the bridge drops it
    if (out) { fputs(out, stdout); fr(out); }
    if (err) { fputs(err, stderr); fr(err); }
    return rc;
}
