//! Key translation tables. On the wire every key is a USB HID usage (page
//! 0x07 keyboard, page 0x0C consumer/media), so the two sides never need to
//! know each other's OS or keyboard layout: the *physical* key travels, and
//! the controlled machine's own layout turns it into a character (ABNT2 ç,
//! dead keys for accents, etc. work exactly as if typed locally).
//!
//! Windows codes are set-1 scancodes; `0xE0xx` marks an extended key.

/// HID usage pages.
pub const PAGE_KEYBOARD: u16 = 0x07;
pub const PAGE_CONSUMER: u16 = 0x0C;

/// (HID usage on page 0x07, macOS virtual keycode, Windows scancode).
/// When several entries share a code, the first one wins for reverse lookups.
#[rustfmt::skip]
const KEYS: &[(u16, Option<u16>, Option<u16>)] = &[
    // Letters
    (0x04, Some(0x00), Some(0x1E)), // A
    (0x05, Some(0x0B), Some(0x30)), // B
    (0x06, Some(0x08), Some(0x2E)), // C
    (0x07, Some(0x02), Some(0x20)), // D
    (0x08, Some(0x0E), Some(0x12)), // E
    (0x09, Some(0x03), Some(0x21)), // F
    (0x0A, Some(0x05), Some(0x22)), // G
    (0x0B, Some(0x04), Some(0x23)), // H
    (0x0C, Some(0x22), Some(0x17)), // I
    (0x0D, Some(0x26), Some(0x24)), // J
    (0x0E, Some(0x28), Some(0x25)), // K
    (0x0F, Some(0x25), Some(0x26)), // L
    (0x10, Some(0x2E), Some(0x32)), // M
    (0x11, Some(0x2D), Some(0x31)), // N
    (0x12, Some(0x1F), Some(0x18)), // O
    (0x13, Some(0x23), Some(0x19)), // P
    (0x14, Some(0x0C), Some(0x10)), // Q
    (0x15, Some(0x0F), Some(0x13)), // R
    (0x16, Some(0x01), Some(0x1F)), // S
    (0x17, Some(0x11), Some(0x14)), // T
    (0x18, Some(0x20), Some(0x16)), // U
    (0x19, Some(0x09), Some(0x2F)), // V
    (0x1A, Some(0x0D), Some(0x11)), // W
    (0x1B, Some(0x07), Some(0x2D)), // X
    (0x1C, Some(0x10), Some(0x15)), // Y
    (0x1D, Some(0x06), Some(0x2C)), // Z
    // Digits row
    (0x1E, Some(0x12), Some(0x02)), // 1
    (0x1F, Some(0x13), Some(0x03)), // 2
    (0x20, Some(0x14), Some(0x04)), // 3
    (0x21, Some(0x15), Some(0x05)), // 4
    (0x22, Some(0x17), Some(0x06)), // 5
    (0x23, Some(0x16), Some(0x07)), // 6
    (0x24, Some(0x1A), Some(0x08)), // 7
    (0x25, Some(0x1C), Some(0x09)), // 8
    (0x26, Some(0x19), Some(0x0A)), // 9
    (0x27, Some(0x1D), Some(0x0B)), // 0
    // Basic keys
    (0x28, Some(0x24), Some(0x1C)), // Enter
    (0x29, Some(0x35), Some(0x01)), // Escape
    (0x2A, Some(0x33), Some(0x0E)), // Backspace
    (0x2B, Some(0x30), Some(0x0F)), // Tab
    (0x2C, Some(0x31), Some(0x39)), // Space
    (0x2D, Some(0x1B), Some(0x0C)), // - _
    (0x2E, Some(0x18), Some(0x0D)), // = +
    (0x2F, Some(0x21), Some(0x1A)), // [ {   (ABNT2: ´ `)
    (0x30, Some(0x1E), Some(0x1B)), // ] }   (ABNT2: [ {)
    (0x31, Some(0x2A), Some(0x2B)), // \ |   (ABNT2: ] })
    (0x32, Some(0x2A), Some(0x2B)), // Non-US # ~ (ISO; same position as \)
    (0x33, Some(0x29), Some(0x27)), // ; :   (ABNT2: ç)
    (0x34, Some(0x27), Some(0x28)), // ' "   (ABNT2: ~ ^)
    (0x35, Some(0x32), Some(0x29)), // ` ~   (ABNT2: ' ")
    (0x36, Some(0x2B), Some(0x33)), // , <
    (0x37, Some(0x2F), Some(0x34)), // . >
    (0x38, Some(0x2C), Some(0x35)), // / ?   (ABNT2: ; :)
    (0x39, Some(0x39), Some(0x3A)), // Caps Lock
    // Function keys
    (0x3A, Some(0x7A), Some(0x3B)), // F1
    (0x3B, Some(0x78), Some(0x3C)), // F2
    (0x3C, Some(0x63), Some(0x3D)), // F3
    (0x3D, Some(0x76), Some(0x3E)), // F4
    (0x3E, Some(0x60), Some(0x3F)), // F5
    (0x3F, Some(0x61), Some(0x40)), // F6
    (0x40, Some(0x62), Some(0x41)), // F7
    (0x41, Some(0x64), Some(0x42)), // F8
    (0x42, Some(0x65), Some(0x43)), // F9
    (0x43, Some(0x6D), Some(0x44)), // F10
    (0x44, Some(0x67), Some(0x57)), // F11
    (0x45, Some(0x6F), Some(0x58)), // F12
    (0x68, Some(0x69), Some(0x64)), // F13
    (0x69, Some(0x6B), Some(0x65)), // F14
    (0x6A, Some(0x71), Some(0x66)), // F15
    (0x6B, Some(0x6A), Some(0x67)), // F16
    (0x6C, Some(0x40), Some(0x68)), // F17
    (0x6D, Some(0x4F), Some(0x69)), // F18
    (0x6E, Some(0x50), Some(0x6A)), // F19
    (0x6F, Some(0x5A), Some(0x6B)), // F20
    (0x70, None,       Some(0x6C)), // F21
    (0x71, None,       Some(0x6D)), // F22
    (0x72, None,       Some(0x6E)), // F23
    (0x73, None,       Some(0x76)), // F24
    // Print Screen / Scroll Lock / Pause: macOS has no such keys; they land
    // on F13–F15, which is where Apple keyboards put them.
    (0x46, Some(0x69), Some(0xE037)), // Print Screen
    (0x47, Some(0x6B), Some(0x46)),   // Scroll Lock
    (0x48, Some(0x71), Some(0x45)),   // Pause (injected as VK_PAUSE on Windows)
    // Navigation
    (0x49, Some(0x72), Some(0xE052)), // Insert (Mac: Help)
    (0x4A, Some(0x73), Some(0xE047)), // Home
    (0x4B, Some(0x74), Some(0xE049)), // Page Up
    (0x4C, Some(0x75), Some(0xE053)), // Delete (forward)
    (0x4D, Some(0x77), Some(0xE04F)), // End
    (0x4E, Some(0x79), Some(0xE051)), // Page Down
    (0x4F, Some(0x7C), Some(0xE04D)), // Right
    (0x50, Some(0x7B), Some(0xE04B)), // Left
    (0x51, Some(0x7D), Some(0xE050)), // Down
    (0x52, Some(0x7E), Some(0xE048)), // Up
    // Keypad
    (0x53, Some(0x47), Some(0xE045)), // Num Lock (Mac: Clear)
    (0x54, Some(0x4B), Some(0xE035)), // KP /
    (0x55, Some(0x43), Some(0x37)),   // KP *
    (0x56, Some(0x4E), Some(0x4A)),   // KP -
    (0x57, Some(0x45), Some(0x4E)),   // KP +
    (0x58, Some(0x4C), Some(0xE01C)), // KP Enter
    (0x59, Some(0x53), Some(0x4F)),   // KP 1
    (0x5A, Some(0x54), Some(0x50)),   // KP 2
    (0x5B, Some(0x55), Some(0x51)),   // KP 3
    (0x5C, Some(0x56), Some(0x4B)),   // KP 4
    (0x5D, Some(0x57), Some(0x4C)),   // KP 5
    (0x5E, Some(0x58), Some(0x4D)),   // KP 6
    (0x5F, Some(0x59), Some(0x47)),   // KP 7
    (0x60, Some(0x5B), Some(0x48)),   // KP 8
    (0x61, Some(0x5C), Some(0x49)),   // KP 9
    (0x62, Some(0x52), Some(0x52)),   // KP 0
    (0x63, Some(0x41), Some(0x53)),   // KP . (ABNT2: ,)
    (0x67, Some(0x51), Some(0x59)),   // KP =
    (0x85, Some(0x5F), Some(0x7E)),   // KP , (ABNT2 keypad .)
    // International / ISO
    (0x64, Some(0x0A), Some(0x56)),   // Non-US \ | (ISO key next to left Shift)
    (0x87, Some(0x5E), Some(0x73)),   // International1 (ABNT2 / ?, JIS ろ)
    (0x88, Some(0x68), Some(0x70)),   // International2 (JIS kana)
    (0x89, Some(0x5D), Some(0x7D)),   // International3 (JIS ¥)
    (0x8A, None,       Some(0x79)),   // International4 (JIS henkan)
    (0x8B, None,       Some(0x7B)),   // International5 (JIS muhenkan)
    (0x90, Some(0x68), Some(0xE072)), // LANG1 (Mac: Kana)
    (0x91, Some(0x66), Some(0xE071)), // LANG2 (Mac: Eisu)
    (0x65, Some(0x6E), Some(0xE05D)), // Application / context menu
    // Modifiers
    (0xE0, Some(0x3B), Some(0x1D)),   // Left Ctrl
    (0xE1, Some(0x38), Some(0x2A)),   // Left Shift
    (0xE2, Some(0x3A), Some(0x38)),   // Left Alt / Option
    (0xE3, Some(0x37), Some(0xE05B)), // Left Win / Command
    (0xE4, Some(0x3E), Some(0xE01D)), // Right Ctrl
    (0xE5, Some(0x3C), Some(0x36)),   // Right Shift
    (0xE6, Some(0x3D), Some(0xE038)), // Right Alt / Option (AltGr)
    (0xE7, Some(0x36), Some(0xE05C)), // Right Win / Command
];

