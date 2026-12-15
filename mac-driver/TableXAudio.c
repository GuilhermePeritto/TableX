// TableXAudio: a minimal AudioServerPlugIn (HAL plug-in) for the TableX app.
//
// It publishes one device, "TableX", with one output stream and one input
// stream (48 kHz, 2 channels, float32) joined by an internal ring buffer: what
// is played into the output comes back out of the input (loopback). The
// TableX app plays the remote microphone into the output; meeting apps pick
// "TableX" as their microphone.
//
// Written against <CoreAudio/AudioServerPlugIn.h>, following the structure of
// Apple's NullAudio sample (single file: plug-in, device, streams; clock
// derived from the host time).
//
// The input never replays stale audio: every frame of the ring has a sample
// time, and a read of a frame that was not written (or was written more than
// one ring ago) returns zeros. The ring is also zeroed when IO starts and
// stops.

#include <CoreAudio/AudioServerPlugIn.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stdint.h>
#include <string.h>

// ------------------------------------------------------------------ constants

#define kDeviceUID "app.tablex.audio.device"
#define kDeviceModelUID "app.tablex.audio.model"
#define kDeviceName "TableX"
#define kManufacturer "TableX"

#define kSampleRate 48000.0
#define kChannels 2
#define kBytesPerFrame (kChannels * (UInt32)sizeof(Float32))
// 200 ms ring; also the zero time stamp period.
#define kRingFrames 9600

enum {
    kObjectID_PlugIn = kAudioObjectPlugInObject,
    kObjectID_Device = 2,
    kObjectID_StreamInput = 3,
    kObjectID_StreamOutput = 4,
};

// ---------------------------------------------------------------------- state

static AudioServerPlugInHostRef gHost = NULL;
static UInt32 gRefCount = 0;
static pthread_mutex_t gStateMutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t gIOMutex = PTHREAD_MUTEX_INITIALIZER;

static Float64 gHostTicksPerFrame = 0.0;
static UInt32 gIOCount = 0;
static UInt64 gAnchorHostTime = 0;
static UInt64 gNumberTimeStamps = 0;
static Boolean gInputActive = true;
static Boolean gOutputActive = true;

static Float32 gRing[kRingFrames * kChannels];
// One past the newest sample time written into the ring. Frames in
// [gWriteEnd - kRingFrames, gWriteEnd) hold audio; any other read is silence.
static SInt64 gWriteEnd = 0;

// ------------------------------------------------------------- ring buffer

static UInt32 RingIndex(SInt64 inSampleTime) {
    SInt64 i = inSampleTime % kRingFrames;
    if (i < 0) {
        i += kRingFrames;
    }
    return (UInt32)i;
}

// Zeroes [inStart, inStart + inFrames) of the ring (inFrames <= kRingFrames).
static void RingZero(SInt64 inStart, SInt64 inFrames) {
    for (SInt64 t = inStart; t < inStart + inFrames; t++) {
        UInt32 i = RingIndex(t);
        for (UInt32 c = 0; c < kChannels; c++) {
            gRing[i * kChannels + c] = 0.0f;
        }
    }
}

// Caller holds gIOMutex.
static void RingReset(void) {
    memset(gRing, 0, sizeof(gRing));
    gWriteEnd = 0;
}

// Caller holds gIOMutex.
static void RingWrite(SInt64 inStart, UInt32 inFrames, const Float32* inData) {
    SInt64 start = inStart;
    const Float32* data = inData;
    SInt64 frames = inFrames;
    if (frames > kRingFrames) {
        data += (frames - kRingFrames) * kChannels;
        start += frames - kRingFrames;
        frames = kRingFrames;
    }
    SInt64 end = start + frames;
    // A gap since the last write (the writer paused): it must read as
    // silence, not as what the ring held a lap ago.
    SInt64 gapStart = gWriteEnd;
    if (gapStart < end - kRingFrames) {
        gapStart = end - kRingFrames;
    }
    if (gapStart < start) {
        RingZero(gapStart, start - gapStart);
    }
    for (SInt64 f = 0; f < frames; f++) {
        UInt32 i = RingIndex(start + f);
        for (UInt32 c = 0; c < kChannels; c++) {
            gRing[i * kChannels + c] = data[f * kChannels + c];
        }
    }
    if (end > gWriteEnd) {
        gWriteEnd = end;
    }
}

// Caller holds gIOMutex.
static void RingRead(SInt64 inStart, UInt32 inFrames, Float32* outData) {
    for (UInt32 f = 0; f < inFrames; f++) {
        SInt64 t = inStart + f;
        Boolean valid = t < gWriteEnd && t >= gWriteEnd - kRingFrames;
        UInt32 i = RingIndex(t);
        for (UInt32 c = 0; c < kChannels; c++) {
            outData[f * kChannels + c] = valid ? gRing[i * kChannels + c] : 0.0f;
        }
    }
}

// ------------------------------------------------------------------- helpers

