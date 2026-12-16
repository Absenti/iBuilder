#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "../relaxed_signing.h"

static int g_checks = 0;
static int g_failures = 0;

static void check_str(const char *name, const char *got, const char *want)
{
    g_checks++;
    int ok = (got == NULL && want == NULL) || (got != NULL && want != NULL && strcmp(got, want) == 0);
    if (!ok) {
        g_failures++;
        fprintf(stderr, "FAIL %s: got=%s want=%s\n", name, got ? got : "NULL", want ? want : "NULL");
    }
}

static void check_int(const char *name, int got, int want)
{
    g_checks++;
    if (got != want) {
        g_failures++;
        fprintf(stderr, "FAIL %s: got=%d want=%d\n", name, got, want);
    }
}

int main(void)
{
    /* relaxed_signing_env: none */
    check_str("none", relaxed_signing_env(0, 0, 0), NULL);
    check_str("other cs flags without CS_DEBUGGED", relaxed_signing_env(0x00000001U | 0x04000000U, 0, 0), NULL);

    /* relaxed_signing_env: individual signals */
    check_str("jit only", relaxed_signing_env(CS_DEBUGGED, 0, 0), "jit");
    check_str("jit with other flags", relaxed_signing_env(CS_DEBUGGED | 0x20000001U, 0, 0), "jit");
    check_str("trollstore only", relaxed_signing_env(0, 1, 0), "trollstore");
    check_str("mac only", relaxed_signing_env(0, 0, 1), "mac");

    /* relaxed_signing_env: priority trollstore > mac > jit */
    check_str("trollstore beats jit+mac", relaxed_signing_env(CS_DEBUGGED, 1, 1), "trollstore");
    check_str("trollstore beats jit", relaxed_signing_env(CS_DEBUGGED, 1, 0), "trollstore");
    check_str("mac beats jit", relaxed_signing_env(CS_DEBUGGED, 0, 1), "mac");
    check_str("trollstore beats mac", relaxed_signing_env(0, 1, 1), "trollstore");

    /* trollstore_marker_path: standard bundle path */
    char buf[256];
    check_int("standard rc", trollstore_marker_path("/var/containers/Bundle/Application/UUID/iBuilderNX.app", buf, sizeof buf), 0);
    check_str("standard path", buf, "/var/containers/Bundle/Application/UUID/_TrollStore");

    /* trailing slashes */
    check_int("trailing slash rc", trollstore_marker_path("/var/containers/Bundle/Application/UUID/iBuilderNX.app/", buf, sizeof buf), 0);
    check_str("trailing slash path", buf, "/var/containers/Bundle/Application/UUID/_TrollStore");

    /* root-level bundle */
    check_int("root bundle rc", trollstore_marker_path("/iBuilderNX.app", buf, sizeof buf), 0);
    check_str("root bundle path", buf, "/_TrollStore");

    /* invalid / too small */
    check_int("null bundle", trollstore_marker_path(NULL, buf, sizeof buf), -1);
    check_int("empty bundle", trollstore_marker_path("", buf, sizeof buf), -1);
    check_int("no slash", trollstore_marker_path("iBuilderNX.app", buf, sizeof buf), -1);
    char tiny[8];
    check_int("buffer too small", trollstore_marker_path("/var/containers/App.app", tiny, sizeof tiny), -1);
    check_str("buffer cleared on truncation", tiny, "");

    printf("relaxed_signing_test: %d checks, %d failures\n", g_checks, g_failures);
    return g_failures == 0 ? 0 : 1;
}
