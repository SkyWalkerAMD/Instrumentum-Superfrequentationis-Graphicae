/* Synthetic device for testing the public ABI. This library runs only in an isolated test process. */
#include <math.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>

#ifndef HIDE_MODERN_SETTER
#define HIDE_MODERN_SETTER 0
#endif
#ifndef HIDE_BY_UUID
#define HIDE_BY_UUID 0
#endif
#ifndef HIDE_BY_PCI
#define HIDE_BY_PCI 0
#endif
#ifndef HIDE_MEMORY_V2
#define HIDE_MEMORY_V2 0
#endif

typedef unsigned int rc;
typedef void *device;
typedef struct {
    char legacy[16];
    unsigned domain, bus, slot, device_id, subsystem_id;
    char id[32];
} pci;
typedef struct { unsigned version, domain, state; int current, min, max; } offset;
typedef struct { unsigned version, fan, rpm; } fan;
typedef struct { unsigned version, sensor; int temperature; } temperature;
typedef struct { unsigned version; unsigned char scope; unsigned mw; } power;
typedef struct { uint64_t total, free, used; } mem_v1;
typedef struct { uint64_t total, free, used; } bar1_mem;
typedef struct { unsigned version; uint64_t total, reserved, free, used; } mem_v2;
typedef struct { unsigned gpu, memory; } utilization;
typedef struct {
    unsigned id, scope;
    int64_t us, latency;
    unsigned type, status;
    union {
        double fp;
        unsigned int ui;
        unsigned long ul;
        unsigned long long ull;
        long long ll;
        int si;
        unsigned short us;
    } data;
} field;
typedef struct { device source; uint64_t kind, code; unsigned gi, ci; } event;

#define VERSION(t,n) (((unsigned)sizeof(t)) | ((n)<<24))
#define MAX_MOCK_GPUS 2U
#define MAX_EVENT_SETS 16U

typedef struct {
    unsigned index;
    unsigned configured;
    int ext_power_armed;
    int ext_power_reads;
    unsigned mode[2];
    unsigned target[2];
    int64_t timestamp;
#if BRANCH != 620
    int global_offset[3];
    int ext_global_armed[3];
    int ext_global_reads[3];
#endif
#if BRANCH >= 570
    int scoped[3][3];
    int ext_scoped_armed[3][3];
    int ext_scoped_reads[3][3];
#endif
} MockGpu;

typedef struct {
    int in_use;
    device registered;
    int delivered;
} EventSet;

static MockGpu gpus[MAX_MOCK_GPUS] = {
    { .index = 0U, .configured = 240000U, .target = { 32U, 36U } },
    { .index = 1U, .configured = 250000U, .target = { 40U, 44U } },
};
static EventSet event_sets[MAX_EVENT_SETS];