static AudioStreamBasicDescription StreamFormat(void) {
    AudioStreamBasicDescription f;
    memset(&f, 0, sizeof(f));
    f.mSampleRate = kSampleRate;
    f.mFormatID = kAudioFormatLinearPCM;
    f.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagsNativeEndian | kAudioFormatFlagIsPacked;
    f.mBytesPerPacket = kBytesPerFrame;
    f.mFramesPerPacket = 1;
    f.mBytesPerFrame = kBytesPerFrame;
    f.mChannelsPerFrame = kChannels;
    f.mBitsPerChannel = 32;
    return f;
}

static Boolean IsStream(AudioObjectID inObjectID) {
    return inObjectID == kObjectID_StreamInput || inObjectID == kObjectID_StreamOutput;
}

// Streams of the device seen from a scope: the global scope sees both.
static UInt32 DeviceStreams(AudioObjectPropertyScope inScope, AudioObjectID outIDs[2]) {
    UInt32 n = 0;
    if (inScope == kAudioObjectPropertyScopeGlobal || inScope == kAudioObjectPropertyScopeInput) {
        outIDs[n++] = kObjectID_StreamInput;
    }
    if (inScope == kAudioObjectPropertyScopeGlobal || inScope == kAudioObjectPropertyScopeOutput) {
        outIDs[n++] = kObjectID_StreamOutput;
    }
    return n;
}

#define kChannelLayoutSize \
    ((UInt32)(offsetof(AudioChannelLayout, mChannelDescriptions) + kChannels * sizeof(AudioChannelDescription)))

// ---------------------------------------------------------- driver interface

static HRESULT TableX_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface);
static ULONG TableX_AddRef(void* inDriver);
static ULONG TableX_Release(void* inDriver);
static OSStatus TableX_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost);
static OSStatus TableX_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription,
                                    const AudioServerPlugInClientInfo* inClientInfo, AudioObjectID* outDeviceObjectID);
static OSStatus TableX_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID);
static OSStatus TableX_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                       const AudioServerPlugInClientInfo* inClientInfo);
static OSStatus TableX_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                          const AudioServerPlugInClientInfo* inClientInfo);
static OSStatus TableX_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver,
                                                        AudioObjectID inDeviceObjectID, UInt64 inChangeAction,
                                                        void* inChangeInfo);
static OSStatus TableX_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver,
                                                      AudioObjectID inDeviceObjectID, UInt64 inChangeAction,
                                                      void* inChangeInfo);
static Boolean TableX_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                  pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress);
static OSStatus TableX_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                          pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                          Boolean* outIsSettable);
static OSStatus TableX_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                           pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                           UInt32 inQualifierDataSize, const void* inQualifierData,
                                           UInt32* outDataSize);
static OSStatus TableX_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                       pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                       UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize,
                                       UInt32* outDataSize, void* outData);
static OSStatus TableX_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                       pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                       UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize,
                                       const void* inData);
static OSStatus TableX_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus TableX_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus TableX_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                        UInt32 inClientID, Float64* outSampleTime, UInt64* outHostTime,
                                        UInt64* outSeed);
static OSStatus TableX_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                         UInt32 inClientID, UInt32 inOperationID, Boolean* outWillDo,
                                         Boolean* outWillDoInPlace);
static OSStatus TableX_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                        UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize,
                                        const AudioServerPlugInIOCycleInfo* inIOCycleInfo);
static OSStatus TableX_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                     AudioObjectID inStreamObjectID, UInt32 inClientID, UInt32 inOperationID,
                                     UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo,
                                     void* ioMainBuffer, void* ioSecondaryBuffer);
static OSStatus TableX_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                      UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize,
                                      const AudioServerPlugInIOCycleInfo* inIOCycleInfo);

static AudioServerPlugInDriverInterface gInterface = {
    NULL,
    TableX_QueryInterface,
    TableX_AddRef,
    TableX_Release,
    TableX_Initialize,
    TableX_CreateDevice,
    TableX_DestroyDevice,
    TableX_AddDeviceClient,
    TableX_RemoveDeviceClient,
    TableX_PerformDeviceConfigurationChange,
    TableX_AbortDeviceConfigurationChange,
    TableX_HasProperty,
    TableX_IsPropertySettable,
    TableX_GetPropertyDataSize,
    TableX_GetPropertyData,
    TableX_SetPropertyData,
    TableX_StartIO,
    TableX_StopIO,
    TableX_GetZeroTimeStamp,
    TableX_WillDoIOOperation,
    TableX_BeginIOOperation,
    TableX_DoIOOperation,
    TableX_EndIOOperation,
};
static AudioServerPlugInDriverInterface* gInterfacePtr = &gInterface;
static AudioServerPlugInDriverRef gDriverRef = &gInterfacePtr;

// ------------------------------------------------------------------- factory

// Named in Info.plist (CFPlugInFactories).
void* TableXAudio_Create(CFAllocatorRef inAllocator, CFUUIDRef inRequestedTypeUUID);