/// Media keys: (HID usage on page 0x0C, macOS NX_KEYTYPE_*, Windows VK_*).
#[rustfmt::skip]
const MEDIA: &[(u16, Option<u16>, Option<u16>)] = &[
    (0xE9, Some(0),  Some(0xAF)), // Volume up
    (0xEA, Some(1),  Some(0xAE)), // Volume down
    (0xE2, Some(7),  Some(0xAD)), // Mute
    (0xCD, Some(16), Some(0xB3)), // Play / pause
    (0xB5, Some(17), Some(0xB0)), // Next track
    (0xB6, Some(18), Some(0xB1)), // Previous track
    (0xB7, None,     Some(0xB2)), // Stop
    (0x6F, Some(2),  None),       // Brightness up
    (0x70, Some(3),  None),       // Brightness down
];

/// A key on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Hid {
    pub page: u16,
    pub usage: u16,
}

impl Hid {
    pub const fn key(usage: u16) -> Self {
        Self {
            page: PAGE_KEYBOARD,
            usage,
        }
    }
    pub const fn media(usage: u16) -> Self {
        Self {
            page: PAGE_CONSUMER,
            usage,
        }
    }

    /// Ctrl, Shift, Alt/Option, Win/Command (left or right).
    pub fn is_modifier(self) -> bool {
        self.page == PAGE_KEYBOARD && (0xE0..=0xE7).contains(&self.usage)
    }
}