static int env_long(const char *name, long *out) {
    const char *s = getenv(name);
    if (!s || !*s) return 0;
    char *end = NULL;
    long v = strtol(s, &end, 10);
    if (end == s || *end != '\0') return 0;
    *out = v;
    return 1;
}
static int env_u64(const char *name, uint64_t *out) {
    const char *s = getenv(name);
    if (!s || !*s) return 0;
    char *end = NULL;
    unsigned long long v = strtoull(s, &end, 0);
    if (end == s || *end != '\0') return 0;
    *out = (uint64_t)v;
    return 1;
}
static unsigned gpu_count_reported(void) {
    long n = 1;
    if (env_long("ISG_MOCK_GPU_COUNT", &n) && n >= 0) return (unsigned)n;
    return 1U;
}
static unsigned active_gpu_count(void) {
    unsigned n = gpu_count_reported();
    return n > MAX_MOCK_GPUS ? MAX_MOCK_GPUS : n;
}
static MockGpu *gpu_from_handle(device d) {
    unsigned n = active_gpu_count();
    for (unsigned i = 0; i < n; i++) {
        if (d == &gpus[i]) return &gpus[i];
    }
    return NULL;
}
static EventSet *event_set_from_handle(void *s) {
    for (unsigned i = 0; i < MAX_EVENT_SETS; i++) {
        if (event_sets[i].in_use && s == &event_sets[i]) return &event_sets[i];
    }
    return NULL;
}
static const char *gpu_uuid_str(unsigned index) {
    if (index == 0U || getenv("ISG_MOCK_DUP_UUID")) {
        return getenv("ISG_FIXTURE_REPLACED") ? "GPU-fixture-new" : "GPU-fixture-A";
    }
    return "GPU-fixture-B";
}
static const char *gpu_bdf_str(unsigned index) {
    if (index == 0U || getenv("ISG_MOCK_DUP_BDF")) {
        return "00012345:21:03.7";
    }
    return "00012345:22:04.0";
}
static int is_floor_mode(void) {
    const char *m = getenv("ISG_FIXTURE_QUANTIZE_MODE");
    return m != NULL && strcmp(m, "floor") == 0;
}
static int external_after_reads(void) {
    long n = 1;
    if (env_long("ISG_FIXTURE_EXTERNAL_AFTER_READS", &n) && n >= 0) return (int)n;
    return 1;
}
static unsigned quantize_power(unsigned v) {
    const unsigned lo = 100000U;
    const unsigned hi = 300000U;
    long step_l = 0;
    if (!env_long("ISG_FIXTURE_POWER_STEP_MW", &step_l) || step_l <= 0) return v;
    uint64_t step = (uint64_t)step_l;
    if (v < lo) v = lo;
    if (v > hi) v = hi;
    uint64_t off = (uint64_t)(v - lo);
    uint64_t rounded = is_floor_mode()
        ? (off / step) * step
        : ((off + step / 2U) / step) * step;
    uint64_t span = (uint64_t)(hi - lo);
    if (rounded > span) rounded = span;
    return lo + (unsigned)rounded;
}
static void arm_power_external(MockGpu *g) {
    long ext = 0;
    if (env_long("ISG_FIXTURE_EXTERNAL_POWER_MW", &ext) && ext >= 0) {
        g->ext_power_armed = 1;
        g->ext_power_reads = 0;
    } else {
        g->ext_power_armed = 0;
        g->ext_power_reads = 0;
    }
}
static void maybe_inject_power_external(MockGpu *g) {
    if (!g->ext_power_armed) return;
    long ext = 0;
    if (!env_long("ISG_FIXTURE_EXTERNAL_POWER_MW", &ext) || ext < 0) {
        g->ext_power_armed = 0;
        g->ext_power_reads = 0;
        return;
    }
    if (g->ext_power_reads >= external_after_reads()) {
        g->configured = (unsigned)ext;
        g->ext_power_armed = 0;
        g->ext_power_reads = 0;
    } else {
        g->ext_power_reads++;
    }
}
#if BRANCH != 620 || !HIDE_MODERN_SETTER
static int quantize_clock(int v) {
    const int64_t lo = -200;
    const int64_t hi = 200;
    long step_l = 0;
    if (!env_long("ISG_FIXTURE_CLOCK_STEP_MHZ", &step_l) || step_l <= 0) return v;
    int64_t step = (int64_t)step_l;
    int64_t val = (int64_t)v;
    if (val < lo) val = lo;
    if (val > hi) val = hi;
    int64_t q;
    if (is_floor_mode()) {
        int64_t r = val % step;
        q = (r < 0) ? (val - r - step) : (val - r);
    } else {
        int64_t half = step / 2;
        q = ((val >= 0) ? (val + half) : (val - half)) / step * step;
    }
    if (q < lo) q = lo;
    if (q > hi) q = hi;
    return (int)q;
}
static void arm_clock_external(int *armed, int *reads) {
    long ext = 0;
    if (env_long("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ", &ext)) {
        *armed = 1;
        *reads = 0;
    } else {
        *armed = 0;
        *reads = 0;
    }
}
#endif
static void maybe_inject_clock_external(int *armed, int *reads, int *slot) {
    if (!*armed) return;
    long ext = 0;
    if (!env_long("ISG_FIXTURE_EXTERNAL_CLOCK_MHZ", &ext)) {
        *armed = 0;
        *reads = 0;
        return;
    }
    if (*reads >= external_after_reads()) {
        *slot = (int)ext;
        *armed = 0;
        *reads = 0;
    } else {
        (*reads)++;
    }
}
static rc text(char *out, unsigned size, const char *s) {
    if (strlen(s) + 1U > size) return 7;
    memcpy(out, s, strlen(s) + 1U);
    return 0;
}

