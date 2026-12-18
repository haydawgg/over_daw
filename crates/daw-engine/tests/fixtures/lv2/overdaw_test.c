/* Two tiny LV2 plug-ins for OverDAW's LV2 hosting tests.
 *
 * Compiled by the tests with `cc -shared -fPIC` into
 * overdaw-test.lv2/overdaw_test.so. Needs no LV2 headers: the few LV2
 * structures used are declared below, as laid out by the LV2 spec.
 *
 * urn:overdaw:test:gain  Stereo gain. Reports 7 samples of latency. "Mode"
 *                        is an enumeration; mode 1 inverts the polarity.
 * urn:overdaw:test:beep  Instrument. Outputs a DC level while a note is
 *                        held: level * velocity / 127, negated when the
 *                        "shape" (set by CC 70 >= 64) is on. The shape is
 *                        not a port: it is saved through the State
 *                        extension, so restoring it proves state works.
 *
 * SPDX-License-Identifier: MIT OR Apache-2.0
 */
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void *LV2_Handle;
typedef struct {
    const char *URI;
    void *data;
} LV2_Feature;
typedef struct LV2_Descriptor {
    const char *URI;
    LV2_Handle (*instantiate)(const struct LV2_Descriptor *, double, const char *,
                              const LV2_Feature *const *);
    void (*connect_port)(LV2_Handle, uint32_t, void *);
    void (*activate)(LV2_Handle);
    void (*run)(LV2_Handle, uint32_t);
    void (*deactivate)(LV2_Handle);
    void (*cleanup)(LV2_Handle);
    const void *(*extension_data)(const char *);
} LV2_Descriptor;

typedef uint32_t LV2_URID;
typedef struct {
    void *handle;
    LV2_URID (*map)(void *, const char *);
} LV2_URID_Map;

typedef struct {
    uint32_t size;
    uint32_t type;
} LV2_Atom;
typedef struct {
    uint32_t unit;
    uint32_t pad;
} LV2_Atom_Sequence_Body;
typedef struct {
    LV2_Atom atom;
    LV2_Atom_Sequence_Body body;
} LV2_Atom_Sequence;
typedef struct {
    int64_t frames;
    LV2_Atom body;
} LV2_Atom_Event;

typedef int (*LV2_State_Store)(void *, uint32_t, const void *, size_t, uint32_t, uint32_t);
typedef const void *(*LV2_State_Retrieve)(void *, uint32_t, size_t *, uint32_t *, uint32_t *);
typedef struct {
    int (*save)(LV2_Handle, LV2_State_Store, void *, uint32_t, const LV2_Feature *const *);
    int (*restore)(LV2_Handle, LV2_State_Retrieve, void *, uint32_t, const LV2_Feature *const *);
} LV2_State_Interface;

#define URID_MAP "http://lv2plug.in/ns/ext/urid#map"
#define STATE_INTERFACE "http://lv2plug.in/ns/ext/state#interface"

/* ---- gain ---- */

typedef struct {
    const float *gain;
    const float *mode;
    const float *in[2];
    float *out[2];
    float *latency;
} Gain;

static LV2_Handle gain_instantiate(const LV2_Descriptor *d, double rate, const char *path,
                                   const LV2_Feature *const *features) {
    (void)d;
    (void)rate;
    (void)path;
    (void)features;
    return calloc(1, sizeof(Gain));
}

static void gain_connect(LV2_Handle h, uint32_t port, void *data) {
    Gain *g = h;
    switch (port) {
    case 0: g->gain = data; break;
    case 1: g->in[0] = data; break;
    case 2: g->in[1] = data; break;
    case 3: g->out[0] = data; break;
    case 4: g->out[1] = data; break;
    case 5: g->latency = data; break;
    case 6: g->mode = data; break;
    }
}

static void gain_run(LV2_Handle h, uint32_t n) {
    Gain *g = h;
    float k = *g->gain * (*g->mode > 0.5f && *g->mode < 1.5f ? -1.0f : 1.0f);
    for (int c = 0; c < 2; ++c)
        for (uint32_t i = 0; i < n; ++i)
            g->out[c][i] = g->in[c][i] * k;
    if (g->latency)
        *g->latency = 7.0f;
}

/* ---- beep ---- */

typedef struct {
    const LV2_Atom_Sequence *midi;
    float *out[2];
    const float *level;
    LV2_URID midi_event, atom_int, shape_key;
    int note;
    float amplitude;
    int32_t shape;
} Beep;

