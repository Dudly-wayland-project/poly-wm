/* Window startup/rendering regression client (GPL-3.0-or-later).
 * Like Kitty, map a viewport-scaled single-pixel buffer before replacing it
 * with a normal shm buffer. Stdin controls when that replacement happens.
 */
#define _GNU_SOURCE
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <wayland-client.h>
#include "xdg-shell-client-protocol.h"
#include "xdg-decoration-client-protocol.h"
#include "viewporter-client-protocol.h"
#include "single-pixel-buffer-client-protocol.h"

static struct wl_display *display;
static struct wl_compositor *compositor;
static struct wl_shm *shm;
static struct xdg_wm_base *wm;
static struct wp_viewporter *viewporter;
static struct wp_single_pixel_buffer_manager_v1 *pixels;
static struct zxdg_decoration_manager_v1 *decorations;
static struct wl_surface *surface;
static struct xdg_surface *xdg;
static struct wp_viewport *viewport;
static struct wl_buffer *solid;
static struct wl_buffer *texture;
static bool use_solid = true;
static bool mapped = true;
static int width = 320, height = 240, first_width, first_height;
static unsigned configures;

static void ping(void *data, struct xdg_wm_base *base, uint32_t serial) {
    (void)data;
    xdg_wm_base_pong(base, serial);
}
static const struct xdg_wm_base_listener wm_listener = {.ping = ping};

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    (void)data;
    (void)version;
    if (strcmp(interface, "wl_compositor") == 0)
        compositor = wl_registry_bind(registry, name, &wl_compositor_interface, 4);
    else if (strcmp(interface, "wl_shm") == 0)
        shm = wl_registry_bind(registry, name, &wl_shm_interface, 1);
    else if (strcmp(interface, "xdg_wm_base") == 0) {
        wm = wl_registry_bind(registry, name, &xdg_wm_base_interface, 1);
        xdg_wm_base_add_listener(wm, &wm_listener, NULL);
    } else if (strcmp(interface, "wp_viewporter") == 0)
        viewporter = wl_registry_bind(registry, name, &wp_viewporter_interface, 1);
    else if (strcmp(interface, "wp_single_pixel_buffer_manager_v1") == 0)
        pixels = wl_registry_bind(registry, name, &wp_single_pixel_buffer_manager_v1_interface, 1);
    else if (strcmp(interface, "zxdg_decoration_manager_v1") == 0)
        decorations = wl_registry_bind(registry, name, &zxdg_decoration_manager_v1_interface, 1);
}
static void removed(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data;
    (void)registry;
    (void)name;
}
static const struct wl_registry_listener registry_listener = {
    .global = global, .global_remove = removed,
};

static void commit(void) {
    if (!mapped) return;
    if (!use_solid) {
        if (texture) wl_buffer_destroy(texture);
        const size_t bytes = (size_t)width * height * 4;
        const int fd = memfd_create("poly-window-smoke", MFD_CLOEXEC);
        if (fd < 0 || ftruncate(fd, (off_t)bytes) < 0) exit(1);
        uint32_t *data = mmap(NULL, bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        if (data == MAP_FAILED) exit(1);
        for (size_t i = 0; i < bytes / 4; i++) data[i] = 0xff336699;
        struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, (int)bytes);
        texture = wl_shm_pool_create_buffer(pool, 0, width, height, width * 4, WL_SHM_FORMAT_ARGB8888);
        wl_shm_pool_destroy(pool);
        munmap(data, bytes);
        close(fd);
    }
    wp_viewport_set_destination(viewport, width, height);
    xdg_surface_set_window_geometry(xdg, 0, 0, width, height);
    wl_surface_attach(surface, use_solid ? solid : texture, 0, 0);
    wl_surface_damage(surface, 0, 0, width, height);
    wl_surface_commit(surface);
}

static void configure(void *data, struct xdg_surface *configured, uint32_t serial) {
    (void)data;
    xdg_surface_ack_configure(configured, serial);
    commit();
}
static const struct xdg_surface_listener surface_listener = {.configure = configure};

