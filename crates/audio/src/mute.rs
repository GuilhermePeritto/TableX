//! Silences this Mac's speakers while a Windows PC controls it (the person
//! listens on the PC's headset) and puts them back afterwards. What was there
//! before is written to a file first, so a crash mid-session is undone the
//! next time the app opens ([`restore_pending`]).
//!
//! Windows: nothing to do (the stubs succeed without touching anything).

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::AudioError;

/// The output device's state before the session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub device_uid: String,
    pub muted: bool,
    pub volume: f32,
}

/// The few output-device operations the mute logic needs (CoreAudio on the
/// Mac, a fake in tests).
pub trait OutputControl {
    /// UID of the default output device.
    fn default_output(&self) -> Result<String, AudioError>;
    /// Whether a device with this UID is present now.
    fn exists(&self, uid: &str) -> bool;
    /// (muted, volume 0..=1) of the device.
    fn read(&self, uid: &str) -> Result<(bool, f32), AudioError>;
    fn set_muted(&self, uid: &str, muted: bool) -> Result<(), AudioError>;
    fn set_volume(&self, uid: &str, volume: f32) -> Result<(), AudioError>;
}

/// Saves the default output's state to `state_file` (JSON) and mutes it.
#[cfg(target_os = "macos")]
pub fn begin(state_file: &Path) -> Result<(), AudioError> {
    begin_with(&coreaudio::CoreAudio, state_file)
}

/// Puts the saved state back and deletes `state_file` (nothing to do when
/// it does not exist).
#[cfg(target_os = "macos")]
pub fn end(state_file: &Path) -> Result<(), AudioError> {
    end_with(&coreaudio::CoreAudio, state_file)
}

/// At app start: a `state_file` still there means the app stopped during a
/// session; restore it. Never fails (problems are logged).
#[cfg(target_os = "macos")]
pub fn restore_pending(state_file: &Path) {
    restore_pending_with(&coreaudio::CoreAudio, state_file)
}

