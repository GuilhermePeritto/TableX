// Tests of TableXAudio.c without installing it: drives the plug-in through
// its driver interface as coreaudiod would.
//
//   clang -Wall -Wextra -framework CoreAudio -framework CoreFoundation \
//       -o test_driver mac-driver/test_driver.c && ./test_driver

#include "TableXAudio.c"

#include <stdio.h>
#include <stdlib.h>

static int gFailures = 0;

#define CHECK(cond)                                                    \
    do {                                                               \
        if (!(cond)) {                                                 \
            fprintf(stderr, "%s:%d: falhou: %s\n", __FILE__, __LINE__, #cond); \
            gFailures++;                                               \
        }                                                              \
    } while (0)

static OSStatus HostPropertiesChanged(AudioServerPlugInHostRef inHost, AudioObjectID inObjectID,
                                      UInt32 inNumberAddresses, const AudioObjectPropertyAddress* inAddresses) {
    (void)inHost;
    (void)inObjectID;
    (void)inNumberAddresses;
    (void)inAddresses;
    return 0;
}

static AudioServerPlugInHostInterface gTestHost = {HostPropertiesChanged, NULL, NULL, NULL, NULL};

static UInt32 GetU32(AudioObjectID inObject, AudioObjectPropertySelector inSelector, AudioObjectPropertyScope inScope) {
    AudioObjectPropertyAddress a = {inSelector, inScope, kAudioObjectPropertyElementMain};
    UInt32 value = 0xFFFFFFFF, size = 0;
    OSStatus err = (*gDriverRef)->GetPropertyData(gDriverRef, inObject, 0, &a, 0, NULL, sizeof(value), &size, &value);
    CHECK(err == 0);
    return value;
}

static Boolean SameString(AudioObjectID inObject, AudioObjectPropertySelector inSelector, const char* inExpected) {
    AudioObjectPropertyAddress a = {inSelector, kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    CFStringRef value = NULL;
    UInt32 size = 0;
    OSStatus err = (*gDriverRef)->GetPropertyData(gDriverRef, inObject, 0, &a, 0, NULL, sizeof(value), &size, &value);
    if (err != 0 || value == NULL) {
        return false;
    }
    CFStringRef expected = CFStringCreateWithCString(NULL, inExpected, kCFStringEncodingUTF8);
    Boolean same = CFStringCompare(value, expected, 0) == kCFCompareEqualTo;
    CFRelease(expected);
    return same;
}

static float Peak(const Float32* inData, UInt32 inFrames) {
    float peak = 0.0f;
    for (UInt32 i = 0; i < inFrames * kChannels; i++) {
        float v = inData[i] < 0 ? -inData[i] : inData[i];
        if (v > peak) {
            peak = v;
        }
    }
    return peak;
}

static void Fill(Float32* outData, UInt32 inFrames, float inValue) {
    for (UInt32 i = 0; i < inFrames * kChannels; i++) {
        outData[i] = inValue;
    }
}

static void IO(UInt32 inOperation, AudioObjectID inStream, Float64 inSampleTime, UInt32 inFrames, Float32* ioData) {
    AudioServerPlugInIOCycleInfo cycle;
    memset(&cycle, 0, sizeof(cycle));
    cycle.mInputTime.mSampleTime = inSampleTime;
    cycle.mOutputTime.mSampleTime = inSampleTime;
    OSStatus err = (*gDriverRef)->DoIOOperation(gDriverRef, kObjectID_Device, inStream, 0, inOperation, inFrames,
                                                &cycle, ioData, NULL);
    CHECK(err == 0);
}

static void Write(Float64 inSampleTime, UInt32 inFrames, float inValue) {
    Float32 buf[512 * kChannels];
    Fill(buf, inFrames, inValue);
    IO(kAudioServerPlugInIOOperationWriteMix, kObjectID_StreamOutput, inSampleTime, inFrames, buf);
}

static float ReadPeak(Float64 inSampleTime, UInt32 inFrames) {
    Float32 buf[512 * kChannels];
    Fill(buf, inFrames, 9.0f);
    IO(kAudioServerPlugInIOOperationReadInput, kObjectID_StreamInput, inSampleTime, inFrames, buf);
    return Peak(buf, inFrames);
}

int main(void) {
    void* created = TableXAudio_Create(NULL, kAudioServerPlugInTypeUUID);
    CHECK(created == gDriverRef);
    CHECK((*gDriverRef)->Initialize(gDriverRef, &gTestHost) == 0);

    // Identity.
    CHECK(SameString(kObjectID_Device, kAudioObjectPropertyName, "TableX"));
    CHECK(SameString(kObjectID_Device, kAudioObjectPropertyManufacturer, "TableX"));
    CHECK(SameString(kObjectID_Device, kAudioDevicePropertyDeviceUID, "app.tablex.audio.device"));

    // A microphone, never the speakers.
    CHECK(GetU32(kObjectID_Device, kAudioDevicePropertyDeviceCanBeDefaultDevice, kAudioObjectPropertyScopeOutput) == 0);
    CHECK(GetU32(kObjectID_Device, kAudioDevicePropertyDeviceCanBeDefaultSystemDevice,
                 kAudioObjectPropertyScopeOutput) == 0);
    CHECK(GetU32(kObjectID_Device, kAudioDevicePropertyDeviceCanBeDefaultDevice, kAudioObjectPropertyScopeInput) == 1);

    // One stream per direction.
    AudioObjectPropertyAddress streams = {kAudioDevicePropertyStreams, kAudioObjectPropertyScopeInput,
                                          kAudioObjectPropertyElementMain};
    UInt32 size = 0;
    CHECK((*gDriverRef)->GetPropertyDataSize(gDriverRef, kObjectID_Device, 0, &streams, 0, NULL, &size) == 0);
    CHECK(size == sizeof(AudioObjectID));
    CHECK(GetU32(kObjectID_StreamInput, kAudioStreamPropertyDirection, kAudioObjectPropertyScopeGlobal) == 1);
    CHECK(GetU32(kObjectID_StreamOutput, kAudioStreamPropertyDirection, kAudioObjectPropertyScopeGlobal) == 0);

    // Format: 48 kHz, 2 channels, float32.
    AudioObjectPropertyAddress fmt = {kAudioStreamPropertyVirtualFormat, kAudioObjectPropertyScopeGlobal,
                                      kAudioObjectPropertyElementMain};
    AudioStreamBasicDescription asbd;
    CHECK((*gDriverRef)->GetPropertyData(gDriverRef, kObjectID_StreamInput, 0, &fmt, 0, NULL, sizeof(asbd), &size,
                                         &asbd) == 0);
    CHECK(asbd.mSampleRate == 48000.0 && asbd.mChannelsPerFrame == 2 && asbd.mBitsPerChannel == 32);
    CHECK((asbd.mFormatFlags & kAudioFormatFlagIsFloat) != 0);

    // Translate UID → device.
    AudioObjectPropertyAddress translate = {kAudioPlugInPropertyTranslateUIDToDevice,
                                            kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyElementMain};
    CFStringRef uid = CFSTR("app.tablex.audio.device");
    AudioObjectID device = 0;
    CHECK((*gDriverRef)->GetPropertyData(gDriverRef, kObjectID_PlugIn, 0, &translate, sizeof(uid), &uid,
                                         sizeof(device), &size, &device) == 0);
    CHECK(device == kObjectID_Device);

    // Loopback.
    CHECK((*gDriverRef)->StartIO(gDriverRef, kObjectID_Device, 1) == 0);
    CHECK(GetU32(kObjectID_Device, kAudioDevicePropertyDeviceIsRunning, kAudioObjectPropertyScopeGlobal) == 1);
    CHECK(ReadPeak(0, 512) == 0.0f);         // Nothing written yet: silence.
    Write(1024, 512, 0.5f);
    CHECK(ReadPeak(1024, 512) == 0.5f);      // What was played comes back.
    CHECK(ReadPeak(1536, 512) == 0.0f);      // Past what was written: silence.

    // The writer pauses for more than a lap and comes back: the gap is
    // silence, not what the ring held a lap ago.
    Write(1024 + kRingFrames + 2048, 512, 0.25f);
    CHECK(ReadPeak(1024 + kRingFrames, 512) == 0.0f);
    CHECK(ReadPeak(1024 + kRingFrames + 2048, 512) == 0.25f);

    // Long after the last write, a reader one lap later hears nothing.
    CHECK(ReadPeak(1024 + 2 * kRingFrames + 2048, 512) == 0.0f);

    // Stopping IO clears everything (Review Focus 4: no audio from the
    // previous session).
    Write(40000, 512, 0.75f);
    CHECK((*gDriverRef)->StopIO(gDriverRef, kObjectID_Device, 1) == 0);
    CHECK(GetU32(kObjectID_Device, kAudioDevicePropertyDeviceIsRunning, kAudioObjectPropertyScopeGlobal) == 0);
    CHECK((*gDriverRef)->StartIO(gDriverRef, kObjectID_Device, 2) == 0);
    CHECK(ReadPeak(40000, 512) == 0.0f);
    for (Float64 t = 0; t < 2 * kRingFrames; t += 512) {
        CHECK(ReadPeak(t, 512) == 0.0f);
    }

    // The clock moves forward by one period at a time.
    Float64 sampleTime = -1;
    UInt64 hostTime = 0, seed = 0;
    CHECK((*gDriverRef)->GetZeroTimeStamp(gDriverRef, kObjectID_Device, 2, &sampleTime, &hostTime, &seed) == 0);
    CHECK(sampleTime == 0 && seed == 1);
    CHECK((*gDriverRef)->StopIO(gDriverRef, kObjectID_Device, 2) == 0);

    if (gFailures > 0) {
        fprintf(stderr, "%d verificações falharam\n", gFailures);
        return EXIT_FAILURE;
    }
    printf("TableXAudio: todos os testes passaram\n");
    return EXIT_SUCCESS;
}