void* TableXAudio_Create(CFAllocatorRef inAllocator, CFUUIDRef inRequestedTypeUUID) {
    (void)inAllocator;
    if (CFEqual(inRequestedTypeUUID, kAudioServerPlugInTypeUUID)) {
        return gDriverRef;
    }
    return NULL;
}

// ------------------------------------------------------------------ IUnknown

static HRESULT TableX_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface) {
    if (inDriver != gDriverRef || outInterface == NULL) {
        return kAudioHardwareBadObjectError;
    }
    CFUUIDRef requested = CFUUIDCreateFromUUIDBytes(NULL, inUUID);
    if (requested == NULL) {
        return kAudioHardwareUnspecifiedError;
    }
    HRESULT result = E_NOINTERFACE;
    if (CFEqual(requested, IUnknownUUID) || CFEqual(requested, kAudioServerPlugInDriverInterfaceUUID)) {
        pthread_mutex_lock(&gStateMutex);
        gRefCount++;
        pthread_mutex_unlock(&gStateMutex);
        *outInterface = gDriverRef;
        result = S_OK;
    }
    CFRelease(requested);
    return result;
}

static ULONG TableX_AddRef(void* inDriver) {
    if (inDriver != gDriverRef) {
        return 0;
    }
    pthread_mutex_lock(&gStateMutex);
    if (gRefCount < UINT32_MAX) {
        gRefCount++;
    }
    ULONG count = gRefCount;
    pthread_mutex_unlock(&gStateMutex);
    return count;
}

static ULONG TableX_Release(void* inDriver) {
    if (inDriver != gDriverRef) {
        return 0;
    }
    pthread_mutex_lock(&gStateMutex);
    if (gRefCount > 0) {
        gRefCount--;
    }
    // The driver is a static object: nothing to free at zero.
    ULONG count = gRefCount;
    pthread_mutex_unlock(&gStateMutex);
    return count;
}

// ------------------------------------------------------------ basic operations

static OSStatus TableX_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost) {
    if (inDriver != gDriverRef) {
        return kAudioHardwareBadObjectError;
    }
    gHost = inHost;
    struct mach_timebase_info timebase;
    mach_timebase_info(&timebase);
    Float64 ticksPerSecond = 1000000000.0 * (Float64)timebase.denom / (Float64)timebase.numer;
    gHostTicksPerFrame = ticksPerSecond / kSampleRate;
    return 0;
}

static OSStatus TableX_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription,
                                    const AudioServerPlugInClientInfo* inClientInfo,
                                    AudioObjectID* outDeviceObjectID) {
    (void)inDriver;
    (void)inDescription;
    (void)inClientInfo;
    (void)outDeviceObjectID;
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus TableX_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID) {
    (void)inDriver;
    (void)inDeviceObjectID;
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus TableX_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                       const AudioServerPlugInClientInfo* inClientInfo) {
    (void)inClientInfo;
    if (inDriver != gDriverRef) {
        return kAudioHardwareBadObjectError;
    }
    return inDeviceObjectID == kObjectID_Device ? 0 : kAudioHardwareBadObjectError;
}

static OSStatus TableX_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                          const AudioServerPlugInClientInfo* inClientInfo) {
    (void)inClientInfo;
    if (inDriver != gDriverRef) {
        return kAudioHardwareBadObjectError;
    }
    return inDeviceObjectID == kObjectID_Device ? 0 : kAudioHardwareBadObjectError;
}

static OSStatus TableX_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver,
                                                        AudioObjectID inDeviceObjectID, UInt64 inChangeAction,
                                                        void* inChangeInfo) {
    (void)inDriver;
    (void)inDeviceObjectID;
    (void)inChangeAction;
    (void)inChangeInfo;
    return 0;
}

static OSStatus TableX_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver,
                                                      AudioObjectID inDeviceObjectID, UInt64 inChangeAction,
                                                      void* inChangeInfo) {
    (void)inDriver;
    (void)inDeviceObjectID;
    (void)inChangeAction;
    (void)inChangeInfo;
    return 0;
}

// ---------------------------------------------------------------- properties

static Boolean PlugInHasProperty(AudioObjectPropertySelector inSelector) {
    switch (inSelector) {
    case kAudioObjectPropertyBaseClass:
    case kAudioObjectPropertyClass:
    case kAudioObjectPropertyOwner:
    case kAudioObjectPropertyManufacturer:
    case kAudioObjectPropertyOwnedObjects:
    case kAudioPlugInPropertyDeviceList:
    case kAudioPlugInPropertyTranslateUIDToDevice:
    case kAudioPlugInPropertyResourceBundle:
        return true;
    default:
        return false;
    }
}

