//! Wire protocol shared by every TableX peer.
//!
//! Every peer speaks the same protocol in both directions: there is no host or
//! client message set. Control messages travel on a reliable QUIC stream and are
//! encoded with postcard; hot-path data (video, audio, input) uses the compact
//! fixed headers in [`video`] and the [`InputEvent`] datagrams.

pub mod audio;
pub mod clock;
pub mod video;

use serde::{Deserialize, Serialize};

/// Bumped whenever a message changes incompatibly.
pub const PROTOCOL_VERSION: u16 = 6;

/// Default UDP port a peer listens on.
pub const DEFAULT_PORT: u16 = 47_300;

/// ALPN identifier negotiated over QUIC.
pub const ALPN: &[u8] = b"tablex/1";

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("malformed message: {0}")]
    Malformed(#[from] postcard::Error),
    #[error("packet too short: {0} bytes")]
    Truncated(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Os {
    MacOs,
    Windows,
    Other,
}

impl Os {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Os::MacOs
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else {
            Os::Other
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: u32,
    pub name: String,
    /// Size in pixels.
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f32,
    pub primary: bool,
    /// Top-left corner on the desktop, in points (logical pixels).
    pub x: i32,
    pub y: i32,
    /// Pixels per point (2.0 on Retina / 200%).
    pub scale: f32,
    /// Created by TableX to extend this desktop onto the controller's monitors.
    pub virtual_display: bool,
}

/// One extra screen the controller wants the sharer to create, matching one
/// of the controller's monitors.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VirtualSpec {
    /// Monitor size in pixels.
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f32,
    /// Pixels per point of that monitor.
    pub scale: f32,
}

/// Where the extra screens sit relative to the sharer's main screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    #[default]
    Left,
    Right,
    Above,
}

/// "Use my monitors as extra screens of yours" (macOS sharers only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtendRequest {
    /// The controller's monitors, left to right.
    pub monitors: Vec<VirtualSpec>,
    pub side: Side,
}

