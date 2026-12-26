/* Compile on x86-64 Linux with -I pointing at a tagged NVIDIA nvml.h.
 * This check consumes the unmodified vendor header independently of the synthetic library. */
#include <stddef.h>
#ifndef __nvml_nvml_h__
#include "nvml.h"
#endif
#define LAYOUT(t,n,m,off) _Static_assert(sizeof(t)==n && offsetof(t,m)==off,#t)
#define SIGNATURE(f,...) _Static_assert(__builtin_types_compatible_p(__typeof__(f), nvmlReturn_t(__VA_ARGS__)),#f)
LAYOUT(nvmlPciInfo_t,68,busId,36);
LAYOUT(nvmlMemory_t,24,used,16);
LAYOUT(nvmlBAR1Memory_t,24,bar1Used,16);
LAYOUT(nvmlMemory_v2_t,40,total,8);
LAYOUT(nvmlFieldValue_t,40,value,32);
LAYOUT(nvmlEventData_t,32,gpuInstanceId,24);
LAYOUT(nvmlPowerValue_v2_t,12,powerValueMw,8);
_Static_assert(sizeof(nvmlPowerScopeType_t)==1,"power scope");
SIGNATURE(nvmlDeviceGetHandleByPciBusId_v2,const char *,nvmlDevice_t *);
SIGNATURE(nvmlDeviceGetPciInfo_v3,nvmlDevice_t,nvmlPciInfo_t *);
SIGNATURE(nvmlDeviceGetVbiosVersion,nvmlDevice_t,char *,unsigned int);
SIGNATURE(nvmlDeviceGetSupportedPerformanceStates,nvmlDevice_t,nvmlPstates_t *,unsigned int);
SIGNATURE(nvmlDeviceGetPerformanceState,nvmlDevice_t,nvmlPstates_t *);
SIGNATURE(nvmlDeviceGetClockInfo,nvmlDevice_t,nvmlClockType_t,unsigned int *);
SIGNATURE(nvmlDeviceGetMaxClockInfo,nvmlDevice_t,nvmlClockType_t,unsigned int *);
SIGNATURE(nvmlDeviceGetMinMaxClockOfPState,nvmlDevice_t,nvmlClockType_t,nvmlPstates_t,unsigned int *,unsigned int *);
SIGNATURE(nvmlDeviceGetGpcClkMinMaxVfOffset,nvmlDevice_t,int *,int *);
SIGNATURE(nvmlDeviceGetMemClkMinMaxVfOffset,nvmlDevice_t,int *,int *);
SIGNATURE(nvmlDeviceSetMemClkVfOffset,nvmlDevice_t,int);
SIGNATURE(nvmlDeviceGetFanControlPolicy_v2,nvmlDevice_t,unsigned int,nvmlFanControlPolicy_t *);
SIGNATURE(nvmlDeviceGetFanSpeed_v2,nvmlDevice_t,unsigned int,unsigned int *);
SIGNATURE(nvmlDeviceGetMinMaxFanSpeed,nvmlDevice_t,unsigned int *,unsigned int *);
SIGNATURE(nvmlDeviceSetFanSpeed_v2,nvmlDevice_t,unsigned int,unsigned int);
SIGNATURE(nvmlDeviceSetDefaultFanSpeed_v2,nvmlDevice_t,unsigned int);
SIGNATURE(nvmlDeviceGetPowerManagementLimitConstraints,nvmlDevice_t,unsigned int *,unsigned int *);
SIGNATURE(nvmlDeviceGetPowerManagementDefaultLimit,nvmlDevice_t,unsigned int *);
SIGNATURE(nvmlDeviceGetTotalEnergyConsumption,nvmlDevice_t,unsigned long long *);
SIGNATURE(nvmlDeviceSetPowerManagementLimit_v2,nvmlDevice_t,nvmlPowerValue_v2_t *);
SIGNATURE(nvmlDeviceGetTemperatureThreshold,nvmlDevice_t,nvmlTemperatureThresholds_t,unsigned int *);
SIGNATURE(nvmlDeviceGetEncoderUtilization,nvmlDevice_t,unsigned int *,unsigned int *);
SIGNATURE(nvmlDeviceGetDecoderUtilization,nvmlDevice_t,unsigned int *,unsigned int *);
SIGNATURE(nvmlDeviceGetMemoryInfo,nvmlDevice_t,nvmlMemory_t *);
SIGNATURE(nvmlDeviceGetBAR1MemoryInfo,nvmlDevice_t,nvmlBAR1Memory_t *);
SIGNATURE(nvmlDeviceGetFieldValues,nvmlDevice_t,int,nvmlFieldValue_t *);
SIGNATURE(nvmlDeviceGetTotalEccErrors,nvmlDevice_t,nvmlMemoryErrorType_t,nvmlEccCounterType_t,unsigned long long *);
SIGNATURE(nvmlDeviceGetEccMode,nvmlDevice_t,nvmlEnableState_t *,nvmlEnableState_t *);
SIGNATURE(nvmlDeviceGetCurrentClocksThrottleReasons,nvmlDevice_t,unsigned long long *);
SIGNATURE(nvmlDeviceGetSupportedClocksThrottleReasons,nvmlDevice_t,unsigned long long *);
_Static_assert(NVML_MEMORY_ERROR_TYPE_CORRECTED==0 && NVML_MEMORY_ERROR_TYPE_UNCORRECTED==1,"ECC error kinds");
_Static_assert(NVML_VOLATILE_ECC==0 && NVML_AGGREGATE_ECC==1,"ECC counter lifetimes");
_Static_assert(NVML_TEMPERATURE_GPU==0,"core temperature sensor");
_Static_assert(NVML_CLOCK_GRAPHICS==0 && NVML_CLOCK_SM==1 && NVML_CLOCK_MEM==2 && NVML_CLOCK_VIDEO==3,"clock domains");
_Static_assert(NVML_TEMPERATURE_THRESHOLD_SHUTDOWN==0 && NVML_TEMPERATURE_THRESHOLD_SLOWDOWN==1
    && NVML_TEMPERATURE_THRESHOLD_MEM_MAX==2 && NVML_TEMPERATURE_THRESHOLD_GPU_MAX==3
    && NVML_TEMPERATURE_THRESHOLD_ACOUSTIC_MIN==4 && NVML_TEMPERATURE_THRESHOLD_ACOUSTIC_CURR==5
    && NVML_TEMPERATURE_THRESHOLD_ACOUSTIC_MAX==6,"temperature thresholds");