static Boolean DeviceHasProperty(AudioObjectPropertySelector inSelector) {
    switch (inSelector) {
    case kAudioObjectPropertyBaseClass:
    case kAudioObjectPropertyClass:
    case kAudioObjectPropertyOwner:
    case kAudioObjectPropertyName:
    case kAudioObjectPropertyManufacturer:
    case kAudioObjectPropertyOwnedObjects:
    case kAudioObjectPropertyControlList:
    case kAudioDevicePropertyDeviceUID:
    case kAudioDevicePropertyModelUID:
    case kAudioDevicePropertyTransportType:
    case kAudioDevicePropertyRelatedDevices:
    case kAudioDevicePropertyClockDomain:
    case kAudioDevicePropertyDeviceIsAlive:
    case kAudioDevicePropertyDeviceIsRunning:
    case kAudioDevicePropertyDeviceCanBeDefaultDevice:
    case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
    case kAudioDevicePropertyLatency:
    case kAudioDevicePropertyStreams:
    case kAudioDevicePropertySafetyOffset:
    case kAudioDevicePropertyNominalSampleRate:
    case kAudioDevicePropertyAvailableNominalSampleRates:
    case kAudioDevicePropertyIsHidden:
    case kAudioDevicePropertyZeroTimeStampPeriod:
    case kAudioDevicePropertyClockIsStable:
    case kAudioDevicePropertyPreferredChannelsForStereo:
    case kAudioDevicePropertyPreferredChannelLayout:
        return true;
    default:
        return false;
    }
}

static Boolean StreamHasProperty(AudioObjectPropertySelector inSelector) {
    switch (inSelector) {
    case kAudioObjectPropertyBaseClass:
    case kAudioObjectPropertyClass:
    case kAudioObjectPropertyOwner:
    case kAudioObjectPropertyOwnedObjects:
    case kAudioStreamPropertyIsActive:
    case kAudioStreamPropertyDirection:
    case kAudioStreamPropertyTerminalType:
    case kAudioStreamPropertyStartingChannel:
    case kAudioStreamPropertyLatency:
    case kAudioStreamPropertyVirtualFormat:
    case kAudioStreamPropertyPhysicalFormat:
    case kAudioStreamPropertyAvailableVirtualFormats:
    case kAudioStreamPropertyAvailablePhysicalFormats:
        return true;
    default:
        return false;
    }
}

static Boolean TableX_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                  pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress) {
    (void)inClientProcessID;
    if (inDriver != gDriverRef || inAddress == NULL) {
        return false;
    }
    switch (inObjectID) {
    case kObjectID_PlugIn:
        return PlugInHasProperty(inAddress->mSelector);
    case kObjectID_Device:
        return DeviceHasProperty(inAddress->mSelector);
    case kObjectID_StreamInput:
    case kObjectID_StreamOutput:
        return StreamHasProperty(inAddress->mSelector);
    default:
        return false;
    }
}

static OSStatus TableX_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                          pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                          Boolean* outIsSettable) {
    if (inDriver != gDriverRef) {
        return kAudioHardwareBadObjectError;
    }
    if (inAddress == NULL || outIsSettable == NULL) {
        return kAudioHardwareIllegalOperationError;
    }
    if (!TableX_HasProperty(inDriver, inObjectID, inClientProcessID, inAddress)) {
        return kAudioHardwareUnknownPropertyError;
    }
    // Only a stream's active flag can be changed; the format is fixed.
    *outIsSettable = IsStream(inObjectID) && inAddress->mSelector == kAudioStreamPropertyIsActive;
    return 0;
}