/// What a peer advertises about itself when a connection opens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub version: u16,
    pub name: String,
    pub os: Os,
    /// Whether this peer currently accepts being controlled.
    pub allow_control: bool,
    pub displays: Vec<DisplayInfo>,
    /// App release (`CARGO_PKG_VERSION`), shown when the two sides differ.
    pub app_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamParams {
    pub display_id: u32,
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Index of the controller's monitor (left to right) this stream should
    /// fill; `None` = any.
    pub local_monitor: Option<u32>,
    /// Where this display sits on the sharer's desktop, in points
    /// `[x, y, w, h]` (the mouse can cross to its other screens).
    pub area: Option<[i32; 4]>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClipboardData {
    Text(String),
    /// Image as PNG (compressed: raw RGBA of a screenshot is tens of MB).
    Png(Vec<u8>),
}

/// Messages on the reliable control stream. Both peers send and receive all of them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Control {
    Hello(PeerInfo),
    /// The sender wants to control the receiver.
    /// `access_code` is required when the receiver set one.
    RequestControl {
        displays: Vec<u32>,
        codecs: Vec<VideoCodec>,
        access_code: Option<String>,
        /// Create extra screens instead of showing the existing ones.
        extend: Option<ExtendRequest>,
    },
    /// The receiver of a `RequestControl` accepts and starts streaming these.
    Accept {
        streams: Vec<StreamParams>,
    },
    Reject {
        reason: RejectReason,
    },
    /// Sent by the controller: it stopped viewing; the receiver stops sharing.
    /// The other direction (if any) is untouched.
    StopViewing,
    /// Sent by the sharer: it stopped sharing; the receiver stops viewing.
    StopSharing,
    RequestKeyframe {
        display_id: u32,
    },
    /// Clock sync: `t0` is the sender's clock in microseconds.
    Ping {
        t0: u64,
    },
    /// `t1` is the receiver's clock when the ping arrived, `t2` when the pong left.
    Pong {
        t0: u64,
        t1: u64,
        t2: u64,
    },
    Clipboard(ClipboardData),
    /// Cursor image changed (drawn locally by the controller).
    CursorShape {
        width: u32,
        height: u32,
        hot_x: u32,
        hot_y: u32,
        /// Pixels per point of the image (2.0 for a Retina/200% cursor).
        scale: f32,
        /// Straight (not premultiplied) RGBA8.
        rgba: Vec<u8>,
    },
    CursorVisible(bool),
    /// Keyboard/mouse from the controller. On the reliable stream: a lost
    /// key-up would leave a key stuck, and on a LAN the stream adds no delay.
    Input(InputEvent),
    /// Sent by the sharer: it cannot inject input (e.g. macOS Accessibility
    /// permission missing). The controller shows why its input does nothing.
    InputUnavailable {
        reason: String,
    },
    /// Informational message for the person on the other side (e.g. "keys
    /// are blocked by Secure Keyboard Entry on the Mac").
    Notice {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    /// Remote access is turned off on the receiver.
    Disabled,
    /// The receiver requires an access code and none (or a wrong one) was sent.
    AccessCode {
        wrong: bool,
    },
    /// The user on the receiver declined.
    Declined,
    Busy,
    Other(String),
}

impl std::fmt::Display for RejectReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RejectReason::Disabled => {
                f.write_str("O acesso remoto está desativado no outro dispositivo")
            }
            RejectReason::AccessCode { wrong: false } => {
                f.write_str("O outro dispositivo exige um código de acesso")
            }
            RejectReason::AccessCode { wrong: true } => f.write_str("Código de acesso incorreto"),
            RejectReason::Declined => f.write_str("O acesso foi recusado no outro dispositivo"),
            RejectReason::Busy => f.write_str("O outro dispositivo já está em uma sessão"),
            RejectReason::Other(s) => f.write_str(s),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Input events, sent as datagrams from controller to controlled peer.
///
/// Keys use USB HID usage codes (page 0x07, keyboard) or page 0x0C (consumer,
/// media keys) so the wire format is independent of OS and keyboard layout.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    Key {
        page: u16,
        usage: u16,
        down: bool,
    },
    /// Absolute position normalised to 0..=1 within a remote display.
    MouseAbs {
        display_id: u32,
        x: f32,
        y: f32,
    },
    /// Motion without a position (games turning the camera).
    MouseRel {
        dx: i32,
        dy: i32,
    },
    Button {
        button: MouseButton,
        down: bool,
    },
    /// `precise` = pixel deltas (trackpad); otherwise line ticks.
    Scroll {
        dx: f32,
        dy: f32,
        precise: bool,
    },
    /// Release every key and button; sent when control switches back to local.
    ReleaseAll,
}

impl InputEvent {
    /// Every number is finite (the event comes from the network, and a NaN
    /// position must never reach the OS).
    pub fn is_sane(&self) -> bool {
        match self {
            InputEvent::MouseAbs { x, y, .. } => x.is_finite() && y.is_finite(),
            InputEvent::Scroll { dx, dy, .. } => dx.is_finite() && dy.is_finite(),
            _ => true,
        }
    }
}

/// Drops every pointer position directly followed by a newer one. After a
/// network stall the positions arrive all at once: only the last matters,
/// and replaying the others would make the pointer lag. Clicks, keys and
/// scrolls keep their order and the position they happened at. Relative
/// motions in a row are added up instead: none of the way is lost.
pub fn coalesce_pointer(events: &mut Vec<InputEvent>) {
    let mut i = 0;
    let mut kept = 0;
    while i < events.len() {
        let stale = matches!(events[i], InputEvent::MouseAbs { .. })
            && matches!(events.get(i + 1), Some(InputEvent::MouseAbs { .. }));
        if let (InputEvent::MouseRel { dx, dy }, Some(InputEvent::MouseRel { dx: nx, dy: ny })) =
            (events[i], events.get_mut(i + 1))
        {
            *nx = nx.saturating_add(dx);
            *ny = ny.saturating_add(dy);
        } else if !stale {
            events[kept] = events[i];
            kept += 1;
        }
        i += 1;
    }
    events.truncate(kept);
}

