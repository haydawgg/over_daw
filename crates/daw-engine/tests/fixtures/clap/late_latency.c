/* CLAP effects that learn their latency only once they run, then ask for a
 * restart to announce it, as look-ahead processors that analyse their input
 * do. A new instance has learned nothing and asks again.
 *
 *   org.overdaw.test.late        reports 512 frames after its restart
 *   org.overdaw.test.late-ports  also comes back with an extra input port
 *
 * Audio passes through, times the "Gain" parameter. Declares the parts of
 * the CLAP 1.2 ABI it uses, so no SDK is needed to build it. */
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define LEARNED_LATENCY 512u

typedef struct { uint32_t major, minor, revision; } version_t;
typedef struct {
    version_t version;
    const char *id, *name, *vendor, *url, *manual_url, *support_url, *plugin_version, *description;
    const char *const *features;
} descriptor_t;
typedef struct host {
    version_t version;
    void *data;
    const char *name, *vendor, *url, *host_version;
    const void *(*get_extension)(const struct host *, const char *);
    void (*request_restart)(const struct host *);
    void (*request_process)(const struct host *);
    void (*request_callback)(const struct host *);
} host_t;
typedef struct {
    float **data32;
    double **data64;
    uint32_t channel_count, latency;
    uint64_t constant_mask;
} audio_buffer_t;
typedef struct { uint32_t size, time; uint16_t space_id, type; uint32_t flags; } event_header_t;
typedef struct {
    event_header_t header;
    uint32_t param_id;
    void *cookie;
    int32_t note_id;
    int16_t port_index, channel, key;
    double value;
} param_value_t;
typedef struct input_events {
    void *context;
    uint32_t (*size)(const struct input_events *);
    const event_header_t *(*get)(const struct input_events *, uint32_t);
} input_events_t;
typedef struct {
    int64_t steady_time;
    uint32_t frames_count;
    const void *transport;
    const audio_buffer_t *audio_inputs;
    audio_buffer_t *audio_outputs;
    uint32_t audio_inputs_count, audio_outputs_count;
    const input_events_t *in_events;
    const void *out_events;
} process_t;
typedef struct plugin {
    const descriptor_t *descriptor;
    void *data;
    bool (*init)(const struct plugin *);
    void (*destroy)(const struct plugin *);
    bool (*activate)(const struct plugin *, double, uint32_t, uint32_t);
    void (*deactivate)(const struct plugin *);
    bool (*start_processing)(const struct plugin *);
    void (*stop_processing)(const struct plugin *);
    void (*reset)(const struct plugin *);
    int32_t (*process)(const struct plugin *, const process_t *);
    const void *(*get_extension)(const struct plugin *, const char *);
    void (*on_main_thread)(const struct plugin *);
} plugin_t;

static const char *const FEATURES[] = {"audio-effect", "stereo", NULL};
static const descriptor_t DESCRIPTORS[] = {
    {{1, 2, 0}, "org.overdaw.test.late", "Late Latency", "OverDAW tests", "", "", "", "1", "", FEATURES},
    {{1, 2, 0}, "org.overdaw.test.late-ports", "Late Ports", "OverDAW tests", "", "", "", "1", "", FEATURES},
};

typedef struct {
    plugin_t plugin;
    const host_t *host;
    double gain;
    uint32_t learned, reported;
    bool changes_ports;
} late_t;

static late_t *self(const plugin_t *plugin) { return plugin->data; }

static bool init(const plugin_t *plugin) { (void)plugin; return true; }
static void destroy(const plugin_t *plugin) { free(self(plugin)); }
static bool activate(const plugin_t *plugin, double rate, uint32_t min, uint32_t max) {
    (void)rate, (void)min, (void)max;
    self(plugin)->reported = self(plugin)->learned;
    return true;
}
static void nothing(const plugin_t *plugin) { (void)plugin; }
static bool start(const plugin_t *plugin) { (void)plugin; return true; }

static void read_events(late_t *late, const input_events_t *events) {
    for (uint32_t i = 0; i < events->size(events); i++) {
        const event_header_t *header = events->get(events, i);
        if (header->space_id == 0 && header->type == 5) /* CLAP_EVENT_PARAM_VALUE */
            late->gain = ((const param_value_t *)header)->value;
    }
}

static int32_t process(const plugin_t *plugin, const process_t *block) {
    late_t *late = self(plugin);
    read_events(late, block->in_events);
    /* The gain-state regression uses the same processor without the
       deliberately mid-bounce restart, which invalidates an offline render. */
#ifndef OVERDAW_TEST_FIXED_LATENCY
    if (late->learned == 0) {
        late->learned = LEARNED_LATENCY;
        late->host->request_restart(late->host);
    }
#endif
    for (uint32_t c = 0; c < block->audio_outputs[0].channel_count; c++)
        for (uint32_t i = 0; i < block->frames_count; i++)
            block->audio_outputs[0].data32[c][i] =
                block->audio_inputs[0].data32[c][i] * (float)late->gain;
    return 1; /* CLAP_PROCESS_CONTINUE */
}