pub mod usage {
    pub const LEFT_CTRL: u16 = 0xE0;
    pub const LEFT_SHIFT: u16 = 0xE1;
    pub const LEFT_ALT: u16 = 0xE2;
    pub const LEFT_GUI: u16 = 0xE3;
    pub const RIGHT_CTRL: u16 = 0xE4;
    pub const RIGHT_SHIFT: u16 = 0xE5;
    pub const RIGHT_ALT: u16 = 0xE6;
    pub const RIGHT_GUI: u16 = 0xE7;
    pub const CAPS_LOCK: u16 = 0x39;
    pub const F11: u16 = 0x44;
    pub const F12: u16 = 0x45;
    pub const PAUSE: u16 = 0x48;
    pub const KEYBOARD_MUTE: u16 = 0x7F;
    pub const KEYBOARD_VOLUME_UP: u16 = 0x80;
    pub const KEYBOARD_VOLUME_DOWN: u16 = 0x81;
}

fn find(table: &[(u16, Option<u16>, Option<u16>)], code: u16, mac: bool) -> Option<u16> {
    table
        .iter()
        .find(|(_, m, w)| if mac { *m } else { *w } == Some(code))
        .map(|(u, _, _)| *u)
}

/// Keyboard-page volume keys are sent as their consumer-page equivalents.
fn normalize(hid: Hid) -> Hid {
    match (hid.page, hid.usage) {
        (PAGE_KEYBOARD, usage::KEYBOARD_MUTE) => Hid::media(0xE2),
        (PAGE_KEYBOARD, usage::KEYBOARD_VOLUME_UP) => Hid::media(0xE9),
        (PAGE_KEYBOARD, usage::KEYBOARD_VOLUME_DOWN) => Hid::media(0xEA),
        _ => hid,
    }
}