#[cfg(not(target_os = "macos"))]
pub fn begin(_state_file: &Path) -> Result<(), AudioError> {
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn end(_state_file: &Path) -> Result<(), AudioError> {
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn restore_pending(_state_file: &Path) {}

fn io(e: std::io::Error) -> AudioError {
    AudioError::Os(e.to_string())
}

fn load(state_file: &Path) -> Result<Option<Saved>, AudioError> {
    match std::fs::read(state_file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| AudioError::Os(format!("{}: {e}", state_file.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io(e)),
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn begin_with(ctl: &dyn OutputControl, state_file: &Path) -> Result<(), AudioError> {
    // Left over from a session that never ended: put that state back first,
    // so the file never records an already-muted device.
    if state_file.exists() {
        restore_pending_with(ctl, state_file);
    }
    let uid = ctl.default_output()?;
    let (muted, volume) = ctl.read(&uid)?;
    let saved = Saved {
        device_uid: uid.clone(),
        muted,
        volume,
    };
    if let Some(dir) = state_file.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let json = serde_json::to_vec(&saved).map_err(|e| AudioError::Os(e.to_string()))?;
    std::fs::write(state_file, json).map_err(io)?;
    // Devices without a mute control (some USB/HDMI outputs) get volume 0.
    let silenced = ctl
        .set_muted(&uid, true)
        .or_else(|_| ctl.set_volume(&uid, 0.0));
    if let Err(e) = silenced {
        let _ = std::fs::remove_file(state_file);
        return Err(e);
    }
    tracing::info!("mute: {uid} silenced (was muted={muted}, volume={volume:.2})");
    Ok(())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn end_with(ctl: &dyn OutputControl, state_file: &Path) -> Result<(), AudioError> {
    let Some(saved) = load(state_file)? else {
        return Ok(());
    };
    if !ctl.exists(&saved.device_uid) {
        tracing::warn!("mute: {} is gone; nothing to restore", saved.device_uid);
        let _ = std::fs::remove_file(state_file);
        return Ok(());
    }
    // Either control may be missing on a device: restored if one works.
    let volume = ctl.set_volume(&saved.device_uid, saved.volume);
    let muted = ctl.set_muted(&saved.device_uid, saved.muted);
    if let (Err(e), Err(_)) = (volume, muted) {
        // The file stays: the next start tries again.
        return Err(e);
    }
    std::fs::remove_file(state_file).map_err(io)?;
    tracing::info!(
        "mute: {} restored (muted={}, volume={:.2})",
        saved.device_uid,
        saved.muted,
        saved.volume
    );
    Ok(())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn restore_pending_with(ctl: &dyn OutputControl, state_file: &Path) {
    if !state_file.exists() {
        return;
    }
    tracing::info!("mute: the last session did not end cleanly; restoring the sound");
    if let Err(e) = end_with(ctl, state_file) {
        // Unreadable file or a device that refuses: give up rather than retry
        // at every start.
        tracing::warn!("mute: could not restore the sound: {e}");
        let _ = std::fs::remove_file(state_file);
    }
}

/// CoreAudio: `kAudioDevicePropertyMute` and `kAudioDevicePropertyVolumeScalar`
/// on the output scope, devices found by their UID.
#[cfg(target_os = "macos")]
mod coreaudio {
    use std::ffi::c_void;
    use std::mem::MaybeUninit;
    use std::ptr::NonNull;

    use objc2_core_audio::{
        AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectHasProperty,
        AudioObjectID, AudioObjectPropertyAddress, AudioObjectSetPropertyData,
        kAudioDevicePropertyDeviceUID, kAudioDevicePropertyMute, kAudioDevicePropertyVolumeScalar,
        kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
        kAudioObjectPropertyElementMain, kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyScopeOutput, kAudioObjectSystemObject,
    };
    use objc2_core_foundation::{CFRetained, CFString};

    use super::OutputControl;
    use crate::AudioError;

    const SYSTEM: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

    pub struct CoreAudio;

    fn global(selector: u32) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: kAudioObjectPropertyScopeGlobal,
            mElement: kAudioObjectPropertyElementMain,
        }
    }

    fn output(selector: u32, element: u32) -> AudioObjectPropertyAddress {
        AudioObjectPropertyAddress {
            mSelector: selector,
            mScope: kAudioObjectPropertyScopeOutput,
            mElement: element,
        }
    }

    fn failed(what: &str, status: i32) -> AudioError {
        AudioError::Os(format!("CoreAudio {what}: OSStatus {status}"))
    }

    fn has(object: AudioObjectID, address: &AudioObjectPropertyAddress) -> bool {
        unsafe { AudioObjectHasProperty(object, NonNull::from(address)) }
    }

    /// A fixed-size property value (`T` must be plain data).
    fn get<T: Copy>(
        object: AudioObjectID,
        address: &AudioObjectPropertyAddress,
    ) -> Result<T, AudioError> {
        let mut value = MaybeUninit::<T>::zeroed();
        let mut size = size_of::<T>() as u32;
        let status = unsafe {
            AudioObjectGetPropertyData(
                object,
                NonNull::from(address),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::from(&mut value).cast::<c_void>(),
            )
        };
        if status != 0 {
            return Err(failed("get", status));
        }
        Ok(unsafe { value.assume_init() })
    }

    fn set<T: Copy>(
        object: AudioObjectID,
        address: &AudioObjectPropertyAddress,
        value: T,
    ) -> Result<(), AudioError> {
        let status = unsafe {
            AudioObjectSetPropertyData(
                object,
                NonNull::from(address),
                0,
                std::ptr::null(),
                size_of::<T>() as u32,
                NonNull::from(&value).cast::<c_void>(),
            )
        };
        if status != 0 {
            return Err(failed("set", status));
        }
        Ok(())
    }

    fn devices() -> Vec<AudioObjectID> {
        let address = global(kAudioHardwarePropertyDevices);
        let mut size = 0u32;
        let status = unsafe {
            AudioObjectGetPropertyDataSize(
                SYSTEM,
                NonNull::from(&address),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
            )
        };
        if status != 0 || size == 0 {
            return Vec::new();
        }
        let mut ids = vec![0 as AudioObjectID; size as usize / size_of::<AudioObjectID>()];
        let status = unsafe {
            AudioObjectGetPropertyData(
                SYSTEM,
                NonNull::from(&address),
                0,
                std::ptr::null(),
                NonNull::from(&mut size),
                NonNull::new(ids.as_mut_ptr().cast::<c_void>()).expect("vec pointer"),
            )
        };
        if status != 0 {
            return Vec::new();
        }
        ids.truncate(size as usize / size_of::<AudioObjectID>());
        ids
    }

    fn uid_of(device: AudioObjectID) -> Option<String> {
        // The UID comes back retained (+1): released when dropped.
        let raw: *const CFString = get(device, &global(kAudioDevicePropertyDeviceUID)).ok()?;
        let uid = unsafe { CFRetained::from_raw(NonNull::new(raw.cast_mut())?) };
        Some(uid.to_string())
    }

    fn find(uid: &str) -> Result<AudioObjectID, AudioError> {
        devices()
            .into_iter()
            .find(|&d| uid_of(d).as_deref() == Some(uid))
            .ok_or(AudioError::NoDevice)
    }

    /// Where the device's volume lives: the main element, or each of the
    /// first two channels.
    fn volume_elements(device: AudioObjectID) -> Vec<u32> {
        let main = kAudioObjectPropertyElementMain;
        if has(device, &output(kAudioDevicePropertyVolumeScalar, main)) {
            return vec![main];
        }
        [1, 2]
            .into_iter()
            .filter(|&e| has(device, &output(kAudioDevicePropertyVolumeScalar, e)))
            .collect()
    }

    impl OutputControl for CoreAudio {
        fn default_output(&self) -> Result<String, AudioError> {
            let device: AudioObjectID =
                get(SYSTEM, &global(kAudioHardwarePropertyDefaultOutputDevice))?;
            if device == 0 {
                return Err(AudioError::NoDevice);
            }
            uid_of(device).ok_or(AudioError::NoDevice)
        }

        fn exists(&self, uid: &str) -> bool {
            find(uid).is_ok()
        }

        fn read(&self, uid: &str) -> Result<(bool, f32), AudioError> {
            let device = find(uid)?;
            let mute = output(kAudioDevicePropertyMute, kAudioObjectPropertyElementMain);
            let muted = has(device, &mute) && get::<u32>(device, &mute)? != 0;
            let volume = match volume_elements(device).first() {
                Some(&e) => get::<f32>(device, &output(kAudioDevicePropertyVolumeScalar, e))?,
                None => 1.0,
            };
            Ok((muted, volume))
        }

        fn set_muted(&self, uid: &str, muted: bool) -> Result<(), AudioError> {
            let device = find(uid)?;
            let mute = output(kAudioDevicePropertyMute, kAudioObjectPropertyElementMain);
            if !has(device, &mute) {
                return Err(AudioError::Os(
                    "o dispositivo não tem controle de mudo".into(),
                ));
            }
            set(device, &mute, u32::from(muted))
        }

        fn set_volume(&self, uid: &str, volume: f32) -> Result<(), AudioError> {
            let device = find(uid)?;
            let elements = volume_elements(device);
            if elements.is_empty() {
                return Err(AudioError::Os(
                    "o dispositivo não tem controle de volume".into(),
                ));
            }
            for e in elements {
                set(
                    device,
                    &output(kAudioDevicePropertyVolumeScalar, e),
                    volume.clamp(0.0, 1.0),
                )?;
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Devices by UID: (muted, volume).
    struct Fake {
        default: String,
        devices: Mutex<HashMap<String, (bool, f32)>>,
    }

    impl Fake {
        fn new(default: &str, muted: bool, volume: f32) -> Self {
            Self {
                default: default.into(),
                devices: Mutex::new(HashMap::from([(default.into(), (muted, volume))])),
            }
        }
        fn state(&self, uid: &str) -> Option<(bool, f32)> {
            self.devices.lock().unwrap().get(uid).copied()
        }
    }

    impl OutputControl for Fake {
        fn default_output(&self) -> Result<String, AudioError> {
            Ok(self.default.clone())
        }
        fn exists(&self, uid: &str) -> bool {
            self.state(uid).is_some()
        }
        fn read(&self, uid: &str) -> Result<(bool, f32), AudioError> {
            self.state(uid).ok_or(AudioError::NoDevice)
        }
        fn set_muted(&self, uid: &str, muted: bool) -> Result<(), AudioError> {
            let mut d = self.devices.lock().unwrap();
            d.get_mut(uid).ok_or(AudioError::NoDevice)?.0 = muted;
            Ok(())
        }
        fn set_volume(&self, uid: &str, volume: f32) -> Result<(), AudioError> {
            let mut d = self.devices.lock().unwrap();
            d.get_mut(uid).ok_or(AudioError::NoDevice)?.1 = volume;
            Ok(())
        }
    }

    fn temp_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("tablex-mute-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("som-restaurar.json")
    }

    fn saved(file: &Path) -> Saved {
        serde_json::from_slice(&std::fs::read(file).expect("state file")).expect("json")
    }

    #[test]
    fn begin_saves_and_mutes() {
        let ctl = Fake::new("spk", false, 0.6);
        let file = temp_file("begin");
        begin_with(&ctl, &file).expect("begin");
        assert_eq!(
            saved(&file),
            Saved {
                device_uid: "spk".into(),
                muted: false,
                volume: 0.6
            }
        );
        assert!(ctl.state("spk").unwrap().0, "muted");
    }

    #[test]
    fn begin_twice_keeps_the_original_state() {
        let ctl = Fake::new("spk", false, 0.6);
        let file = temp_file("twice");
        begin_with(&ctl, &file).expect("begin");
        begin_with(&ctl, &file).expect("begin again");
        assert!(!saved(&file).muted, "the muted state must not be saved");
        end_with(&ctl, &file).expect("end");
        assert_eq!(ctl.state("spk"), Some((false, 0.6)));
    }

    #[test]
    fn end_restores_and_removes_file() {
        let ctl = Fake::new("spk", false, 0.6);
        let file = temp_file("end");
        begin_with(&ctl, &file).expect("begin");
        ctl.set_volume("spk", 0.1).unwrap();
        end_with(&ctl, &file).expect("end");
        assert_eq!(ctl.state("spk"), Some((false, 0.6)));
        assert!(!file.exists());
        // Nothing pending: a second end changes nothing.
        ctl.set_muted("spk", true).unwrap();
        end_with(&ctl, &file).expect("end without begin");
        assert_eq!(ctl.state("spk"), Some((true, 0.6)));
    }

    #[test]
    fn restore_pending_after_crash() {
        let file = temp_file("crash");
        {
            let ctl = Fake::new("spk", false, 0.8);
            begin_with(&ctl, &file).expect("begin");
            // The app dies here: no end.
        }
        // Next start: the device is still muted.
        let ctl = Fake::new("spk", true, 0.8);
        restore_pending_with(&ctl, &file);
        assert_eq!(ctl.state("spk"), Some((false, 0.8)));
        assert!(!file.exists());
    }

    #[test]
    fn restore_pending_missing_device() {
        let file = temp_file("missing");
        begin_with(&Fake::new("usb", false, 0.5), &file).expect("begin");
        // The USB speakers are gone at the next start.
        let ctl = Fake::new("spk", true, 0.3);
        restore_pending_with(&ctl, &file);
        assert!(!file.exists(), "the file is dropped");
        assert_eq!(
            ctl.state("spk"),
            Some((true, 0.3)),
            "other devices untouched"
        );
        // A corrupt file is dropped too.
        std::fs::write(&file, b"{nope").unwrap();
        restore_pending_with(&ctl, &file);
        assert!(!file.exists());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod device_tests {
    use super::*;

    #[test]
    #[ignore = "mutes this Mac's real output for a moment"]
    fn real_output_mutes_and_restores() {
        let ctl = coreaudio::CoreAudio;
        let uid = ctl.default_output().expect("default output");
        let before = ctl.read(&uid).expect("read");
        let file =
            std::env::temp_dir().join(format!("tablex-mute-real-{}.json", std::process::id()));
        begin(&file).expect("begin");
        let during = ctl.read(&uid).expect("read");
        end(&file).expect("end");
        let after = ctl.read(&uid).expect("read");
        println!("{uid}: before {before:?}, during {during:?}, after {after:?}");
        assert!(during.0 || during.1 == 0.0, "silenced");
        assert_eq!(after.0, before.0);
        assert!((after.1 - before.1).abs() < 0.01);
        assert!(!file.exists());
    }
}
