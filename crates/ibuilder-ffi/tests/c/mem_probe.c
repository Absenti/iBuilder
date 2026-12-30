/* mem_probe.c -- prints what the memory / address-space / entitlement functions of the ABI return in the process it runs in (a Mac, the iOS simulator, a device).
 *   xcrun --sdk iphonesimulator clang -arch arm64 -target arm64-apple-ios14.0-simulator -Icrates/ibuilder-ffi/include mem_probe.c libibuilder_ffi.a -framework CoreFoundation -o mem_probe
 *   xcrun simctl spawn <booted sim udid> ./mem_probe <a writable folder>
 */
#include "ibuilder.h"
#include <stdio.h>
#include <stdlib.h>
#include <dlfcn.h>

int main(int argc, char **argv)
{
    const char *docs = argc > 1 ? argv[1] : ".";
    char line[256];
    ibuilder_mem_line(docs, line, sizeof line);
    printf("mem_line: %s\n", line);
    /* allocate and touch 256 MiB: the line must reflect it */
    size_t n = 256u << 20;
    volatile char *p = malloc(n);
    for (size_t i = 0; i < n; i += 4096) p[i] = 1;
    ibuilder_mem_line(docs, line, sizeof line);
    printf("after touching 256 MiB: %s\n", line);
    free((void *) p);
    printf("dlsym(os_proc_available_memory): %s\n", dlsym(RTLD_DEFAULT, "os_proc_available_memory") ? "present" : "absent");
    printf("available_bytes: %lld (-1 = no jetsam ceiling here)\n", (long long) ibuilder_available_bytes());
    ibuilder_address_space a;
    int rc = ibuilder_address_space_info(&a);
    printf("address_space: rc %d, free %.2f GB, largest hole %.2f GB, extended %d, increased_memory %d, get_task_allow %d\n", rc, a.free_total / 1073741824.0, a.largest / 1073741824.0, a.extended, a.increased_memory, a.get_task_allow);
    char id[256];
    ibuilder_self_identifier(id, sizeof id);
    printf("self_identifier: %s\n", id);
    return 0;
}