typedef struct {
    uint32_t id;
    char name[256];
    uint32_t flags, channel_count;
    const char *port_type;
    uint32_t in_place_pair;
} port_info_t;
static uint32_t port_count(const plugin_t *plugin, bool input) {
    return input && self(plugin)->changes_ports && self(plugin)->learned ? 2 : 1;
}
static bool port_get(const plugin_t *plugin, uint32_t index, bool input, port_info_t *port) {
    if (index >= port_count(plugin, input)) return false;
    memset(port, 0, sizeof *port);
    port->id = index;
    strcpy(port->name, index ? "Sidechain" : "Main");
    port->flags = index ? 0 : 1; /* CLAP_AUDIO_PORT_IS_MAIN */
    port->channel_count = 2;
    port->port_type = "stereo";
    port->in_place_pair = UINT32_MAX;
    return true;
}
static const struct { void *count, *get; } PORTS = {port_count, port_get};

typedef struct {
    uint32_t id, flags;
    void *cookie;
    char name[256], module[1024];
    double min, max, default_value;
} param_info_t;
static uint32_t param_count(const plugin_t *plugin) { (void)plugin; return 1; }
static bool param_info(const plugin_t *plugin, uint32_t index, param_info_t *info) {
    (void)plugin;
    memset(info, 0, sizeof *info);
    info->id = 1;
    info->flags = 1 << 5; /* CLAP_PARAM_IS_AUTOMATABLE */
    strcpy(info->name, "Gain");
    info->max = info->default_value = 1.0;
    return index == 0;
}
static bool param_value(const plugin_t *plugin, uint32_t id, double *value) {
    *value = self(plugin)->gain;
    return id == 1;
}
static bool param_text(const plugin_t *plugin, uint32_t id, double value, char *out, uint32_t size) {
    (void)plugin, (void)id;
    return snprintf(out, size, "%.3f", value) > 0;
}
static bool param_parse(const plugin_t *plugin, uint32_t id, const char *text, double *value) {
    (void)plugin, (void)id;
    *value = atof(text);
    return true;
}
static void param_flush(const plugin_t *plugin, const input_events_t *in, const void *out) {
    (void)out;
    read_events(self(plugin), in);
}
static const struct { void *count, *info, *value, *text, *parse, *flush; } PARAMS = {
    param_count, param_info, param_value, param_text, param_parse, param_flush};

typedef struct ostream { void *context; int64_t (*write)(const struct ostream *, const void *, uint64_t); } ostream_t;
typedef struct istream { void *context; int64_t (*read)(const struct istream *, void *, uint64_t); } istream_t;
static bool state_save(const plugin_t *plugin, const ostream_t *out) {
    return out->write(out, &self(plugin)->gain, sizeof(double)) == sizeof(double);
}
static bool state_load(const plugin_t *plugin, const istream_t *in) {
    return in->read(in, &self(plugin)->gain, sizeof(double)) == sizeof(double);
}
static const struct { void *save, *load; } STATE = {state_save, state_load};

static uint32_t latency_get(const plugin_t *plugin) { return self(plugin)->reported; }
static const struct { void *get; } LATENCY = {latency_get};

static const void *extension(const plugin_t *plugin, const char *id) {
    (void)plugin;
    if (!strcmp(id, "clap.audio-ports")) return &PORTS;
    if (!strcmp(id, "clap.params")) return &PARAMS;
    if (!strcmp(id, "clap.state")) return &STATE;
    if (!strcmp(id, "clap.latency")) return &LATENCY;
    return NULL;
}

static uint32_t factory_count(const void *factory) { (void)factory; return 2; }
static const descriptor_t *factory_descriptor(const void *factory, uint32_t index) {
    (void)factory;
    return index < 2 ? &DESCRIPTORS[index] : NULL;
}
static const plugin_t *factory_create(const void *factory, const host_t *host, const char *id) {
    (void)factory;
    for (int i = 0; i < 2; i++) {
        if (strcmp(id, DESCRIPTORS[i].id)) continue;
        late_t *late = calloc(1, sizeof *late);
        if (!late) return NULL;
        late->host = host;
        late->gain = 1.0;
        late->changes_ports = i == 1;
        late->plugin = (plugin_t){&DESCRIPTORS[i], late,    init,    destroy, activate,  nothing,
                                  start,           nothing, nothing, process, extension, nothing};
        return &late->plugin;
    }
    return NULL;
}
static const struct { void *count, *descriptor, *create; } FACTORY = {
    factory_count, factory_descriptor, factory_create};

static bool entry_init(const char *path) { (void)path; return true; }
static void entry_deinit(void) {}
static const void *entry_factory(const char *id) {
    return strcmp(id, "clap.plugin-factory") ? NULL : &FACTORY;
}
#if defined(_WIN32)
__declspec(dllexport)
#else
__attribute__((visibility("default")))
#endif
const struct {
    version_t version;
    bool (*init)(const char *);
    void (*deinit)(void);
    const void *(*get_factory)(const char *);
} clap_entry = {{1, 2, 0}, entry_init, entry_deinit, entry_factory};
