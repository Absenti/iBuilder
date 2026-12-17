#include "../host_profile.h"
#include <stdlib.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "host_profile_test:%d: %s\n", __LINE__, #x); exit(1); } } while (0)

int main(void)
{
    char out[256];
    CHECK(host_profile_path("/private/var/X/LiveContainer.app/LiveContainer", out, sizeof out) == 0);
    CHECK(strcmp(out, "/private/var/X/LiveContainer.app/embedded.mobileprovision") == 0);
    CHECK(host_profile_path("LiveContainer", out, sizeof out) == -1 && out[0] == 0);
    CHECK(host_profile_path(NULL, out, sizeof out) == -1);
    char small[8];
    CHECK(host_profile_path("/a/b", small, sizeof small) == -1 && small[0] == 0);

    uint8_t blob[16] = { 0xfa, 0xde, 0x71, 0x71, 0, 0, 0, 12, '<', 'a', '/', '>' };
    size_t n = 99;
    const uint8_t *xml = entitlements_blob_xml(blob, sizeof blob, &n);
    CHECK(xml == blob + 8 && n == 4);
    CHECK(entitlements_blob_xml(blob, 11, &n) == NULL && n == 0);      /* cut */
    blob[7] = 8;
    CHECK(entitlements_blob_xml(blob, sizeof blob, &n) == NULL);       /* empty */
    blob[7] = 12; blob[0] = 0;
    CHECK(entitlements_blob_xml(blob, sizeof blob, &n) == NULL);       /* other magic */

    static const char prov[] = "\x30\x82junk<?xml version=\"1.0\"?><plist><dict/></plist>\xa0sig";
    xml = profile_xml((const uint8_t *) prov, sizeof prov - 1, &n);
    CHECK(xml != NULL && n == strlen("<?xml version=\"1.0\"?><plist><dict/></plist>"));
    CHECK(profile_xml((const uint8_t *) prov, 30, &n) == NULL && n == 0);
    CHECK(profile_xml((const uint8_t *) "x", 1, &n) == NULL);
    puts("host_profile: ok");
    return 0;
}