_Static_assert(NVML_VALUE_TYPE_DOUBLE==0 && NVML_VALUE_TYPE_UNSIGNED_INT==1
    && NVML_VALUE_TYPE_UNSIGNED_LONG==2 && NVML_VALUE_TYPE_UNSIGNED_LONG_LONG==3
    && NVML_VALUE_TYPE_SIGNED_LONG_LONG==4 && NVML_VALUE_TYPE_SIGNED_INT==5,"field value types");
_Static_assert(nvmlClocksThrottleReasonGpuIdle==0x01ULL
    && nvmlClocksThrottleReasonApplicationsClocksSetting==0x02ULL
    && nvmlClocksThrottleReasonSwPowerCap==0x04ULL
    && nvmlClocksThrottleReasonHwSlowdown==0x08ULL
    && nvmlClocksThrottleReasonSyncBoost==0x10ULL
    && nvmlClocksThrottleReasonSwThermalSlowdown==0x20ULL
    && nvmlClocksThrottleReasonHwThermalSlowdown==0x40ULL
    && nvmlClocksThrottleReasonHwPowerBrakeSlowdown==0x80ULL
    && nvmlClocksThrottleReasonDisplayClockSetting==0x100ULL,"clock throttle reasons");
#ifdef nvmlClocksEventReasonGpuIdle
_Static_assert(nvmlClocksEventReasonGpuIdle==0x01ULL
    && nvmlClocksEventReasonApplicationsClocksSetting==0x02ULL
    && nvmlClocksEventReasonSwPowerCap==0x04ULL
    && nvmlClocksEventReasonHwSlowdown==0x08ULL
    && nvmlClocksEventReasonSyncBoost==0x10ULL
    && nvmlClocksEventReasonSwThermalSlowdown==0x20ULL
    && nvmlClocksEventReasonHwThermalSlowdown==0x40ULL
    && nvmlClocksEventReasonHwPowerBrakeSlowdown==0x80ULL
    && nvmlClocksEventReasonDisplayClockSetting==0x100ULL,"clock event reasons");
SIGNATURE(nvmlDeviceGetCurrentClocksEventReasons,nvmlDevice_t,unsigned long long *);
SIGNATURE(nvmlDeviceGetSupportedClocksEventReasons,nvmlDevice_t,unsigned long long *);
#endif
SIGNATURE(nvmlDeviceGetPcieThroughput,nvmlDevice_t,nvmlPcieUtilCounter_t,unsigned int *);
SIGNATURE(nvmlDeviceGetCurrPcieLinkGeneration,nvmlDevice_t,unsigned int *);
SIGNATURE(nvmlDeviceGetMaxPcieLinkGeneration,nvmlDevice_t,unsigned int *);
SIGNATURE(nvmlDeviceGetCurrPcieLinkWidth,nvmlDevice_t,unsigned int *);
SIGNATURE(nvmlDeviceGetMaxPcieLinkWidth,nvmlDevice_t,unsigned int *);
SIGNATURE(nvmlDeviceGetPcieReplayCounter,nvmlDevice_t,unsigned int *);
_Static_assert(NVML_PCIE_UTIL_TX_BYTES==0 && NVML_PCIE_UTIL_RX_BYTES==1,"PCIe throughput direction");
SIGNATURE(nvmlEventSetWait_v2,nvmlEventSet_t,nvmlEventData_t *,unsigned int);
#ifdef nvmlClockOffset_v1
LAYOUT(nvmlClockOffset_v1_t,24,clockOffsetMHz,12);
LAYOUT(nvmlFanSpeedInfo_v1_t,12,speed,8);
LAYOUT(nvmlTemperature_v1_t,12,temperature,8);
_Static_assert(NVML_VALUE_TYPE_UNSIGNED_SHORT==6,"field value unsigned short");
SIGNATURE(nvmlDeviceGetClockOffsets,nvmlDevice_t,nvmlClockOffset_t *);
SIGNATURE(nvmlDeviceSetClockOffsets,nvmlDevice_t,nvmlClockOffset_t *);
SIGNATURE(nvmlDeviceGetFanSpeedRPM,nvmlDevice_t,nvmlFanSpeedInfo_t *);
SIGNATURE(nvmlDeviceGetTemperatureV,nvmlDevice_t,nvmlTemperature_t *);
#endif