static void size_changed(void *data, struct xdg_toplevel *toplevel,
                         int32_t w, int32_t h, struct wl_array *states) {
    (void)data;
    (void)toplevel;
    (void)states;
    if (configures++ == 0) { first_width = w; first_height = h; }
    if (w > 0) width = w;
    if (h > 0) height = h;
}
static void close_window(void *data, struct xdg_toplevel *toplevel) {
    (void)data;
    (void)toplevel;
    exit(0);
}
static const struct xdg_toplevel_listener toplevel_listener = {
    .configure = size_changed, .close = close_window,
};
static void decoration_configure(void *data, struct zxdg_toplevel_decoration_v1 *object, uint32_t mode) {
    (void)data;
    (void)object;
    (void)mode;
}
static const struct zxdg_toplevel_decoration_v1_listener decoration_listener = {
    .configure = decoration_configure,
};

static void report(const char *label) {
    printf("%s %d %d %d %d\n", label, width, height, first_width, first_height);
}

int main(int argc, char **argv) {
    display = wl_display_connect(NULL);
    if (!display) return 1;
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    if (wl_display_roundtrip(display) < 0 || !compositor || !shm || !wm || !viewporter || !pixels) return 1;
    solid = wp_single_pixel_buffer_manager_v1_create_u32_rgba_buffer(
        pixels, 0x33333333, 0x66666666, 0x99999999, UINT32_MAX);
    surface = wl_compositor_create_surface(compositor);
    viewport = wp_viewporter_get_viewport(viewporter, surface);
    xdg = xdg_wm_base_get_xdg_surface(wm, surface);
    xdg_surface_add_listener(xdg, &surface_listener, NULL);
    struct xdg_toplevel *toplevel = xdg_surface_get_toplevel(xdg);
    xdg_toplevel_add_listener(toplevel, &toplevel_listener, NULL);
    if (decorations) {
        struct zxdg_toplevel_decoration_v1 *decoration =
            zxdg_decoration_manager_v1_get_toplevel_decoration(decorations, toplevel);
        zxdg_toplevel_decoration_v1_add_listener(decoration, &decoration_listener, NULL);
        zxdg_toplevel_decoration_v1_set_mode(decoration, ZXDG_TOPLEVEL_DECORATION_V1_MODE_SERVER_SIDE);
    }
    xdg_toplevel_set_app_id(toplevel, argc > 1 ? argv[1] : "org.poly.window-smoke");
    xdg_toplevel_set_title(toplevel, "window-smoke");
    if (argc > 2) {
        int min_w, min_h, max_w, max_h;
        if (argc != 3 || sscanf(argv[2], "%d,%d,%d,%d", &min_w, &min_h, &max_w, &max_h) != 4 ||
            min_w < 0 || min_h < 0 || max_w < 0 || max_h < 0) return 1;
        xdg_toplevel_set_min_size(toplevel, min_w, min_h);
        xdg_toplevel_set_max_size(toplevel, max_w, max_h);
    }
    wl_surface_commit(surface);
    if (wl_display_roundtrip(display) < 0 || wl_display_roundtrip(display) < 0) return 1;
    setvbuf(stdout, NULL, _IOLBF, 0);
    report("ready");
    struct pollfd fds[] = {
        {.fd = STDIN_FILENO, .events = POLLIN},
        {.fd = wl_display_get_fd(display), .events = POLLIN},
    };
    char *line = NULL;
    size_t capacity = 0;
    while (true) {
        if (wl_display_dispatch_pending(display) < 0 || wl_display_flush(display) < 0) return 1;
        if (poll(fds, 2, -1) < 0) return 1;
        if (fds[0].revents & (POLLIN | POLLHUP)) {
            if (getline(&line, &capacity, stdin) < 0) break;
            if (strcmp(line, "shm\n") == 0) use_solid = false;
            else if (strcmp(line, "solid\n") == 0) use_solid = true;
            else if (strcmp(line, "unmap\n") == 0) {
                mapped = false;
                wl_surface_attach(surface, NULL, 0, 0);
                wl_surface_commit(surface);
            } else if (strcmp(line, "remap\n") == 0) {
                mapped = true;
                configures = 0;
                first_width = first_height = 0;
                xdg_toplevel_set_app_id(toplevel, argc > 1 ? argv[1] : "org.poly.window-smoke");
                wl_surface_commit(surface);
            } else if (strcmp(line, "commit\n") != 0) return 1;
            if (mapped && strcmp(line, "remap\n") != 0) commit();
            if (wl_display_roundtrip(display) < 0 || wl_display_roundtrip(display) < 0) return 1;
            report("done");
        }
        if (fds[1].revents & POLLIN && wl_display_dispatch(display) < 0) return 1;
    }
    free(line);
    wl_display_disconnect(display);
    return 0;
}
