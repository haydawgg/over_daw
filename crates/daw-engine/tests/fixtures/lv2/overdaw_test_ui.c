/*
 * A minimal LV2 X11 editor for the OverDAW Test Gain plug-in, for the
 * plug-in host's editor tests. It draws nothing (no Xlib needed): it checks
 * the features the host passes, asks for a size, and on its first idle
 * after hearing the gain it writes back half of it, as a user turning the
 * knob would.
 */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct { const char *URI; void *data; } LV2_Feature;
typedef void (*Write)(void *controller, uint32_t port, uint32_t size, uint32_t protocol, const void *buffer);
typedef struct { void *handle; int (*ui_resize)(void *, int, int); } Resize;
typedef struct { int (*idle)(void *); } Idle;
typedef struct LV2UI_Descriptor {
    const char *URI;
    void *(*instantiate)(const struct LV2UI_Descriptor *, const char *, const char *, Write, void *,
                         void **, const LV2_Feature *const *);
    void (*cleanup)(void *);
    void (*port_event)(void *, uint32_t, uint32_t, uint32_t, const void *);
    const void *(*extension_data)(const char *);
} LV2UI_Descriptor;

#define UI "http://lv2plug.in/ns/extensions/ui#"

typedef struct {
    Write write;
    void *controller;
    float gain;
    int heard;
    int written;
} Editor;

static void *instantiate(const LV2UI_Descriptor *d, const char *plugin, const char *bundle, Write write,
                         void *controller, void **widget, const LV2_Feature *const *features) {
    (void)d;
    (void)bundle;
    if (strcmp(plugin, "urn:overdaw:test:gain") != 0) return NULL;
    void *parent = NULL;
    Resize *resize = NULL;
    int map = 0;
    for (int i = 0; features[i]; ++i) {
        if (!strcmp(features[i]->URI, UI "parent")) parent = features[i]->data;
        if (!strcmp(features[i]->URI, UI "resize")) resize = features[i]->data;
        if (!strcmp(features[i]->URI, "http://lv2plug.in/ns/ext/urid#map")) map = 1;
    }
    if (!parent || !resize || !map) return NULL;
    Editor *e = calloc(1, sizeof(Editor));
    e->write = write;
    e->controller = controller;
    resize->ui_resize(resize->handle, 300, 120);
    *widget = NULL;
    return e;
}

static void cleanup(void *ui) { free(ui); }

static void port_event(void *ui, uint32_t port, uint32_t size, uint32_t format, const void *buffer) {
    Editor *e = ui;
    if (port == 0 && size == 4 && format == 0 && !e->heard) {
        e->gain = *(const float *)buffer;
        e->heard = 1;
    }
}

static int idle(void *ui) {
    Editor *e = ui;
    if (e->heard && !e->written) {
        float half = e->gain * 0.5f;
        e->write(e->controller, 0, 4, 0, &half);
        e->written = 1;
    }
    return 0;
}

static const Idle idle_interface = {idle};

static const void *extension_data(const char *uri) {
    return strcmp(uri, UI "idleInterface") == 0 ? &idle_interface : NULL;
}

static const LV2UI_Descriptor descriptor = {
    "urn:overdaw:test:gain#ui", instantiate, cleanup, port_event, extension_data,
};

__attribute__((visibility("default"))) const LV2UI_Descriptor *lv2ui_descriptor(uint32_t index) {
    return index == 0 ? &descriptor : NULL;
}