rc nvmlInit_v2(void) { return 0; }
rc nvmlShutdown(void) { return 0; }
rc nvmlDeviceGetCount_v2(unsigned *n) { *n = gpu_count_reported(); return 0; }
rc nvmlSystemGetDriverVersion(char *out, unsigned len) { return text(out, len, "synthetic"); }
rc nvmlDeviceGetHandleByIndex_v2(unsigned i, device *d) {
    long fail_idx = -1;
    if (env_long("ISG_MOCK_FAIL_INDEX", &fail_idx) && (long)i == fail_idx) return 4;
    if (i >= active_gpu_count()) return 2;
    *d = &gpus[i];
    return 0;
}
#if !HIDE_BY_UUID
rc nvmlDeviceGetHandleByUUID(const char *id, device *d) {
    if (getenv("ISG_MOCK_DISABLE_BY_UUID")) return 3;
    unsigned n = active_gpu_count();
    for (unsigned i = 0; i < n; i++) {
        if (strcmp(id, gpu_uuid_str(i)) == 0) {
            *d = &gpus[i];
            return 0;
        }
    }
    return 6;
}
#endif
#if !HIDE_BY_PCI
rc nvmlDeviceGetHandleByPciBusId_v2(const char *bus_id, device *d) {
    if (getenv("ISG_MOCK_DISABLE_BY_PCI")) return 3;
    unsigned n = active_gpu_count();
    for (unsigned i = 0; i < n; i++) {
        if (strcmp(bus_id, gpu_bdf_str(i)) == 0) {
            *d = &gpus[i];
            return 0;
        }
    }
    return 6;
}
#endif
rc nvmlDeviceGetUUID(device d, char *s, unsigned len) {
    MockGpu *g = gpu_from_handle(d);
    return g ? text(s, len, gpu_uuid_str(g->index)) : 2;
}
rc nvmlDeviceGetName(device d, char *s, unsigned len) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    return text(s, len, g->index == 0U ? "Synthetic public GPU" : "Synthetic public GPU B");
}
rc nvmlDeviceGetVbiosVersion(device d, char *s, unsigned len) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    if (getenv("ISG_MOCK_VBIOS_UNSUPPORTED")) return 3;
    return text(s, len, g->index == 0U ? "95.02.3C.00.01" : "95.02.3C.00.02");
}
rc nvmlDeviceGetPciInfo_v3(device d, pci *p) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    if (g->index == 0U || getenv("ISG_MOCK_DUP_BDF")) {
        p->domain = 0x12345U;
        p->bus = 0x21U;
        p->slot = 3U;
    } else {
        p->domain = 0x12345U;
        p->bus = 0x22U;
        p->slot = 4U;
    }
    return text(p->id, sizeof(p->id), gpu_bdf_str(g->index));
}
rc nvmlDeviceGetSupportedPerformanceStates(device d, unsigned *states, unsigned size) {
    if (!gpu_from_handle(d) || size != 16U * sizeof(unsigned)) return 2;
    for (unsigned i = 0; i < 16U; i++) states[i] = 32U;
    states[0] = 0U;
    states[1] = 2U;
    return 0;
}
rc nvmlDeviceGetPerformanceState(device d, unsigned *state) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    long ps = 0;
    if (env_long("ISG_MOCK_PSTATE", &ps) && ps >= 0) {
        *state = (unsigned)ps;
        return 0;
    }
    *state = g->index == 0U ? 0U : 2U;
    return 0;
}
rc nvmlDeviceGetClockInfo(device d, unsigned domain, unsigned *clock) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    int zero = getenv("ISG_MOCK_CLOCK_ZERO") != NULL;
    switch (domain) {
    case 0U:
    case 1U:
        *clock = zero ? 0U : (g->index == 0U ? 1845U : 1950U);
        return 0;
    case 2U:
        *clock = g->index == 0U ? 9501U : 9001U;
        return 0;
    case 3U:
        if (getenv("ISG_MOCK_VIDEO_CLOCK_UNSUPPORTED")) return 3;
        *clock = g->index == 0U ? 1620U : 1710U;
        return 0;
    default:
        return 2;
    }
}
rc nvmlDeviceGetMaxClockInfo(device d, unsigned domain, unsigned *clock) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    switch (domain) {
    case 0U:
    case 1U:
        *clock = g->index == 0U ? 2520U : 2610U;
        return 0;
    case 2U:
        *clock = g->index == 0U ? 10501U : 10001U;
        return 0;
    case 3U:
        *clock = 2205U;
        return 0;
    default:
        return 2;
    }
}
rc nvmlDeviceGetMinMaxClockOfPState(device d, unsigned type, unsigned state, unsigned *min, unsigned *max) {
    if (!gpu_from_handle(d) || type || (state != 0U && state != 2U)) return 3;
    *min = 900U;
    *max = 2400U;
    return 0;
}
#if BRANCH != 620
rc nvmlDeviceGetGpcClkMinMaxVfOffset(device d, int *min, int *max) {
    if (!gpu_from_handle(d)) return 2;
    *min = -200;
    *max = 200;
    return 0;
}
rc nvmlDeviceGetMemClkMinMaxVfOffset(device d, int *min, int *max) {
    return nvmlDeviceGetGpcClkMinMaxVfOffset(d, min, max);
}
rc nvmlDeviceGetGpcClkVfOffset(device d, int *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    maybe_inject_clock_external(&g->ext_global_armed[0], &g->ext_global_reads[0], &g->global_offset[0]);
    *v = g->global_offset[0];
    return 0;
}
rc nvmlDeviceGetMemClkVfOffset(device d, int *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    maybe_inject_clock_external(&g->ext_global_armed[2], &g->ext_global_reads[2], &g->global_offset[2]);
    *v = g->global_offset[2];
    return 0;
}
rc nvmlDeviceSetGpcClkVfOffset(device d, int v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    g->global_offset[0] = quantize_clock(v);
    arm_clock_external(&g->ext_global_armed[0], &g->ext_global_reads[0]);
    return 0;
}
rc nvmlDeviceSetMemClkVfOffset(device d, int v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    g->global_offset[2] = quantize_clock(v);
    arm_clock_external(&g->ext_global_armed[2], &g->ext_global_reads[2]);
    return 0;
}
#endif
#if BRANCH >= 570
rc nvmlDeviceGetClockOffsets(device d, offset *o) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || o->version != VERSION(offset, 1U)) return 25;
    if ((o->domain != 0U && o->domain != 2U) || (o->state != 0U && o->state != 2U)) return 3;
    if (o->state == 0U && o->domain == 2U && getenv("ISG_FIXTURE_P0_GET_DENIED")) return 4;
    maybe_inject_clock_external(
        &g->ext_scoped_armed[o->domain][o->state],
        &g->ext_scoped_reads[o->domain][o->state],
        &g->scoped[o->domain][o->state]);
    o->min = -200;
    o->max = 200;
    o->current = g->scoped[o->domain][o->state];
    return 0;
}
#if !HIDE_MODERN_SETTER
rc nvmlDeviceSetClockOffsets(device d, offset *o) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || o->version != VERSION(offset, 1U)) return 25;
    if ((o->domain != 0U && o->domain != 2U) || (o->state != 0U && o->state != 2U)) return 3;
    if (o->state == 2U || (o->state == 0U && o->domain == 2U && getenv("ISG_FIXTURE_P0_SET_DENIED"))) return 4;
    g->scoped[o->domain][o->state] = quantize_clock(o->current);
    arm_clock_external(
        &g->ext_scoped_armed[o->domain][o->state],
        &g->ext_scoped_reads[o->domain][o->state]);
    return 0;
}
#endif
rc nvmlDeviceGetTemperatureV(device d, temperature *t) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || t->version != VERSION(temperature, 1U)) return 25;
    if (t->sensor == 0U) {
        t->temperature = g->index == 0U ? 45 : 49;
        return 0;
    }
    /* This fixture only defines the core sensor. Catch unverified numeric selectors. */
    abort();
}
rc nvmlDeviceGetFanSpeedRPM(device d, fan *f) {
    if (!gpu_from_handle(d) || f->version != VERSION(fan, 1U) || f->fan >= 2U) return 2;
    f->rpm = 1800U + f->fan;
    return 0;
}
rc nvmlDeviceSetPowerManagementLimit_v2(device d, power *p) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || p->scope != 0U || p->version != VERSION(power, 2U)) return 25;
    g->configured = quantize_power(p->mw);
    arm_power_external(g);
    return 0;
}
#endif
rc nvmlDeviceGetTemperature(device d, unsigned sensor, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || sensor) return 2;
    *v = g->index == 0U ? 45U : 49U;
    return 0;
}
rc nvmlDeviceGetTemperatureThreshold(device d, unsigned threshold_type, unsigned *temp) {
    if (!gpu_from_handle(d)) return 2;
    switch (threshold_type) {
    case 0U: *temp = 98U; return 0;
    case 1U: *temp = 93U; return 0;
    case 2U: *temp = 95U; return 0;
    case 3U: *temp = 83U; return 0;
    case 4U:
        if (getenv("ISG_MOCK_ACOUSTIC_UNSUPPORTED")) return 3;
        *temp = 65U;
        return 0;
    case 5U:
        if (getenv("ISG_MOCK_ACOUSTIC_UNSUPPORTED")) return 3;
        *temp = 83U;
        return 0;
    case 6U:
        if (getenv("ISG_MOCK_ACOUSTIC_UNSUPPORTED")) return 3;
        *temp = 88U;
        return 0;
    default:
        return 2;
    }
}
rc nvmlDeviceGetPowerManagementLimitConstraints(device d, unsigned *min, unsigned *max) {
    if (!gpu_from_handle(d)) return 2;
    if (getenv("ISG_MOCK_POWER_BOUNDS_BAD")) {
        *min = 350000U;
        *max = 300000U;
        return 0;
    }
    *min = 100000U;
    *max = 300000U;
    return 0;
}
rc nvmlDeviceGetPowerManagementDefaultLimit(device d, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    *v = g->index == 0U ? 240000U : 250000U;
    return 0;
}
rc nvmlDeviceGetPowerManagementLimit(device d, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    maybe_inject_power_external(g);
    *v = g->configured;
    return 0;
}
rc nvmlDeviceSetPowerManagementLimit(device d, unsigned v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    g->configured = quantize_power(v);
    arm_power_external(g);
    return 0;
}
rc nvmlDeviceGetEnforcedPowerLimit(device d, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    long override_mw = 0;
    if (env_long("ISG_FIXTURE_ENFORCED_POWER_MW", &override_mw) && override_mw >= 0) {
        *v = (unsigned)override_mw;
        return 0;
    }
    *v = g->index == 0U ? 160000U : 170000U;
    return 0;
}
rc nvmlDeviceGetPowerUsage(device d, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    *v = g->index == 0U ? 120000U : 145000U;
    return 0;
}
rc nvmlDeviceGetTotalEnergyConsumption(device d, unsigned long long *energy_mj) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    if (getenv("ISG_MOCK_ENERGY_OVERFLOW")) {
        *energy_mj = (1ULL << 53) + 1ULL;
        return 0;
    }
    *energy_mj = g->index == 0U ? 42000000ULL : 55000000ULL;
    return 0;
}
rc nvmlDeviceGetNumFans(device d, unsigned *n) {
    if (!gpu_from_handle(d)) return 2;
    *n = 2U;
    return 0;
}
rc nvmlDeviceGetMinMaxFanSpeed(device d, unsigned *min, unsigned *max) {
    if (!gpu_from_handle(d)) return 2;
    *min = 20U;
    *max = 100U;
    return 0;
}
rc nvmlDeviceGetFanControlPolicy_v2(device d, unsigned i, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || i >= 2U) return 2;
    *v = g->mode[i];
    return 0;
}
rc nvmlDeviceGetTargetFanSpeed(device d, unsigned i, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || i >= 2U) return 2;
    *v = g->target[i];
    return 0;
}
rc nvmlDeviceGetFanSpeed_v2(device d, unsigned i, unsigned *v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || i >= 2U) return 2;
    long sp = 0;
    if (i == 0U && env_long("ISG_MOCK_FAN0_SPEED", &sp) && sp >= 0) {
        *v = (unsigned)sp;
        return 0;
    }
    *v = g->target[i];
    return 0;
}
rc nvmlDeviceSetFanSpeed_v2(device d, unsigned i, unsigned v) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || i >= 2U || v > 100U) return 2;
    g->mode[i] = 1U;
    g->target[i] = v;
    return 0;
}
rc nvmlDeviceSetDefaultFanSpeed_v2(device d, unsigned i) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || i >= 2U) return 2;
    g->mode[i] = 0U;
    return 0;
}
rc nvmlDeviceSetGpuLockedClocks(device d, unsigned min, unsigned max) {
    if (!gpu_from_handle(d) || min > max) return 2;
    return 0;
}
rc nvmlDeviceResetGpuLockedClocks(device d) {
    return gpu_from_handle(d) ? 0 : 2;
}
rc nvmlDeviceGetMemoryInfo(device d, mem_v1 *m) {
    if (!gpu_from_handle(d)) return 2;
    if (getenv("ISG_MOCK_MEM_V1_BAD")) {
        m->total = 12ULL << 30;
        m->used = 13ULL << 30;
        m->free = 0ULL;
        return 0;
    }
    m->total = 12ULL << 30;
    m->used = 4ULL << 30;
    m->free = 8ULL << 30;
    return 0;
}
#if !HIDE_MEMORY_V2
rc nvmlDeviceGetMemoryInfo_v2(device d, mem_v2 *m) {
    if (!gpu_from_handle(d) || m->version != VERSION(mem_v2, 2U)) return 25;
    m->total = 12ULL << 30;
    m->reserved = 1ULL << 30;
    m->used = 3ULL << 30;
    m->free = 9ULL << 30;
    return 0;
}
#endif
rc nvmlDeviceGetBAR1MemoryInfo(device d, bar1_mem *m) {
    if (!gpu_from_handle(d)) return 2;
    if (getenv("ISG_MOCK_BAR1_BAD")) {
        m->total = 256ULL << 20;
        m->used = 300ULL << 20;
        m->free = 0ULL;
        return 0;
    }
    m->total = 256ULL << 20;
    m->used = 64ULL << 20;
    m->free = 192ULL << 20;
    return 0;
}
rc nvmlDeviceGetUtilizationRates(device d, utilization *u) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    u->gpu = g->index == 0U ? 70U : 35U;
    u->memory = g->index == 0U ? 20U : 15U;
    return 0;
}
rc nvmlDeviceGetEncoderUtilization(device d, unsigned *util, unsigned *period_us) {
    if (!gpu_from_handle(d)) return 2;
    long v = 0;
    if (env_long("ISG_MOCK_ENCODER_UTIL", &v) && v >= 0) {
        *util = (unsigned)v;
    } else {
        *util = 0U;
    }
    *period_us = 166667U;
    return 0;
}
rc nvmlDeviceGetDecoderUtilization(device d, unsigned *util, unsigned *period_us) {
    if (!gpu_from_handle(d)) return 2;
    long v = 0;
    if (env_long("ISG_MOCK_DECODER_UTIL", &v) && v >= 0) {
        *util = (unsigned)v;
    } else {
        *util = 12U;
    }
    *period_us = 166667U;
    return 0;
}
rc nvmlDeviceGetPcieThroughput(device d, unsigned direction, unsigned *rate) {
    if (!gpu_from_handle(d) || direction > 1U) return 2;
    *rate = direction == 0U ? 12345U : 0U;
    return 0;
}
rc nvmlDeviceGetCurrPcieLinkGeneration(device d, unsigned *gen) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    *gen = g->index == 0U ? 4U : 5U;
    return 0;
}
rc nvmlDeviceGetMaxPcieLinkGeneration(device d, unsigned *gen) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    *gen = g->index == 0U ? 4U : 5U;
    return 0;
}
rc nvmlDeviceGetCurrPcieLinkWidth(device d, unsigned *width) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    *width = g->index == 0U ? 16U : 8U;
    return 0;
}
rc nvmlDeviceGetMaxPcieLinkWidth(device d, unsigned *width) {
    if (!gpu_from_handle(d)) return 2;
    *width = 16U;
    return 0;
}
rc nvmlDeviceGetPcieReplayCounter(device d, unsigned *count) {
    MockGpu *g = gpu_from_handle(d);
    if (!g) return 2;
    *count = g->index == 0U ? 0U : 3U;
    return 0;
}
rc nvmlDeviceGetEccMode(device d, unsigned *current, unsigned *pending) {
    if (!gpu_from_handle(d)) return 2;
    if (BRANCH == 535) return 3;
    *current = 1U;
    *pending = 0U;
    return 0;
}
rc nvmlDeviceGetTotalEccErrors(device d, unsigned kind, unsigned period, unsigned long long *count) {
    if (!gpu_from_handle(d) || kind > 1U || period > 1U) return 2;
    if (BRANCH == 535) return 3;
    if (kind == 1U && period == 1U) return 4;
    *count = kind == 1U ? 5ULL : (period == 0U ? 0ULL : (BRANCH == 620 ? (1ULL << 53) + 1ULL : 57ULL));
    return 0;
}
rc nvmlDeviceGetFieldValues(device d, int n, field *f) {
    MockGpu *g = gpu_from_handle(d);
    if (!g || n < 0) return 2;
    struct timeval tv;
    gettimeofday(&tv, 0);
    int64_t now_us = (int64_t)tv.tv_sec * 1000000LL + (int64_t)tv.tv_usec;
    if (!g->timestamp) g->timestamp = now_us - 20000LL;
    int64_t sample_us = g->timestamp;
    const char *ft = getenv("ISG_MOCK_FIELD_TIME");
    if (ft && *ft) {
        if (strcmp(ft, "advance") == 0) {
            g->timestamp += 1LL;
            sample_us = g->timestamp;
        } else if (strcmp(ft, "zero") == 0) {
            sample_us = 0LL;
        } else if (strcmp(ft, "negative") == 0) {
            sample_us = -500LL;
        } else if (strcmp(ft, "backwards") == 0) {
            sample_us = g->timestamp - 1000LL;
        } else if (strcmp(ft, "future") == 0) {
            sample_us = now_us + 60000000LL;
        }
    }
    const char *fm = getenv("ISG_MOCK_FIELD_MODE");
    for (int i = 0; i < n; i++) {
        if (f[i].scope) return 2;
        f[i].us = sample_us;
        f[i].type = 1U;
        if (f[i].id == 82U) {
            f[i].status = getenv("ISG_FIXTURE_LOST") ? 15U : 4U;
            f[i].data.ui = 123U;
        } else if (f[i].id == 186U) {
            f[i].status = 0U;
            if (!fm || !*fm) {
                f[i].type = 1U;
                f[i].data.ui = 0U;
            } else if (strcmp(fm, "fp") == 0) {
                f[i].type = 0U;
                f[i].data.fp = 12345.5;
            } else if (strcmp(fm, "nan") == 0) {
                f[i].type = 0U;
                f[i].data.fp = (double)NAN;
            } else if (strcmp(fm, "inf") == 0) {
                f[i].type = 0U;
                f[i].data.fp = (double)INFINITY;
            } else if (strcmp(fm, "ul") == 0) {
                f[i].type = 2U;
                f[i].data.ul = 45678UL;
            } else if (strcmp(fm, "ull") == 0) {
                f[i].type = 3U;
                f[i].data.ull = 987654ULL;
            } else if (strcmp(fm, "ll") == 0) {
                f[i].type = 4U;
                f[i].data.ll = -42LL;
            } else if (strcmp(fm, "si") == 0) {
                f[i].type = 5U;
                f[i].data.si = -7;
            } else if (strcmp(fm, "us") == 0) {
                f[i].type = 6U;
                f[i].data.us = 321U;
            } else if (strcmp(fm, "unknown_type") == 0) {
                f[i].type = 99U;
                f[i].data.ui = 1U;
            } else if (strcmp(fm, "bad_id") == 0) {
                f[i].id = 999U;
                f[i].data.ui = 1U;
            } else if (strcmp(fm, "bad_scope") == 0) {
                f[i].scope = 1U;
                f[i].data.ui = 1U;
            } else {
                f[i].type = 1U;
                f[i].data.ui = 0U;
            }
        } else {
            f[i].status = 3U;
        }
    }
    return 0;
}
#if BRANCH == 535
#define CURRENT_REASONS nvmlDeviceGetCurrentClocksThrottleReasons
#define SUPPORTED_REASONS nvmlDeviceGetSupportedClocksThrottleReasons
#else
#define CURRENT_REASONS nvmlDeviceGetCurrentClocksEventReasons
#define SUPPORTED_REASONS nvmlDeviceGetSupportedClocksEventReasons
#endif
rc CURRENT_REASONS(device d, uint64_t *mask) {
    if (!gpu_from_handle(d)) return 2;
    uint64_t override = 0;
    if (env_u64("ISG_MOCK_CURRENT_REASONS", &override)) {
        *mask = override;
        return 0;
    }
    *mask = BRANCH == 535 ? (0x04ULL | 0x02ULL) : (0x01ULL | 0x100ULL);
    return 0;
}
rc SUPPORTED_REASONS(device d, uint64_t *mask) {
    if (!gpu_from_handle(d)) return 2;
    uint64_t override = 0;
    if (env_u64("ISG_MOCK_SUPPORTED_REASONS", &override)) {
        *mask = override;
        return 0;
    }
    *mask = 0x01ULL | 0x02ULL | 0x04ULL | 0x10ULL | 0x100ULL;
    return 0;
}
rc nvmlDeviceGetSupportedEventTypes(device d, uint64_t *k) {
    if (!gpu_from_handle(d)) return 2;
    *k = 8ULL;
    return 0;
}
rc nvmlEventSetCreate(void **s) {
    for (unsigned i = 0; i < MAX_EVENT_SETS; i++) {
        if (!event_sets[i].in_use) {
            event_sets[i].in_use = 1;
            event_sets[i].registered = NULL;
            event_sets[i].delivered = 0;
            *s = &event_sets[i];
            return 0;
        }
    }
    return 23;
}
rc nvmlDeviceRegisterEvents(device d, uint64_t k, void *s) {
    EventSet *es = event_set_from_handle(s);
    if (!gpu_from_handle(d) || !es || k != 8ULL) return 2;
    es->registered = d;
    return 0;
}
rc nvmlEventSetWait_v2(void *s, event *e, unsigned ms) {
    EventSet *es = event_set_from_handle(s);
    if (!es || ms != 0U || !es->registered) return 2;
    MockGpu *g = gpu_from_handle(es->registered);
    if (!g) return 15;
    if (es->delivered++) return 10;
    e->source = es->registered;
    e->kind = 8ULL;
    e->code = g->index == 0U ? 31ULL : 79ULL;
    return 0;
}
rc nvmlEventSetFree(void *s) {
    EventSet *es = event_set_from_handle(s);
    if (!es) return 2;
    es->in_use = 0;
    es->registered = NULL;
    es->delivered = 0;
    return 0;
}
