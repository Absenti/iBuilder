/* The shim's entries into the loaded engine host that the player screen and the external display use
 * (app/gameapp_shim_rust.c, from load/front_pad.m and load/front_tv.m).  A host loaded later than the call,
 * or one that predates an entry, answers NULL / 0: callers ask again or fall back. */
#ifndef GAMEAPP_UI_SHIM_H
#define GAMEAPP_UI_SHIM_H

#ifdef __cplusplus
extern "C" {
#endif

/* A retained UIView (the caller owns it), or NULL: *why 0 made, 1 the host is not loaded yet, 2 no gamepad in this host. */
void *gameapp_pad_create(double width, double height, int *why);
/* Lays the pad over the view and writes the picture's rectangle (x, y, w, h) into out[4]; 0 when the host has no layout entry.  pad may be NULL (rectangle only). */
int gameapp_pad_layout(void *pad, double width, double height, double top, double left, double bottom, double right, double *out);
/* The phone as the controller while the picture is on an external display. */
int gameapp_pad_layout_tv(void *pad, double width, double height);
/* Tells the host that the picture is on (1) or no longer on (0) an external display. */
int gameapp_tv_attached(int on);
/* The host's in-game menu (the gear's), a retained UIMenu, or NULL. */
void *gameapp_game_menu(void);

#ifdef __cplusplus
}
#endif
#endif