static OSStatus TableX_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                           pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                           UInt32 inQualifierDataSize, const void* inQualifierData,
                                           UInt32* outDataSize) {
    (void)inQualifierDataSize;
    (void)inQualifierData;
    if (inDriver != gDriverRef) {
        return kAudioHardwareBadObjectError;
    }
    if (inAddress == NULL || outDataSize == NULL) {
        return kAudioHardwareIllegalOperationError;
    }
    if (!TableX_HasProperty(inDriver, inObjectID, inClientProcessID, inAddress)) {
        return kAudioHardwareUnknownPropertyError;
    }
    AudioObjectPropertySelector sel = inAddress->mSelector;
    AudioObjectID ids[2];
    switch (sel) {
    case kAudioObjectPropertyBaseClass:
    case kAudioObjectPropertyClass:
        *outDataSize = sizeof(AudioClassID);
        return 0;
    case kAudioObjectPropertyOwner:
        *outDataSize = sizeof(AudioObjectID);
        return 0;
    case kAudioObjectPropertyName:
    case kAudioObjectPropertyManufacturer:
    case kAudioDevicePropertyDeviceUID:
    case kAudioDevicePropertyModelUID:
    case kAudioPlugInPropertyResourceBundle:
        *outDataSize = sizeof(CFStringRef);
        return 0;
    default:
        break;
    }
    if (inObjectID == kObjectID_PlugIn) {
        switch (sel) {
        case kAudioObjectPropertyOwnedObjects:
        case kAudioPlugInPropertyDeviceList:
        case kAudioPlugInPropertyTranslateUIDToDevice:
            *outDataSize = sizeof(AudioObjectID);
            return 0;
        default:
            return kAudioHardwareUnknownPropertyError;
        }
    }
    if (inObjectID == kObjectID_Device) {
        switch (sel) {
        case kAudioObjectPropertyOwnedObjects:
        case kAudioDevicePropertyStreams:
            *outDataSize = DeviceStreams(inAddress->mScope, ids) * (UInt32)sizeof(AudioObjectID);
            return 0;
        case kAudioObjectPropertyControlList:
            *outDataSize = 0;
            return 0;
        case kAudioDevicePropertyRelatedDevices:
            *outDataSize = sizeof(AudioObjectID);
            return 0;
        case kAudioDevicePropertyNominalSampleRate:
            *outDataSize = sizeof(Float64);
            return 0;
        case kAudioDevicePropertyAvailableNominalSampleRates:
            *outDataSize = sizeof(AudioValueRange);
            return 0;
        case kAudioDevicePropertyPreferredChannelsForStereo:
            *outDataSize = 2 * sizeof(UInt32);
            return 0;
        case kAudioDevicePropertyPreferredChannelLayout:
            *outDataSize = kChannelLayoutSize;
            return 0;
        default:
            *outDataSize = sizeof(UInt32);
            return 0;
        }
    }
    switch (sel) {
    case kAudioObjectPropertyOwnedObjects:
        *outDataSize = 0;
        return 0;
    case kAudioStreamPropertyVirtualFormat:
    case kAudioStreamPropertyPhysicalFormat:
        *outDataSize = sizeof(AudioStreamBasicDescription);
        return 0;
    case kAudioStreamPropertyAvailableVirtualFormats:
    case kAudioStreamPropertyAvailablePhysicalFormats:
        *outDataSize = sizeof(AudioStreamRangedDescription);
        return 0;
    default:
        *outDataSize = sizeof(UInt32);
        return 0;
    }
}

#define REQUIRE_SIZE(type)                                    \
    do {                                                      \
        if (inDataSize < sizeof(type)) {                      \
            return kAudioHardwareBadPropertySizeError;        \
        }                                                     \
    } while (0)

#define RETURN_VALUE(type, value)                             \
    do {                                                      \
        REQUIRE_SIZE(type);                                   \
        *((type*)outData) = (value);                          \
        *outDataSize = sizeof(type);                          \
        return 0;                                             \
    } while (0)

static OSStatus GetPlugInProperty(const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize,
                                  const void* inQualifierData, UInt32 inDataSize, UInt32* outDataSize,
                                  void* outData) {
    switch (inAddress->mSelector) {
    case kAudioObjectPropertyBaseClass:
        RETURN_VALUE(AudioClassID, kAudioObjectClassID);
    case kAudioObjectPropertyClass:
        RETURN_VALUE(AudioClassID, kAudioPlugInClassID);
    case kAudioObjectPropertyOwner:
        RETURN_VALUE(AudioObjectID, kAudioObjectUnknown);
    case kAudioObjectPropertyManufacturer:
        RETURN_VALUE(CFStringRef, CFSTR(kManufacturer));
    case kAudioObjectPropertyOwnedObjects:
    case kAudioPlugInPropertyDeviceList:
        // Variable-size list: a short buffer gets what fits.
        if (inDataSize < sizeof(AudioObjectID)) {
            *outDataSize = 0;
            return 0;
        }
        RETURN_VALUE(AudioObjectID, kObjectID_Device);
    case kAudioPlugInPropertyTranslateUIDToDevice: {
        if (inQualifierDataSize != sizeof(CFStringRef) || inQualifierData == NULL) {
            return kAudioHardwareBadPropertySizeError;
        }
        CFStringRef uid = *(const CFStringRef*)inQualifierData;
        AudioObjectID device = kAudioObjectUnknown;
        if (uid != NULL && CFStringCompare(uid, CFSTR(kDeviceUID), 0) == kCFCompareEqualTo) {
            device = kObjectID_Device;
        }
        RETURN_VALUE(AudioObjectID, device);
    }
    case kAudioPlugInPropertyResourceBundle:
        RETURN_VALUE(CFStringRef, CFSTR(""));
    default:
        return kAudioHardwareUnknownPropertyError;
    }
}

