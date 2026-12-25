/* Synthetic device for testing the public ABI. This library runs only in an isolated test process. */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>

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
typedef struct { unsigned version; uint64_t total, reserved, free, used; } mem_v2;
typedef struct { unsigned gpu, memory; } utilization;
typedef struct { unsigned id, scope; int64_t us, latency; unsigned type, status; union { unsigned ui; uint64_t ull; double fp; } data; } field;
typedef struct { device source; uint64_t kind, code; unsigned gi, ci; } event;
#define VERSION(t,n) (((unsigned)sizeof(t)) | ((n)<<24))
#define VALID(d) ((d)==&token)
static int token, queue, delivered;
#if BRANCH != 620
static int global_offset[3], ext_global_armed[3], ext_global_reads[3];
#endif
#if BRANCH >= 570
static int scoped[3][3], ext_scoped_armed[3][3], ext_scoped_reads[3][3];
#endif
static unsigned configured = 240000, mode[2], target[2] = {32,36};
static int ext_power_armed, ext_power_reads;
static int64_t timestamp;
static const char *uuid(void) { return getenv("ISG_FIXTURE_REPLACED") ? "GPU-fixture-new" : "GPU-fixture-A"; }
static int env_long(const char *name, long *out) {
    const char *s = getenv(name);
    if (!s || !*s) return 0;
    char *end = NULL;
    long v = strtol(s, &end, 10);
    if (end == s || *end != '\0') return 0;
    *out = v;
    return 1;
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
static void arm_power_external(void) {
    long ext = 0;
    if (env_long("ISG_FIXTURE_EXTERNAL_POWER_MW", &ext) && ext >= 0) {
        ext_power_armed = 1;
        ext_power_reads = 0;
    } else {
        ext_power_armed = 0;
        ext_power_reads = 0;
    }
}
static void maybe_inject_power_external(void) {
    if (!ext_power_armed) return;
    long ext = 0;
    if (!env_long("ISG_FIXTURE_EXTERNAL_POWER_MW", &ext) || ext < 0) {
        ext_power_armed = 0;
        ext_power_reads = 0;
        return;
    }
    if (ext_power_reads >= external_after_reads()) {
        configured = (unsigned)ext;
        ext_power_armed = 0;
        ext_power_reads = 0;
    } else {
        ext_power_reads++;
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
    if (strlen(s)+1 > size) return 7;
    memcpy(out,s,strlen(s)+1); return 0;
}
rc nvmlInit_v2(void) { return 0; }
rc nvmlShutdown(void) { return 0; }
rc nvmlDeviceGetCount_v2(unsigned *n) { *n=1; return 0; }
rc nvmlSystemGetDriverVersion(char *out,unsigned len) { return text(out,len,"synthetic"); }
rc nvmlDeviceGetHandleByIndex_v2(unsigned i, device *d) { if (i) return 2; *d=&token; return 0; }
rc nvmlDeviceGetHandleByUUID(const char *id, device *d) { if (strcmp(id,uuid())) return 6; *d=&token; return 0; }
rc nvmlDeviceGetUUID(device d,char *s,unsigned len) { return VALID(d) ? text(s,len,uuid()) : 2; }
rc nvmlDeviceGetName(device d,char *s,unsigned len) { return VALID(d) ? text(s,len,"Synthetic public GPU") : 2; }
rc nvmlDeviceGetPciInfo_v3(device d,pci *p) {
    if (!VALID(d)) return 2;
    p->domain=0x12345; p->bus=0x21; p->slot=3; return text(p->id,sizeof(p->id),"00012345:21:03.7");
}
rc nvmlDeviceGetSupportedPerformanceStates(device d,unsigned *states,unsigned size) {
    if (!VALID(d) || size != 16*sizeof(unsigned)) return 2;
    for (int i=0;i<16;i++) states[i]=32;
    states[0]=0; states[1]=2; return 0;
}
rc nvmlDeviceGetMinMaxClockOfPState(device d,unsigned type,unsigned state,unsigned *min,unsigned *max) {
    if (!VALID(d) || type || (state!=0 && state!=2)) return 3;
    *min=900; *max=2400; return 0;
}
#if BRANCH != 620
rc nvmlDeviceGetGpcClkMinMaxVfOffset(device d,int *min,int *max) { if (!VALID(d)) return 2; *min=-200; *max=200; return 0; }
rc nvmlDeviceGetMemClkMinMaxVfOffset(device d,int *min,int *max) { return nvmlDeviceGetGpcClkMinMaxVfOffset(d,min,max); }
rc nvmlDeviceGetGpcClkVfOffset(device d,int *v) {
    if (!VALID(d)) return 2;
    maybe_inject_clock_external(&ext_global_armed[0], &ext_global_reads[0], &global_offset[0]);
    *v=global_offset[0]; return 0;
}
rc nvmlDeviceGetMemClkVfOffset(device d,int *v) {
    if (!VALID(d)) return 2;
    maybe_inject_clock_external(&ext_global_armed[2], &ext_global_reads[2], &global_offset[2]);
    *v=global_offset[2]; return 0;
}
rc nvmlDeviceSetGpcClkVfOffset(device d,int v) {
    if (!VALID(d)) return 2;
    global_offset[0]=quantize_clock(v);
    arm_clock_external(&ext_global_armed[0], &ext_global_reads[0]);
    return 0;
}
rc nvmlDeviceSetMemClkVfOffset(device d,int v) {
    if (!VALID(d)) return 2;
    global_offset[2]=quantize_clock(v);
    arm_clock_external(&ext_global_armed[2], &ext_global_reads[2]);
    return 0;
}
#endif
#if BRANCH >= 570
rc nvmlDeviceGetClockOffsets(device d,offset *o) {
    if (!VALID(d) || o->version!=VERSION(offset,1)) return 25;
    if ((o->domain!=0 && o->domain!=2) || (o->state!=0 && o->state!=2)) return 3;
    if (o->state==0 && o->domain==2 && getenv("ISG_FIXTURE_P0_GET_DENIED")) return 4;
    maybe_inject_clock_external(
        &ext_scoped_armed[o->domain][o->state],
        &ext_scoped_reads[o->domain][o->state],
        &scoped[o->domain][o->state]);
    o->min=-200; o->max=200; o->current=scoped[o->domain][o->state]; return 0;
}
#if !HIDE_MODERN_SETTER
rc nvmlDeviceSetClockOffsets(device d,offset *o) {
    if (!VALID(d) || o->version!=VERSION(offset,1)) return 25;
    if ((o->domain!=0 && o->domain!=2) || (o->state!=0 && o->state!=2)) return 3;
    if (o->state==2 || (o->state==0 && o->domain==2 && getenv("ISG_FIXTURE_P0_SET_DENIED"))) return 4;
    scoped[o->domain][o->state]=quantize_clock(o->current);
    arm_clock_external(
        &ext_scoped_armed[o->domain][o->state],
        &ext_scoped_reads[o->domain][o->state]);
    return 0;
}
#endif
rc nvmlDeviceGetTemperatureV(device d,temperature *t) {
    if (!VALID(d) || t->version!=VERSION(temperature,1)) return 25;
    if (t->sensor==0) {t->temperature=45;return 0;}
    /* This fixture only defines the core sensor. Catch unverified numeric selectors. */
    abort();
}
rc nvmlDeviceGetFanSpeedRPM(device d,fan *f) {
    if (!VALID(d) || f->version!=VERSION(fan,1) || f->fan>=2) return 2;
    f->rpm=1800+f->fan;return 0;
}
rc nvmlDeviceSetPowerManagementLimit_v2(device d,power *p) {
    if (!VALID(d) || p->scope!=0 || p->version!=VERSION(power,2)) return 25;
    configured=quantize_power(p->mw);
    arm_power_external();
    return 0;
}
#endif
rc nvmlDeviceGetTemperature(device d,unsigned sensor,unsigned *v) {if(!VALID(d)||sensor) return 2; *v=45;return 0;}
rc nvmlDeviceGetPowerManagementLimitConstraints(device d,unsigned *min,unsigned *max) {if(!VALID(d))return 2; *min=100000;*max=300000;return 0;}
rc nvmlDeviceGetPowerManagementDefaultLimit(device d,unsigned *v) {if(!VALID(d))return 2; *v=240000;return 0;}
rc nvmlDeviceGetPowerManagementLimit(device d,unsigned *v) {
    if(!VALID(d))return 2;
    maybe_inject_power_external();
    *v=configured; return 0;
}
rc nvmlDeviceSetPowerManagementLimit(device d,unsigned v) {
    if(!VALID(d))return 2;
    configured=quantize_power(v);
    arm_power_external();
    return 0;
}
rc nvmlDeviceGetEnforcedPowerLimit(device d,unsigned *v) {
    if(!VALID(d))return 2;
    long override_mw = 0;
    if (env_long("ISG_FIXTURE_ENFORCED_POWER_MW", &override_mw) && override_mw >= 0) {
        *v = (unsigned)override_mw;
        return 0;
    }
    *v=160000; return 0;
}
rc nvmlDeviceGetPowerUsage(device d,unsigned *v) {if(!VALID(d))return 2; *v=120000;return 0;}
rc nvmlDeviceGetNumFans(device d,unsigned *n) {if(!VALID(d))return 2; *n=2;return 0;}
rc nvmlDeviceGetMinMaxFanSpeed(device d,unsigned *min,unsigned *max) {if(!VALID(d))return 2; *min=20;*max=100;return 0;}
rc nvmlDeviceGetFanControlPolicy_v2(device d,unsigned i,unsigned *v) {if(!VALID(d)||i>=2)return 2; *v=mode[i];return 0;}
rc nvmlDeviceGetTargetFanSpeed(device d,unsigned i,unsigned *v) {if(!VALID(d)||i>=2)return 2; *v=target[i];return 0;}
rc nvmlDeviceSetFanSpeed_v2(device d,unsigned i,unsigned v) {if(!VALID(d)||i>=2||v>100)return 2; mode[i]=1;target[i]=v;return 0;}
rc nvmlDeviceSetDefaultFanSpeed_v2(device d,unsigned i) {if(!VALID(d)||i>=2)return 2; mode[i]=0;return 0;}
rc nvmlDeviceSetGpuLockedClocks(device d,unsigned min,unsigned max) {if(!VALID(d)||min>max)return 2;return 0;}
rc nvmlDeviceResetGpuLockedClocks(device d) {return VALID(d)?0:2;}
rc nvmlDeviceGetMemoryInfo_v2(device d,mem_v2 *m) {
    if(!VALID(d)||m->version!=VERSION(mem_v2,2))return 25;
    m->total=12ULL<<30; m->reserved=1ULL<<30; m->used=3ULL<<30; m->free=9ULL<<30;return 0;
}
rc nvmlDeviceGetUtilizationRates(device d, utilization *u) {if(!VALID(d))return 2;u->gpu=70;u->memory=20;return 0;}
rc nvmlDeviceGetPcieThroughput(device d,unsigned direction,unsigned *rate) {
    if(!VALID(d)||direction>1)return 2;
    *rate=direction==0 ? 12345 : 0; return 0;
}
rc nvmlDeviceGetEccMode(device d,unsigned *current,unsigned *pending) {
    if(!VALID(d))return 2;
    if(BRANCH==535)return 3;
    *current=1;*pending=0;return 0;
}
rc nvmlDeviceGetTotalEccErrors(device d,unsigned kind,unsigned period,unsigned long long *count) {
    if(!VALID(d)||kind>1||period>1)return 2;
    if(BRANCH==535)return 3;
    if(kind==1&&period==1)return 4;
    *count=kind==1 ? 5 : (period==0 ? 0 : (BRANCH==620 ? (1ULL<<53)+1 : 57));
    return 0;
}
rc nvmlDeviceGetFieldValues(device d,int n,field *f) {
    if (!VALID(d)) return 2;
    struct timeval tv;
    if (!timestamp) {gettimeofday(&tv,0);timestamp=(int64_t)tv.tv_sec*1000000+tv.tv_usec-20000;}
    for (int i=0;i<n;i++) {
        if (f[i].scope) return 2;
        f[i].us=timestamp;f[i].type=1;
        if(f[i].id==82) {f[i].status=getenv("ISG_FIXTURE_LOST")?15:4;f[i].data.ui=123;}
        else if(f[i].id==186) {f[i].status=0;f[i].data.ui=0;}
        else {f[i].status=3;}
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
rc CURRENT_REASONS(device d,uint64_t *mask) {if(!VALID(d))return 2;*mask=BRANCH==535 ? 0x04 : 0x01;return 0;}
rc SUPPORTED_REASONS(device d,uint64_t *mask) {if(!VALID(d))return 2;*mask=0x01|0x04;return 0;}
rc nvmlDeviceGetSupportedEventTypes(device d,uint64_t *k) {if(!VALID(d))return 2;*k=8;return 0;}
rc nvmlEventSetCreate(void **s) {*s=&queue;return 0;}
rc nvmlDeviceRegisterEvents(device d,uint64_t k,void *s) {return VALID(d)&&k==8&&s==&queue ? 0:2;}
rc nvmlEventSetWait_v2(void *s,event *e,unsigned ms) {
    if (s!=&queue || ms!=0) return 2;
    if(delivered++)return 10;
    e->source=&token;e->kind=8;e->code=31;return 0;
}
rc nvmlEventSetFree(void *s) {return s==&queue?0:2;}
