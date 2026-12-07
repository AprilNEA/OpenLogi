#define _POSIX_C_SOURCE 200809L
#include <linux/input-event-codes.h>
#include <stdio.h>
#include <string.h>
#include <time.h>
#include <wayland-client.h>

#include "virtual-pointer.h"

static struct zwlr_virtual_pointer_manager_v1 *manager;
static struct wl_seat *seat;

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    if (strcmp(interface, "zwlr_virtual_pointer_manager_v1") == 0)
        manager = wl_registry_bind(registry, name, &zwlr_virtual_pointer_manager_v1_interface, 1);
    if (strcmp(interface, "wl_seat") == 0)
        seat = wl_registry_bind(registry, name, &wl_seat_interface, 1);
}

static void global_remove(void *data, struct wl_registry *registry, uint32_t name) {}

int main(void) {
    struct wl_display *display = wl_display_connect(NULL);
    if (!display) return 1;
    struct wl_registry *registry = wl_display_get_registry(display);
    const struct wl_registry_listener listener = {global, global_remove};
    wl_registry_add_listener(registry, &listener, NULL);
    if (wl_display_roundtrip(display) < 0 || !manager || !seat) return 2;

    struct zwlr_virtual_pointer_v1 *pointer =
        zwlr_virtual_pointer_manager_v1_create_virtual_pointer(manager, seat);
    if (wl_display_roundtrip(display) < 0) return 3;

    setvbuf(stdout, NULL, _IOLBF, 0);
    puts("ready");
    char line[80];
    while (fgets(line, sizeof line, stdin)) {
        struct timespec clock;
        clock_gettime(CLOCK_MONOTONIC, &clock);
        uint32_t time = (uint32_t)(clock.tv_sec * 1000 + clock.tv_nsec / 1000000);
        unsigned x, y, extent, pressed;
        if (sscanf(line, "move %u %u %u", &x, &y, &extent) == 3) {
            zwlr_virtual_pointer_v1_motion_absolute(pointer, time, x, y, extent, extent);
        } else if (sscanf(line, "button %u", &pressed) == 1) {
            zwlr_virtual_pointer_v1_button(pointer, time, BTN_LEFT, pressed);
        } else {
            return 4;
        }
        zwlr_virtual_pointer_v1_frame(pointer);
        if (wl_display_roundtrip(display) < 0) return 5;
        puts("ok");
    }

    zwlr_virtual_pointer_v1_destroy(pointer);
    wl_display_disconnect(display);
    return 0;
}