static OSStatus GetDeviceProperty(const AudioObjectPropertyAddress* inAddress, UInt32 inDataSize,
                                  UInt32* outDataSize, void* outData) {
    AudioObjectPropertyScope scope = inAddress->mScope;
    switch (inAddress->mSelector) {
    case kAudioObjectPropertyBaseClass:
        RETURN_VALUE(AudioClassID, kAudioObjectClassID);
    case kAudioObjectPropertyClass:
        RETURN_VALUE(AudioClassID, kAudioDeviceClassID);
    case kAudioObjectPropertyOwner:
        RETURN_VALUE(AudioObjectID, kObjectID_PlugIn);
    case kAudioObjectPropertyName:
        RETURN_VALUE(CFStringRef, CFSTR(kDeviceName));
    case kAudioObjectPropertyManufacturer:
        RETURN_VALUE(CFStringRef, CFSTR(kManufacturer));
    case kAudioDevicePropertyDeviceUID:
        RETURN_VALUE(CFStringRef, CFSTR(kDeviceUID));
    case kAudioDevicePropertyModelUID:
        RETURN_VALUE(CFStringRef, CFSTR(kDeviceModelUID));
    case kAudioObjectPropertyOwnedObjects:
    case kAudioDevicePropertyStreams: {
        AudioObjectID ids[2];
        UInt32 n = DeviceStreams(scope, ids);
        UInt32 fit = inDataSize / (UInt32)sizeof(AudioObjectID);
        if (fit < n) {
            n = fit;
        }
        memcpy(outData, ids, n * sizeof(AudioObjectID));
        *outDataSize = n * (UInt32)sizeof(AudioObjectID);
        return 0;
    }
    case kAudioObjectPropertyControlList:
        *outDataSize = 0;
        return 0;
    case kAudioDevicePropertyTransportType:
        RETURN_VALUE(UInt32, kAudioDeviceTransportTypeVirtual);
    case kAudioDevicePropertyRelatedDevices:
        if (inDataSize < sizeof(AudioObjectID)) {
            *outDataSize = 0;
            return 0;
        }
        RETURN_VALUE(AudioObjectID, kObjectID_Device);
    case kAudioDevicePropertyClockDomain:
        RETURN_VALUE(UInt32, 0);
    case kAudioDevicePropertyDeviceIsAlive:
        RETURN_VALUE(UInt32, 1);
    case kAudioDevicePropertyDeviceIsRunning: {
        pthread_mutex_lock(&gStateMutex);
        UInt32 running = gIOCount > 0;
        pthread_mutex_unlock(&gStateMutex);
        RETURN_VALUE(UInt32, running);
    }
    case kAudioDevicePropertyDeviceCanBeDefaultDevice:
    case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
        // A microphone, never the speakers: only the input side may be a default.
        RETURN_VALUE(UInt32, scope == kAudioObjectPropertyScopeInput ? 1 : 0);
    case kAudioDevicePropertyLatency:
    case kAudioDevicePropertySafetyOffset:
        RETURN_VALUE(UInt32, 0);
    case kAudioDevicePropertyNominalSampleRate:
        RETURN_VALUE(Float64, kSampleRate);
    case kAudioDevicePropertyAvailableNominalSampleRates: {
        if (inDataSize < sizeof(AudioValueRange)) {
            *outDataSize = 0;
            return 0;
        }
        AudioValueRange range = {kSampleRate, kSampleRate};
        RETURN_VALUE(AudioValueRange, range);
    }
    case kAudioDevicePropertyIsHidden:
        RETURN_VALUE(UInt32, 0);
    case kAudioDevicePropertyZeroTimeStampPeriod:
        RETURN_VALUE(UInt32, kRingFrames);
    case kAudioDevicePropertyClockIsStable:
        RETURN_VALUE(UInt32, 1);
    case kAudioDevicePropertyPreferredChannelsForStereo: {
        if (inDataSize < 2 * sizeof(UInt32)) {
            return kAudioHardwareBadPropertySizeError;
        }
        UInt32* channels = (UInt32*)outData;
        channels[0] = 1;
        channels[1] = 2;
        *outDataSize = 2 * sizeof(UInt32);
        return 0;
    }
    case kAudioDevicePropertyPreferredChannelLayout: {
        if (inDataSize < kChannelLayoutSize) {
            return kAudioHardwareBadPropertySizeError;
        }
        AudioChannelLayout* layout = (AudioChannelLayout*)outData;
        memset(layout, 0, kChannelLayoutSize);
        layout->mChannelLayoutTag = kAudioChannelLayoutTag_UseChannelDescriptions;
        layout->mNumberChannelDescriptions = kChannels;
        layout->mChannelDescriptions[0].mChannelLabel = kAudioChannelLabel_Left;
        layout->mChannelDescriptions[1].mChannelLabel = kAudioChannelLabel_Right;
        *outDataSize = kChannelLayoutSize;
        return 0;
    }
    default:
        return kAudioHardwareUnknownPropertyError;
    }
}

