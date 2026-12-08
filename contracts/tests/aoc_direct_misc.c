/* The add-on content LISTING of the patched host (dm/host/hle_misc.c: nn::aoc::CountAddOnContent / ListAddOnContent), compiled as the host compiles it, for
 * contracts/tests/aoc_direct_test.c (scripts/test-aoc-direct.sh).  hle_misc.c's service functions are static and registered in the "swforce" section by their mangled
 * names, which is how the guest reaches them and how the test finds them (dm/host/tests/t_pctl.c does the same).  The few host symbols hle_misc.c refers to are stubbed
 * here; nothing of them is reached by the add-on content calls. */
#include "dm/host/hle_misc.c"

void dm_applet_enter(const char *name) { (void)name; }
void dm_applet_leave(void) {}
void hle_bind_system_event(void *g, int autoclear) { (void)g; (void)autoclear; }
uint32_t dm_native_image_blank(uint32_t w, uint32_t h) { (void)w; (void)h; return 0; }
void dm_native_image_blank_free(uint32_t handle) { (void)handle; }
/* the module table (loader.c): no guest module in this test, nothing asks for one */
module_t *module_of(const void *p) { (void)p; return NULL; }
