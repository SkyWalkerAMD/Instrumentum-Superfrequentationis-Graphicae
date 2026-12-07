/* Linux dlopen test fixture. Only the linker-selected public ABI names are exported. */
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>

typedef struct nvmlDevice_st *nvmlDevice_t;
typedef struct test_clock_offset nvmlClockOffset_t;
static atomic_uint references;

static void record(char event) {
    FILE *log = fopen("calls", "ab");
    if (!log || fputc(event, log) == EOF || fclose(log) != 0) abort();
}

static unsigned status(const char *file) {
    FILE *input = fopen(file, "r");
    if (!input) return 0;
    unsigned value;
    if (fscanf(input, "%u", &value) != 1 || fclose(input) != 0) abort();
    return value;
}

unsigned nvmlInit_v2(void) {
    record('I');
    unsigned result = status("init-status");
    if (result == 0) atomic_fetch_add(&references, 1);
    return result;
}

unsigned nvmlShutdown(void) {
    record('S');
    if (atomic_fetch_sub(&references, 1) == 0) abort();
    return status("shutdown-status");
}

unsigned nvmlDeviceGetCount_v2(unsigned *count) {
    if (atomic_load(&references) == 0) return 1;
    if (!count) return 2;
    *count = 2;
    return 0;
}

/* These functions are only probed for export availability. */
#define PROBE_ONLY(name, args) unsigned name args { return 3; }
PROBE_ONLY(nvmlDeviceGetClockOffsets, (nvmlDevice_t d, nvmlClockOffset_t *offset))
PROBE_ONLY(nvmlDeviceSetClockOffsets, (nvmlDevice_t d, nvmlClockOffset_t *offset))
PROBE_ONLY(nvmlDeviceGetGpcClkVfOffset, (nvmlDevice_t d, int *offset))
PROBE_ONLY(nvmlDeviceGetGpcClkMinMaxVfOffset, (nvmlDevice_t d, int *min, int *max))
PROBE_ONLY(nvmlDeviceSetGpcClkVfOffset, (nvmlDevice_t d, int offset))
PROBE_ONLY(nvmlDeviceGetMemClkVfOffset, (nvmlDevice_t d, int *offset))
PROBE_ONLY(nvmlDeviceGetMemClkMinMaxVfOffset, (nvmlDevice_t d, int *min, int *max))
PROBE_ONLY(nvmlDeviceSetMemClkVfOffset, (nvmlDevice_t d, int offset))