static LV2_Handle beep_instantiate(const LV2_Descriptor *d, double rate, const char *path,
                                   const LV2_Feature *const *features) {
    (void)d;
    (void)rate;
    (void)path;
    const LV2_URID_Map *map = NULL;
    for (int i = 0; features && features[i]; ++i)
        if (!strcmp(features[i]->URI, URID_MAP))
            map = features[i]->data;
    if (!map)
        return NULL;
    Beep *b = calloc(1, sizeof(Beep));
    b->midi_event = map->map(map->handle, "http://lv2plug.in/ns/ext/midi#MidiEvent");
    b->atom_int = map->map(map->handle, "http://lv2plug.in/ns/ext/atom#Int");
    b->shape_key = map->map(map->handle, "urn:overdaw:test:beep#shape");
    b->note = -1;
    return b;
}

static void beep_connect(LV2_Handle h, uint32_t port, void *data) {
    Beep *b = h;
    switch (port) {
    case 0: b->midi = data; break;
    case 1: b->out[0] = data; break;
    case 2: b->out[1] = data; break;
    case 3: b->level = data; break;
    }
}

static void beep_render(Beep *b, uint32_t from, uint32_t to) {
    float value = b->note >= 0 ? b->amplitude * (b->shape ? -1.0f : 1.0f) : 0.0f;
    for (uint32_t i = from; i < to; ++i)
        b->out[0][i] = b->out[1][i] = value;
}

static void beep_midi(Beep *b, const uint8_t *msg, uint32_t size) {
    uint8_t status = msg[0] & 0xF0;
    if (status == 0x90 && size >= 3 && msg[2] > 0) {
        b->note = msg[1];
        b->amplitude = *b->level * (float)msg[2] / 127.0f;
    } else if ((status == 0x80 || (status == 0x90 && size >= 3)) && msg[1] == b->note) {
        b->note = -1;
    } else if (status == 0xB0 && size >= 3 && msg[1] == 123) {
        b->note = -1;
    } else if (status == 0xB0 && size >= 3 && msg[1] == 70) {
        b->shape = msg[2] >= 64;
    }
}

static void beep_run(LV2_Handle h, uint32_t n) {
    Beep *b = h;
    uint32_t done = 0;
    const uint8_t *body = (const uint8_t *)&b->midi->body;
    uint32_t size = b->midi->atom.size;
    uint32_t offset = sizeof(LV2_Atom_Sequence_Body);
    while (offset + sizeof(LV2_Atom_Event) <= size) {
        const LV2_Atom_Event *ev = (const LV2_Atom_Event *)(body + offset);
        uint32_t at = ev->frames < 0 ? 0 : (ev->frames > n ? n : (uint32_t)ev->frames);
        if (at > done) {
            beep_render(b, done, at);
            done = at;
        }
        if (ev->body.type == b->midi_event && ev->body.size > 0)
            beep_midi(b, (const uint8_t *)(ev + 1), ev->body.size);
        offset += (sizeof(LV2_Atom_Event) + ev->body.size + 7u) & ~7u;
    }
    beep_render(b, done, n);
}

static int beep_save(LV2_Handle h, LV2_State_Store store, void *handle, uint32_t flags,
                     const LV2_Feature *const *features) {
    (void)flags;
    (void)features;
    Beep *b = h;
    /* LV2_STATE_IS_POD | LV2_STATE_IS_PORTABLE */
    return store(handle, b->shape_key, &b->shape, sizeof b->shape, b->atom_int, 1u | 2u);
}

static int beep_restore(LV2_Handle h, LV2_State_Retrieve retrieve, void *handle, uint32_t flags,
                        const LV2_Feature *const *features) {
    (void)flags;
    (void)features;
    Beep *b = h;
    size_t size = 0;
    uint32_t type = 0, value_flags = 0;
    const void *value = retrieve(handle, b->shape_key, &size, &type, &value_flags);
    if (value && size == sizeof(int32_t) && type == b->atom_int)
        b->shape = *(const int32_t *)value;
    return 0;
}

static const LV2_State_Interface beep_state = {beep_save, beep_restore};

static const void *beep_extension(const char *uri) {
    return strcmp(uri, STATE_INTERFACE) ? NULL : &beep_state;
}

static const void *no_extension(const char *uri) {
    (void)uri;
    return NULL;
}

static void nothing(LV2_Handle h) { (void)h; }

static const LV2_Descriptor descriptors[] = {
    {"urn:overdaw:test:gain", gain_instantiate, gain_connect, nothing, gain_run, nothing, free,
     no_extension},
    {"urn:overdaw:test:beep", beep_instantiate, beep_connect, nothing, beep_run, nothing, free,
     beep_extension},
};

__attribute__((visibility("default"))) const LV2_Descriptor *lv2_descriptor(uint32_t index) {
    return index < 2 ? &descriptors[index] : NULL;
}