/// macOS virtual keycode → HID.
pub fn from_mac(keycode: u16) -> Option<Hid> {
    match keycode {
        0x4A => return Some(Hid::media(0xE2)), // kVK_Mute
        0x48 => return Some(Hid::media(0xE9)), // kVK_VolumeUp
        0x49 => return Some(Hid::media(0xEA)), // kVK_VolumeDown
        _ => {}
    }
    find(KEYS, keycode, true).map(Hid::key)
}

/// macOS NX_KEYTYPE_* (system-defined media key events) → HID.
pub fn from_mac_media(nx_key: u16) -> Option<Hid> {
    find(MEDIA, nx_key, true).map(Hid::media)
}

pub enum MacKey {
    Key(u16),
    /// Posted as an NX_SYSDEFINED event.
    Media(u16),
}

/// HID → what to post on macOS.
pub fn to_mac(hid: Hid) -> Option<MacKey> {
    let hid = normalize(hid);
    let (table, wrap): (_, fn(u16) -> MacKey) = match hid.page {
        PAGE_KEYBOARD => (KEYS, MacKey::Key),
        PAGE_CONSUMER => (MEDIA, MacKey::Media),
        _ => return None,
    };
    table.iter().find(|(u, _, _)| *u == hid.usage)?.1.map(wrap)
}

/// Windows set-1 scancode (`0xE0xx` = extended) or virtual key → HID.
pub fn from_windows(scancode: u16, extended: bool, vk: u16) -> Option<Hid> {
    if let Some(u) = find(MEDIA, vk, false) {
        return Some(Hid::media(u));
    }
    if vk == 0x13 {
        return Some(Hid::key(usage::PAUSE)); // VK_PAUSE (scancode shared with Num Lock)
    }
    let code = if extended {
        0xE000 | scancode
    } else {
        scancode
    };
    find(KEYS, code, false)
        // Some keyboards report Right Shift / others with a spurious E0.
        .or_else(|| extended.then(|| find(KEYS, scancode, false)).flatten())
        .map(Hid::key)
}

pub enum WinKey {
    /// Set-1 scancode; `0xE0xx` = extended.
    Scan(u16),
    /// Injected by virtual key (media keys, Pause).
    Vk(u16),
}

/// HID → what to send with SendInput on Windows.
pub fn to_windows(hid: Hid) -> Option<WinKey> {
    let hid = normalize(hid);
    match hid.page {
        PAGE_CONSUMER => MEDIA
            .iter()
            .find(|(u, _, _)| *u == hid.usage)?
            .2
            .map(WinKey::Vk),
        PAGE_KEYBOARD if hid.usage == usage::PAUSE => Some(WinKey::Vk(0x13)),
        PAGE_KEYBOARD => KEYS
            .iter()
            .find(|(u, _, _)| *u == hid.usage)?
            .2
            .map(WinKey::Scan),
        _ => None,
    }
}

