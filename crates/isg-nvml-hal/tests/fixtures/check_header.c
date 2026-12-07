/* Compile on x86-64 Linux with -I pointing at a tagged NVIDIA nvml.h.
 * This check consumes the unmodified vendor header independently of the synthetic library. */
#include <stddef.h>
#ifndef __nvml_nvml_h__
#include "nvml.h"
#endif
#define LAYOUT(t,n,m,off) _Static_assert(sizeof(t)==n && offsetof(t,m)==off,#t)
#define SIGNATURE(f,...) _Static_assert(__builtin_types_compatible_p(__typeof__(f), nvmlReturn_t(__VA_ARGS__)),#f)
LAYOUT(nvmlPciInfo_t,68,busId,36);
LAYOUT(nvmlMemory_v2_t,40,total,8);
LAYOUT(nvmlFieldValue_t,40,value,32);
LAYOUT(nvmlEventData_t,32,gpuInstanceId,24);
LAYOUT(nvmlPowerValue_v2_t,12,powerValueMw,8);
_Static_assert(sizeof(nvmlPowerScopeType_t)==1,"power scope");
SIGNATURE(nvmlDeviceGetPciInfo_v3,nvmlDevice_t,nvmlPciInfo_t *);
SIGNATURE(nvmlDeviceGetSupportedPerformanceStates,nvmlDevice_t,nvmlPstates_t *,unsigned int);
SIGNATURE(nvmlDeviceGetMinMaxClockOfPState,nvmlDevice_t,nvmlClockType_t,nvmlPstates_t,unsigned int *,unsigned int *);
SIGNATURE(nvmlDeviceGetGpcClkMinMaxVfOffset,nvmlDevice_t,int *,int *);
SIGNATURE(nvmlDeviceGetMemClkMinMaxVfOffset,nvmlDevice_t,int *,int *);
SIGNATURE(nvmlDeviceSetMemClkVfOffset,nvmlDevice_t,int);
SIGNATURE(nvmlDeviceGetFanControlPolicy_v2,nvmlDevice_t,unsigned int,nvmlFanControlPolicy_t *);
SIGNATURE(nvmlDeviceGetMinMaxFanSpeed,nvmlDevice_t,unsigned int *,unsigned int *);
SIGNATURE(nvmlDeviceSetFanSpeed_v2,nvmlDevice_t,unsigned int,unsigned int);
SIGNATURE(nvmlDeviceSetDefaultFanSpeed_v2,nvmlDevice_t,unsigned int);
SIGNATURE(nvmlDeviceSetPowerManagementLimit_v2,nvmlDevice_t,nvmlPowerValue_v2_t *);
SIGNATURE(nvmlDeviceGetFieldValues,nvmlDevice_t,int,nvmlFieldValue_t *);
SIGNATURE(nvmlEventSetWait_v2,nvmlEventSet_t,nvmlEventData_t *,unsigned int);
#ifdef nvmlClockOffset_v1
LAYOUT(nvmlClockOffset_v1_t,24,clockOffsetMHz,12);
LAYOUT(nvmlFanSpeedInfo_v1_t,12,speed,8);
LAYOUT(nvmlTemperature_v1_t,12,temperature,8);
SIGNATURE(nvmlDeviceGetClockOffsets,nvmlDevice_t,nvmlClockOffset_t *);
SIGNATURE(nvmlDeviceSetClockOffsets,nvmlDevice_t,nvmlClockOffset_t *);
SIGNATURE(nvmlDeviceGetFanSpeedRPM,nvmlDevice_t,nvmlFanSpeedInfo_t *);
SIGNATURE(nvmlDeviceGetTemperatureV,nvmlDevice_t,nvmlTemperature_t *);
#endif