/// An input event with a sequence number and the sender's timestamp (µs).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InputPacket {
    pub seq: u32,
    pub t_us: u64,
    pub event: InputEvent,
}

pub fn encode<T: Serialize>(msg: &T) -> Result<Vec<u8>, ProtoError> {
    Ok(postcard::to_stdvec(msg)?)
}

pub fn decode<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, ProtoError> {
    Ok(postcard::from_bytes(bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_roundtrip() {
        let msgs = [
            Control::Hello(PeerInfo {
                version: PROTOCOL_VERSION,
                name: "mac".into(),
                os: Os::MacOs,
                allow_control: true,
                displays: vec![DisplayInfo {
                    id: 1,
                    name: "Built-in".into(),
                    width: 3024,
                    height: 1964,
                    refresh_hz: 120.0,
                    primary: true,
                    x: 0,
                    y: 0,
                    scale: 2.0,
                    virtual_display: false,
                }],
                app_version: "0.2.0".into(),
            }),
            Control::RequestControl {
                displays: vec![1],
                codecs: vec![VideoCodec::Hevc],
                access_code: Some("1234".into()),
                extend: Some(ExtendRequest {
                    monitors: vec![VirtualSpec {
                        width: 2560,
                        height: 1440,
                        refresh_hz: 144.0,
                        scale: 1.5,
                    }],
                    side: Side::Right,
                }),
            },
            Control::Reject {
                reason: RejectReason::AccessCode { wrong: true },
            },
            Control::Pong {
                t0: 1,
                t1: 2,
                t2: 3,
            },
            Control::Clipboard(ClipboardData::Text("ção".into())),
        ];
        for m in msgs {
            let bytes = encode(&m).unwrap();
            assert_eq!(decode::<Control>(&bytes).unwrap(), m);
        }
    }

    #[test]
    fn stale_pointer_positions_are_dropped_in_order() {
        let at = |x: f32| InputEvent::MouseAbs {
            display_id: 1,
            x,
            y: 0.5,
        };
        let click = |down| InputEvent::Button {
            button: MouseButton::Left,
            down,
        };
        let mut ev = vec![
            at(0.1),
            at(0.2),
            click(true),
            at(0.3),
            at(0.4),
            click(false),
        ];
        coalesce_pointer(&mut ev);
        // The press stays at 0.2 and the release at 0.4: a drag still works.
        assert_eq!(ev, [at(0.2), click(true), at(0.4), click(false)]);
        let rel = |dx, dy| InputEvent::MouseRel { dx, dy };
        let mut ev = vec![rel(3, -1), rel(4, -2), click(true), rel(1, 1)];
        coalesce_pointer(&mut ev);
        assert_eq!(ev, [rel(7, -3), click(true), rel(1, 1)]);
        let mut none = vec![];
        coalesce_pointer(&mut none);
        assert!(none.is_empty());
    }

    #[test]
    fn non_finite_input_is_refused() {
        let at = |x| InputEvent::MouseAbs {
            display_id: 0,
            x,
            y: 0.0,
        };
        assert!(at(0.5).is_sane());
        assert!(!at(f32::NAN).is_sane());
        assert!(!at(f32::INFINITY).is_sane());
        assert!(InputEvent::ReleaseAll.is_sane());
    }

    #[test]
    fn input_packet_is_small() {
        let p = InputPacket {
            seq: 7,
            t_us: 1_700_000_000_000_000,
            event: InputEvent::Key {
                page: 7,
                usage: 0x04,
                down: true,
            },
        };
        let bytes = encode(&p).unwrap();
        assert!(bytes.len() <= 20, "input packet is {} bytes", bytes.len());
        assert_eq!(decode::<InputPacket>(&bytes).unwrap(), p);
    }
}