static OSStatus GetStreamProperty(AudioObjectID inObjectID, const AudioObjectPropertyAddress* inAddress,
                                  UInt32 inDataSize, UInt32* outDataSize, void* outData) {
    Boolean input = inObjectID == kObjectID_StreamInput;
    switch (inAddress->mSelector) {
    case kAudioObjectPropertyBaseClass:
        RETURN_VALUE(AudioClassID, kAudioObjectClassID);
    case kAudioObjectPropertyClass:
        RETURN_VALUE(AudioClassID, kAudioStreamClassID);
    case kAudioObjectPropertyOwner:
        RETURN_VALUE(AudioObjectID, kObjectID_Device);
    case kAudioObjectPropertyOwnedObjects:
        *outDataSize = 0;
        return 0;
    case kAudioStreamPropertyIsActive: {
        pthread_mutex_lock(&gStateMutex);
        UInt32 active = input ? gInputActive : gOutputActive;
        pthread_mutex_unlock(&gStateMutex);
        RETURN_VALUE(UInt32, active);
    }
    case kAudioStreamPropertyDirection:
        RETURN_VALUE(UInt32, input ? 1 : 0);
    case kAudioStreamPropertyTerminalType:
        RETURN_VALUE(UInt32, input ? kAudioStreamTerminalTypeMicrophone : kAudioStreamTerminalTypeLine);
    case kAudioStreamPropertyStartingChannel:
        RETURN_VALUE(UInt32, 1);
    case kAudioStreamPropertyLatency:
        RETURN_VALUE(UInt32, 0);
    case kAudioStreamPropertyVirtualFormat:
    case kAudioStreamPropertyPhysicalFormat:
        RETURN_VALUE(AudioStreamBasicDescription, StreamFormat());
    case kAudioStreamPropertyAvailableVirtualFormats:
    case kAudioStreamPropertyAvailablePhysicalFormats: {
        if (inDataSize < sizeof(AudioStreamRangedDescription)) {
            *outDataSize = 0;
            return 0;
        }
        AudioStreamRangedDescription d;
        d.mFormat = StreamFormat();
        d.mSampleRateRange.mMinimum = kSampleRate;
        d.mSampleRateRange.mMaximum = kSampleRate;
        RETURN_VALUE(AudioStreamRangedDescription, d);
    }
    default:
        return kAudioHardwareUnknownPropertyError;
    }
}

static OSStatus TableX_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                       pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                       UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize,
                                       UInt32* outDataSize, void* outData) {
    (void)inClientProcessID;
    if (inDriver != gDriverRef) {
        return kAudioHardwareBadObjectError;
    }
    if (inAddress == NULL || outDataSize == NULL || outData == NULL) {
        return kAudioHardwareIllegalOperationError;
    }
    switch (inObjectID) {
    case kObjectID_PlugIn:
        return GetPlugInProperty(inAddress, inQualifierDataSize, inQualifierData, inDataSize, outDataSize, outData);
    case kObjectID_Device:
        return GetDeviceProperty(inAddress, inDataSize, outDataSize, outData);
    case kObjectID_StreamInput:
    case kObjectID_StreamOutput:
        return GetStreamProperty(inObjectID, inAddress, inDataSize, outDataSize, outData);
    default:
        return kAudioHardwareBadObjectError;
    }
}

static OSStatus TableX_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                       pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress,
                                       UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize,
                                       const void* inData) {
    (void)inClientProcessID;
    (void)inQualifierDataSize;
    (void)inQualifierData;
    if (inDriver != gDriverRef) {
        return kAudioHardwareBadObjectError;
    }
    if (inAddress == NULL || inData == NULL) {
        return kAudioHardwareIllegalOperationError;
    }
    if (!IsStream(inObjectID) || inAddress->mSelector != kAudioStreamPropertyIsActive) {
        return kAudioHardwareUnsupportedOperationError;
    }
    if (inDataSize != sizeof(UInt32)) {
        return kAudioHardwareBadPropertySizeError;
    }
    Boolean active = *(const UInt32*)inData != 0;
    Boolean changed;
    pthread_mutex_lock(&gStateMutex);
    Boolean* flag = inObjectID == kObjectID_StreamInput ? &gInputActive : &gOutputActive;
    changed = *flag != active;
    *flag = active;
    pthread_mutex_unlock(&gStateMutex);
    if (changed && gHost != NULL) {
        AudioObjectPropertyAddress changedAddress = {kAudioStreamPropertyIsActive, kAudioObjectPropertyScopeGlobal,
                                                     kAudioObjectPropertyElementMain};
        gHost->PropertiesChanged(gHost, inObjectID, 1, &changedAddress);
    }
    return 0;
}

// ------------------------------------------------------------------------ IO

static OSStatus TableX_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                               UInt32 inClientID) {
    (void)inClientID;
    if (inDriver != gDriverRef || inDeviceObjectID != kObjectID_Device) {
        return kAudioHardwareBadObjectError;
    }
    OSStatus result = 0;
    pthread_mutex_lock(&gStateMutex);
    if (gIOCount == UINT32_MAX) {
        result = kAudioHardwareIllegalOperationError;
    } else if (gIOCount++ == 0) {
        // First client: the clock starts now and the ring starts silent.
        pthread_mutex_lock(&gIOMutex);
        gNumberTimeStamps = 0;
        gAnchorHostTime = mach_absolute_time();
        RingReset();
        pthread_mutex_unlock(&gIOMutex);
    }
    pthread_mutex_unlock(&gStateMutex);
    return result;
}

