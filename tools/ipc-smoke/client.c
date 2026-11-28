/* Minimal xdg-shell client for the isolated IPC smoke test (GPL-3.0-or-later).
 * Commands on stdin change real Wayland metadata or mapping state; each reply
 * follows a display roundtrip so the runner can compare IPC events to queries.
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

struct window {
    struct wl_surface *surface;
    struct xdg_surface *xdg;
    struct xdg_toplevel *toplevel;
    bool mapped;
};

static struct wl_display *display;
static struct wl_compositor *compositor;
static struct wl_shm *shm;
static struct xdg_wm_base *wm;
static struct wl_buffer *buffer;

static void ping(void *data, struct xdg_wm_base *base, uint32_t serial) {
    (void)data;
    xdg_wm_base_pong(base, serial);
}
static const struct xdg_wm_base_listener wm_listener = {.ping = ping};

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    (void)data;
    (void)version;
    if (strcmp(interface, "wl_compositor") == 0) {
        compositor = wl_registry_bind(registry, name, &wl_compositor_interface, 4);
    } else if (strcmp(interface, "wl_shm") == 0) {
        shm = wl_registry_bind(registry, name, &wl_shm_interface, 1);
    } else if (strcmp(interface, "xdg_wm_base") == 0) {
        wm = wl_registry_bind(registry, name, &xdg_wm_base_interface, 1);
        xdg_wm_base_add_listener(wm, &wm_listener, NULL);
    }
}
static void removed(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data;
    (void)registry;
    (void)name;
}
static const struct wl_registry_listener registry_listener = {
    .global = global, .global_remove = removed,
};

static void configure(void *data, struct xdg_surface *surface, uint32_t serial) {
    struct window *window = data;
    xdg_surface_ack_configure(surface, serial);
    if (window->mapped) {
        wl_surface_attach(window->surface, buffer, 0, 0);
        wl_surface_damage(window->surface, 0, 0, 64, 64);
        wl_surface_commit(window->surface);
    }
}
static const struct xdg_surface_listener surface_listener = {.configure = configure};

static void size_changed(void *data, struct xdg_toplevel *toplevel,
                         int32_t width, int32_t height, struct wl_array *states) {
    (void)data;
    (void)toplevel;
    (void)width;
    (void)height;
    (void)states;
}
static void close_window(void *data, struct xdg_toplevel *toplevel) {
    (void)toplevel;
    struct window *window = data;
    window->mapped = false;
    wl_surface_attach(window->surface, NULL, 0, 0);
    wl_surface_commit(window->surface);
}
static const struct xdg_toplevel_listener toplevel_listener = {
    .configure = size_changed, .close = close_window,
};

int main(int argc, char **argv) {
    const int count = argc > 1 ? atoi(argv[1]) : 2;
    if (count < 2 || count > 128) return 1;
    display = wl_display_connect(NULL);
    if (!display) return 1;
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    if (wl_display_roundtrip(display) < 0 || !compositor || !shm || !wm) return 1;
    const int fd = memfd_create("poly-ipc-smoke", MFD_CLOEXEC);
    if (fd < 0 || ftruncate(fd, 64 * 64 * 4) < 0) return 1;
    struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, 64 * 64 * 4);
    buffer = wl_shm_pool_create_buffer(pool, 0, 64, 64, 64 * 4, WL_SHM_FORMAT_XRGB8888);
    wl_shm_pool_destroy(pool);
    close(fd);
    struct window *windows = calloc((size_t)count, sizeof(*windows));
    if (!windows) return 1;
    for (int i = 0; i < count; i++) {
        struct window *window = &windows[i];
        window->mapped = true;
        window->surface = wl_compositor_create_surface(compositor);
        window->xdg = xdg_wm_base_get_xdg_surface(wm, window->surface);
        xdg_surface_add_listener(window->xdg, &surface_listener, window);
        window->toplevel = xdg_surface_get_toplevel(window->xdg);
        xdg_toplevel_add_listener(window->toplevel, &toplevel_listener, window);
        char title[64];
        snprintf(title, sizeof(title), "ipc-smoke-%d", i);
        xdg_toplevel_set_title(window->toplevel, title);
        xdg_toplevel_set_app_id(window->toplevel, "org.poly.ipc-smoke");
        wl_surface_commit(window->surface);
    }
    if (wl_display_roundtrip(display) < 0 || wl_display_roundtrip(display) < 0) return 1;
    setvbuf(stdout, NULL, _IOLBF, 0);
    puts("ready");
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
            int index;
            char command[32];
            int offset = 0;
            if (sscanf(line, "%d %31s %n", &index, command, &offset) != 2 ||
                index < 0 || index >= count) return 1;
            char *value = line + offset;
            value[strcspn(value, "\n")] = '\0';
            struct window *window = &windows[index];
            if (strcmp(command, "title") == 0) {
                xdg_toplevel_set_title(window->toplevel, value);
            } else if (strcmp(command, "app-id") == 0) {
                xdg_toplevel_set_app_id(window->toplevel, value);
            } else if (strcmp(command, "fullscreen") == 0) {
                xdg_toplevel_set_fullscreen(window->toplevel, NULL);
            } else if (strcmp(command, "unfullscreen") == 0) {
                xdg_toplevel_unset_fullscreen(window->toplevel);
            } else if (strcmp(command, "minimize") == 0) {
                xdg_toplevel_set_minimized(window->toplevel);
            } else if (strcmp(command, "unmap") == 0) {
                window->mapped = false;
                wl_surface_attach(window->surface, NULL, 0, 0);
                wl_surface_commit(window->surface);
            } else if (strcmp(command, "map") == 0) {
                window->mapped = true;
                wl_surface_commit(window->surface);
            } else if (strcmp(command, "commit") == 0) {
                wl_surface_damage(window->surface, 0, 0, 64, 64);
                wl_surface_commit(window->surface);
            } else {
                return 1;
            }
            if (wl_display_roundtrip(display) < 0 || wl_display_roundtrip(display) < 0) return 1;
            puts("done");
        } else if (fds[1].revents & POLLIN) {
            if (wl_display_dispatch(display) < 0) return 1;
        } else {
            return 1;
        }
    }
    free(line);
    for (int i = 0; i < count; i++) {
        xdg_toplevel_destroy(windows[i].toplevel);
        xdg_surface_destroy(windows[i].xdg);
        wl_surface_destroy(windows[i].surface);
    }
    free(windows);
    wl_buffer_destroy(buffer);
    xdg_wm_base_destroy(wm);
    wl_shm_destroy(shm);
    wl_compositor_destroy(compositor);
    wl_registry_destroy(registry);
    wl_display_disconnect(display);
    return 0;
}