/// Modifier swaps so shortcuts feel native when the two OSes differ.
pub fn remap(hid: Hid, swap_ctrl_cmd: bool, swap_alt_option: bool) -> Hid {
    if hid.page != PAGE_KEYBOARD {
        return hid;
    }
    use usage::*;
    let u = match hid.usage {
        LEFT_CTRL if swap_ctrl_cmd => LEFT_GUI,
        LEFT_GUI if swap_ctrl_cmd => LEFT_CTRL,
        RIGHT_CTRL if swap_ctrl_cmd => RIGHT_GUI,
        RIGHT_GUI if swap_ctrl_cmd => RIGHT_CTRL,
        LEFT_ALT if swap_alt_option => LEFT_GUI,
        LEFT_GUI if swap_alt_option => LEFT_ALT,
        other => other,
    };
    Hid::key(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_round_trips_where_both_sides_have_it() {
        for &(usage, mac, win) in KEYS {
            let hid = Hid::key(usage);
            // Reverse lookups may land on an equivalent key listed first
            // (Non-US # → \, Print Screen → F13 on the Mac); those are the
            // documented aliases, everything else must come back unchanged.
            if let Some(m) = mac {
                let back = from_mac(m).unwrap();
                let alias = [0x32, 0x46, 0x47, 0x48, 0x90].contains(&usage);
                assert!(back == hid || alias, "mac {usage:#x} → {m:#x} → {back:?}");
                assert!(matches!(to_mac(hid), Some(MacKey::Key(k)) if k == m));
            }
            if let Some(w) = win {
                let back = from_windows(w & 0xFF, w & 0xE000 != 0, 0).unwrap();
                let alias = [0x32].contains(&usage);
                assert!(back == hid || alias, "win {usage:#x} → {w:#x} → {back:?}");
            }
        }
    }

    #[test]
    fn no_duplicate_usages() {
        let mut seen = std::collections::HashSet::new();
        for &(u, _, _) in KEYS {
            assert!(seen.insert(u), "usage {u:#x} listed twice");
        }
    }

    #[test]
    fn abnt2_keys_exist_on_both_sides() {
        // ç, ´, ~, the extra / ? key and the keypad dot.
        for u in [0x33, 0x2F, 0x34, 0x87, 0x85, 0x64] {
            assert!(to_mac(Hid::key(u)).is_some(), "{u:#x} mac");
            assert!(to_windows(Hid::key(u)).is_some(), "{u:#x} win");
        }
    }

    #[test]
    fn media_keys_cross_platform() {
        // Windows volume up → HID → macOS NX_KEYTYPE_SOUND_UP.
        let hid = from_windows(0x30, true, 0xAF).unwrap();
        assert_eq!(hid, Hid::media(0xE9));
        assert!(matches!(to_mac(hid), Some(MacKey::Media(0))));
        // macOS play → Windows VK_MEDIA_PLAY_PAUSE.
        let hid = from_mac_media(16).unwrap();
        assert!(matches!(to_windows(hid), Some(WinKey::Vk(0xB3))));
    }

    #[test]
    fn pause_and_num_lock_are_told_apart() {
        assert_eq!(
            from_windows(0x45, false, 0x13),
            Some(Hid::key(usage::PAUSE))
        );
        assert_eq!(from_windows(0x45, true, 0x90), Some(Hid::key(0x53)));
    }

    #[test]
    fn ctrl_cmd_swap() {
        assert_eq!(
            remap(Hid::key(usage::LEFT_CTRL), true, false),
            Hid::key(usage::LEFT_GUI)
        );
        assert_eq!(
            remap(Hid::key(usage::LEFT_GUI), true, false),
            Hid::key(usage::LEFT_CTRL)
        );
        assert_eq!(remap(Hid::key(0x04), true, true), Hid::key(0x04));
    }
}