static OSStatus TableX_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                              UInt32 inClientID) {
    (void)inClientID;
    if (inDriver != gDriverRef || inDeviceObjectID != kObjectID_Device) {
        return kAudioHardwareBadObjectError;
    }
    OSStatus result = 0;
    pthread_mutex_lock(&gStateMutex);
    if (gIOCount == 0) {
        result = kAudioHardwareIllegalOperationError;
    } else if (--gIOCount == 0) {
        // Nothing left running: no audio may survive to the next session.
        pthread_mutex_lock(&gIOMutex);
        RingReset();
        pthread_mutex_unlock(&gIOMutex);
    }
    pthread_mutex_unlock(&gStateMutex);
    return result;
}

static OSStatus TableX_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                        UInt32 inClientID, Float64* outSampleTime, UInt64* outHostTime,
                                        UInt64* outSeed) {
    (void)inClientID;
    if (inDriver != gDriverRef || inDeviceObjectID != kObjectID_Device) {
        return kAudioHardwareBadObjectError;
    }
    pthread_mutex_lock(&gIOMutex);
    // One zero time stamp per kRingFrames frames of host time since IO began.
    UInt64 now = mach_absolute_time();
    Float64 ticksPerPeriod = gHostTicksPerFrame * (Float64)kRingFrames;
    UInt64 next = gAnchorHostTime + (UInt64)((Float64)(gNumberTimeStamps + 1) * ticksPerPeriod);
    if (next <= now) {
        gNumberTimeStamps++;
    }
    *outSampleTime = (Float64)(gNumberTimeStamps * kRingFrames);
    *outHostTime = gAnchorHostTime + (UInt64)((Float64)gNumberTimeStamps * ticksPerPeriod);
    *outSeed = 1;
    pthread_mutex_unlock(&gIOMutex);
    return 0;
}

static OSStatus TableX_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                         UInt32 inClientID, UInt32 inOperationID, Boolean* outWillDo,
                                         Boolean* outWillDoInPlace) {
    (void)inClientID;
    if (inDriver != gDriverRef || inDeviceObjectID != kObjectID_Device) {
        return kAudioHardwareBadObjectError;
    }
    Boolean willDo = inOperationID == kAudioServerPlugInIOOperationReadInput ||
                     inOperationID == kAudioServerPlugInIOOperationWriteMix;
    if (outWillDo != NULL) {
        *outWillDo = willDo;
    }
    if (outWillDoInPlace != NULL) {
        *outWillDoInPlace = true;
    }
    return 0;
}

static OSStatus TableX_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                        UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize,
                                        const AudioServerPlugInIOCycleInfo* inIOCycleInfo) {
    (void)inClientID;
    (void)inOperationID;
    (void)inIOBufferFrameSize;
    (void)inIOCycleInfo;
    if (inDriver != gDriverRef || inDeviceObjectID != kObjectID_Device) {
        return kAudioHardwareBadObjectError;
    }
    return 0;
}

static OSStatus TableX_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                     AudioObjectID inStreamObjectID, UInt32 inClientID, UInt32 inOperationID,
                                     UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo,
                                     void* ioMainBuffer, void* ioSecondaryBuffer) {
    (void)inClientID;
    (void)ioSecondaryBuffer;
    if (inDriver != gDriverRef || inDeviceObjectID != kObjectID_Device || !IsStream(inStreamObjectID)) {
        return kAudioHardwareBadObjectError;
    }
    if (ioMainBuffer == NULL || inIOCycleInfo == NULL) {
        return 0;
    }
    // The input reads at the input time, behind the output time where the
    // output wrote: what comes back is what was played one IO cycle ago.
    if (inOperationID == kAudioServerPlugInIOOperationWriteMix && inStreamObjectID == kObjectID_StreamOutput) {
        SInt64 start = (SInt64)inIOCycleInfo->mOutputTime.mSampleTime;
        pthread_mutex_lock(&gIOMutex);
        RingWrite(start, inIOBufferFrameSize, (const Float32*)ioMainBuffer);
        pthread_mutex_unlock(&gIOMutex);
    } else if (inOperationID == kAudioServerPlugInIOOperationReadInput &&
               inStreamObjectID == kObjectID_StreamInput) {
        SInt64 start = (SInt64)inIOCycleInfo->mInputTime.mSampleTime;
        pthread_mutex_lock(&gIOMutex);
        RingRead(start, inIOBufferFrameSize, (Float32*)ioMainBuffer);
        pthread_mutex_unlock(&gIOMutex);
    }
    return 0;
}

static OSStatus TableX_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                      UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize,
                                      const AudioServerPlugInIOCycleInfo* inIOCycleInfo) {
    (void)inClientID;
    (void)inOperationID;
    (void)inIOBufferFrameSize;
    (void)inIOCycleInfo;
    if (inDriver != gDriverRef || inDeviceObjectID != kObjectID_Device) {
        return kAudioHardwareBadObjectError;
    }
    return 0;
}
