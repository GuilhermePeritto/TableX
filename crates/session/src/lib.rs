//! Session state of one peer. A peer can share its screen and control another
//! peer at the same time; the two directions are independent.

pub use tablex_proto::clock;

use tablex_proto::{Control, ExtendRequest, PeerInfo, RejectReason, StreamParams, VideoCodec};

/// What the controller asked to see.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamRequest {
    pub displays: Vec<u32>,
    pub codecs: Vec<VideoCodec>,
    /// Extra screens to create instead of showing the existing ones.
    pub extend: Option<ExtendRequest>,
}

/// The "controlling" direction: this peer views and drives a remote one.
#[derive(Debug, Clone, PartialEq)]
pub enum Controlling {
    Idle,
    Requested,
    Active {
        streams: Vec<StreamParams>,
        focused: bool,
    },
}

/// The "sharing" direction: a remote peer views and drives this one.
#[derive(Debug, Clone, PartialEq)]
pub enum Sharing {
    Idle,
    /// Waiting for the local user to accept or decline.
    Asking(StreamRequest),
    Active {
        streams: Vec<StreamParams>,
    },
}

/// Who may take control of this machine, and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Master switch: this machine accepts remote sessions at all.
    pub sharing_enabled: bool,
    /// Remote input (keyboard/mouse) allowed.
    pub allow_control: bool,
    /// Ask the local user before a session starts.
    pub require_confirmation: bool,
    /// Optional code the remote must send.
    pub access_code: Option<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            sharing_enabled: true,
            allow_control: true,
            require_confirmation: true,
            access_code: None,
        }
    }
}

/// What the session wants the rest of the app to do after a message.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Send(Control),
    /// Ask the local user whether `from` may connect; answer with
    /// [`Session::answer_request`].
    AskUser {
        from: String,
    },
    /// The pending question is no longer relevant (remote gave up).
    DismissAsk,
    StartSharing(Vec<StreamParams>),
    StopSharing,
    StartViewing(Vec<StreamParams>),
    StopViewing,
    Rejected(RejectReason),
    ShowError(String),
}

#[derive(Debug, Clone)]
pub struct Session {
    pub local: PeerInfo,
    pub policy: Policy,
    pub remote: Option<PeerInfo>,
    pub controlling: Controlling,
    pub sharing: Sharing,
    /// Wrong access codes in a row (survives reconnects: kept by the owner).
    pub code_failures: u32,
    pub code_locked_until_us: u64,
    /// Until when the remote that just ended its approved session may start
    /// again without asking (see [`RESUME_US`]).
    resume_until_us: u64,
}

/// A controller changing its number of screens ends the session and asks for
/// a new one at once: within this time, on the same connection, the approval
/// (and access code) it already had still stands.
const RESUME_US: u64 = 10_000_000;

/// Upper bounds for stream parameters sent by the remote peer.
pub fn streams_are_sane(streams: &[StreamParams]) -> bool {
    !streams.is_empty()
        && streams.len() <= 8
        && streams.iter().all(|s| {
            (16..=8192).contains(&s.width)
                && (16..=8192).contains(&s.height)
                && (1..=240).contains(&s.fps)
                && s.bitrate_kbps <= 500_000
        })
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = (a.len() ^ b.len()) as u8 | (a.len() != b.len()) as u8;
    for i in 0..a.len().max(b.len()) {
        diff |= a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0xFF);
    }
    diff == 0
}

/// Text shown when the two computers run different TableX releases.
/// `remote` is `None` when the other side's Hello could not be decoded.
pub fn version_mismatch_text(remote: Option<&str>) -> String {
    match remote {
        Some(remote) => format!(
            "O outro computador está com o TableX {remote}; este está com o {}. Atualize os dois para a mesma versão.",
            env!("CARGO_PKG_VERSION")
        ),
        None => "O outro computador usa uma versão diferente do TableX. Atualize os dois para a mesma versão.".to_string(),
    }
}

impl Session {
    pub fn new(local: PeerInfo, policy: Policy) -> Self {
        let mut s = Self {
            local,
            policy,
            remote: None,
            controlling: Controlling::Idle,
            sharing: Sharing::Idle,
            code_failures: 0,
            code_locked_until_us: 0,
            resume_until_us: 0,
        };
        s.sync_local();
        s
    }

    fn sync_local(&mut self) {
        self.local.allow_control = self.policy.sharing_enabled && self.policy.allow_control;
    }

    pub fn set_policy(&mut self, policy: Policy) {
        if policy != self.policy {
            self.resume_until_us = 0;
        }
        self.policy = policy;
        self.sync_local();
    }

    pub fn hello(&self) -> Control {
        Control::Hello(self.local.clone())
    }

    /// User clicked "Connect" on the remote peer.
    pub fn request_control(
        &mut self,
        codecs: Vec<VideoCodec>,
        access_code: Option<String>,
    ) -> Vec<Action> {
        self.request_control_with(codecs, access_code, None)
    }

    /// Like [`Self::request_control`], optionally asking for extra screens.
    pub fn request_control_with(
        &mut self,
        codecs: Vec<VideoCodec>,
        access_code: Option<String>,
        extend: Option<ExtendRequest>,
    ) -> Vec<Action> {
        let Some(remote) = &self.remote else {
            return vec![Action::ShowError("peer not connected".into())];
        };
        if !matches!(self.controlling, Controlling::Idle) {
            return vec![];
        }
        let displays = remote.displays.iter().map(|d| d.id).collect();
        self.controlling = Controlling::Requested;
        vec![Action::Send(Control::RequestControl {
            displays,
            codecs,
            access_code,
            extend,
        })]
    }

    /// Hotkey: toggle between the local desktop and the remote one.
    pub fn toggle_focus(&mut self) -> bool {
        if let Controlling::Active { focused, .. } = &mut self.controlling {
            *focused = !*focused;
            *focused
        } else {
            false
        }
    }

    pub fn stop_controlling(&mut self) -> Vec<Action> {
        if matches!(self.controlling, Controlling::Idle) {
            return vec![];
        }
        self.controlling = Controlling::Idle;
        vec![Action::Send(Control::StopViewing), Action::StopViewing]
    }

    /// Local user ends the session in which this machine is being viewed.
    pub fn stop_sharing(&mut self) -> Vec<Action> {
        match std::mem::replace(&mut self.sharing, Sharing::Idle) {
            Sharing::Idle => vec![],
            Sharing::Asking { .. } => vec![
                Action::Send(Control::Reject {
                    reason: RejectReason::Declined,
                }),
                Action::DismissAsk,
            ],
            Sharing::Active { .. } => vec![Action::Send(Control::StopSharing), Action::StopSharing],
        }
    }

    /// Local user's answer to [`Action::AskUser`].
    pub fn answer_request(
        &mut self,
        accept: bool,
        choose_streams: impl FnOnce(&StreamRequest) -> Result<Vec<StreamParams>, String>,
    ) -> Vec<Action> {
        let Sharing::Asking(request) = std::mem::replace(&mut self.sharing, Sharing::Idle) else {
            return vec![];
        };
        if accept {
            self.accept(&request, choose_streams)
        } else {
            vec![Action::Send(Control::Reject {
                reason: RejectReason::Declined,
            })]
        }
    }

    fn accept(
        &mut self,
        request: &StreamRequest,
        choose_streams: impl FnOnce(&StreamRequest) -> Result<Vec<StreamParams>, String>,
    ) -> Vec<Action> {
        match choose_streams(request) {
            Ok(streams) => {
                self.sharing = Sharing::Active {
                    streams: streams.clone(),
                };
                vec![
                    Action::Send(Control::Accept {
                        streams: streams.clone(),
                    }),
                    Action::StartSharing(streams),
                ]
            }
            Err(reason) => vec![Action::Send(Control::Reject {
                reason: RejectReason::Other(reason),
            })],
        }
    }

    /// A control message from the remote failed to decode. Before any Hello
    /// was accepted this means the other side runs a different release.
    pub fn on_malformed(&mut self) -> Vec<Action> {
        if self.remote.is_none() {
            vec![Action::ShowError(version_mismatch_text(None))]
        } else {
            vec![]
        }
    }

    /// Handles a control message from the remote peer. `choose_streams`
    /// builds stream parameters for an accepted control request (from the
    /// capture/codec capabilities of this machine).
    pub fn on_message(
        &mut self,
        msg: Control,
        choose_streams: impl FnOnce(&StreamRequest) -> Result<Vec<StreamParams>, String>,
    ) -> Vec<Action> {
        // Nothing but Hello counts until the remote has introduced itself
        // with a compatible protocol version.
        if self.remote.is_none() && !matches!(msg, Control::Hello(_)) {
            return vec![];
        }
        match msg {
            Control::Hello(info) => {
                if info.version != tablex_proto::PROTOCOL_VERSION {
                    return vec![Action::ShowError(version_mismatch_text(Some(
                        &info.app_version,
                    )))];
                }
                self.remote = Some(info);
                vec![]
            }
            Control::RequestControl {
                displays,
                codecs,
                access_code,
                extend,
            } => {
                let request = StreamRequest {
                    displays,
                    codecs,
                    extend,
                };
                let reject = |reason| vec![Action::Send(Control::Reject { reason })];
                if !self.policy.sharing_enabled || !self.policy.allow_control {
                    return reject(RejectReason::Disabled);
                }
                if !matches!(self.sharing, Sharing::Idle) {
                    return reject(RejectReason::Busy);
                }
                if clock::now_us() < std::mem::take(&mut self.resume_until_us) {
                    return self.accept(&request, choose_streams);
                }
                if let Some(code) = self.policy.access_code.clone().filter(|c| !c.is_empty()) {
                    let now = clock::now_us();
                    // After wrong guesses, refuse every attempt for a growing delay.
                    if now < self.code_locked_until_us {
                        return reject(RejectReason::AccessCode { wrong: true });
                    }
                    let ok = access_code
                        .as_deref()
                        .is_some_and(|c| constant_time_eq(c, &code));
                    if !ok {
                        if access_code.is_some() {
                            self.code_failures += 1;
                            if self.code_failures >= 3 {
                                let secs = 1u64 << (self.code_failures - 3).min(8);
                                self.code_locked_until_us = now + secs * 1_000_000;
                            }
                        }
                        return reject(RejectReason::AccessCode {
                            wrong: access_code.is_some(),
                        });
                    }
                    self.code_failures = 0;
                }
                if self.policy.require_confirmation {
                    let from = self.remote.as_ref().map_or("?".into(), |r| r.name.clone());
                    self.sharing = Sharing::Asking(request);
                    return vec![Action::AskUser { from }];
                }
                self.accept(&request, choose_streams)
            }
            Control::Accept { streams } => {
                if self.controlling != Controlling::Requested {
                    return vec![];
                }
                if !streams_are_sane(&streams) {
                    self.controlling = Controlling::Idle;
                    return vec![
                        Action::Send(Control::StopViewing),
                        Action::ShowError(
                            "o outro dispositivo enviou parâmetros de vídeo inválidos".into(),
                        ),
                    ];
                }
                self.controlling = Controlling::Active {
                    streams: streams.clone(),
                    focused: true,
                };
                vec![Action::StartViewing(streams)]
            }
            Control::Reject { reason } => {
                // Only an answer to our pending request; a stale or bogus
                // Reject must not tear down an active session's state.
                if self.controlling != Controlling::Requested {
                    return vec![];
                }
                self.controlling = Controlling::Idle;
                vec![Action::Rejected(reason)]
            }
            Control::StopViewing => match std::mem::replace(&mut self.sharing, Sharing::Idle) {
                Sharing::Active { .. } => {
                    self.resume_until_us = clock::now_us() + RESUME_US;
                    vec![Action::StopSharing]
                }
                Sharing::Asking { .. } => vec![Action::DismissAsk],
                Sharing::Idle => vec![],
            },
            Control::StopSharing => {
                if matches!(self.controlling, Controlling::Idle) {
                    return vec![];
                }
                self.controlling = Controlling::Idle;
                vec![Action::StopViewing]
            }
            // Media/clock/clipboard messages are handled by their own modules.
            _ => vec![],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tablex_proto::{DisplayInfo, Os, PROTOCOL_VERSION};

    fn info(name: &str, os: Os) -> PeerInfo {
        PeerInfo {
            version: PROTOCOL_VERSION,
            name: name.into(),
            os,
            allow_control: true,
            displays: vec![DisplayInfo {
                id: 1,
                name: "main".into(),
                width: 1920,
                height: 1080,
                refresh_hz: 60.0,
                primary: true,
                x: 0,
                y: 0,
                scale: 1.0,
                virtual_display: false,
            }],
            app_version: "9.9.9".into(),
        }
    }

    fn open() -> Policy {
        Policy {
            require_confirmation: false,
            ..Policy::default()
        }
    }

    fn streams(r: &StreamRequest) -> Result<Vec<StreamParams>, String> {
        let codecs = &r.codecs;
        Ok(r.displays
            .iter()
            .map(|&id| StreamParams {
                display_id: id,
                codec: codecs[0],
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 40_000,
                local_monitor: None,
                area: None,
            })
            .collect())
    }

    /// Delivers `Send` actions to `to`, returning what `to` wants to do.
    fn deliver(from: Vec<Action>, to: &mut Session) -> Vec<Action> {
        from.into_iter()
            .filter_map(|a| {
                if let Action::Send(m) = a {
                    Some(m)
                } else {
                    None
                }
            })
            .flat_map(|m| to.on_message(m, streams))
            .collect()
    }

    fn pair(a: Policy, b: Policy) -> (Session, Session) {
        let mut win = Session::new(info("win", Os::Windows), a);
        let mut mac = Session::new(info("mac", Os::MacOs), b);
        mac.on_message(win.hello(), streams);
        win.on_message(mac.hello(), streams);
        (win, mac)
    }

    #[test]
    fn symmetric_control_both_ways() {
        let (mut win, mut mac) = pair(open(), open());

        // Windows controls Mac.
        let reply = deliver(win.request_control(vec![VideoCodec::Hevc], None), &mut mac);
        assert!(reply.iter().any(|a| matches!(a, Action::StartSharing(_))));
        let started = deliver(reply, &mut win);
        assert!(matches!(started[..], [Action::StartViewing(_)]));
        assert!(matches!(
            win.controlling,
            Controlling::Active { focused: true, .. }
        ));

        // At the same time, Mac controls Windows.
        let reply = deliver(mac.request_control(vec![VideoCodec::H264], None), &mut win);
        deliver(reply, &mut mac);
        assert!(matches!(mac.controlling, Controlling::Active { .. }));
        assert!(matches!(win.sharing, Sharing::Active { .. }));

        // Hotkey toggles back to local and again to remote.
        assert!(!win.toggle_focus());
        assert!(win.toggle_focus());

        // Windows stops controlling: Mac stops sharing, Mac → Windows goes on.
        let after = deliver(win.stop_controlling(), &mut mac);
        assert_eq!(after, vec![Action::StopSharing]);
        assert_eq!(win.controlling, Controlling::Idle);
        assert!(matches!(mac.controlling, Controlling::Active { .. }));
        assert!(matches!(win.sharing, Sharing::Active { .. }));

        // Windows stops sharing: only Mac's view ends.
        let after = deliver(win.stop_sharing(), &mut mac);
        assert_eq!(after, vec![Action::StopViewing]);
        assert_eq!(mac.controlling, Controlling::Idle);
        assert_eq!(mac.sharing, Sharing::Idle);
    }

    #[test]
    fn confirmation_accept_and_decline() {
        let (mut win, mut mac) = pair(open(), Policy::default());
        let asked = deliver(win.request_control(vec![VideoCodec::H264], None), &mut mac);
        assert_eq!(asked, vec![Action::AskUser { from: "win".into() }]);

        let reply = mac.answer_request(true, streams);
        assert!(reply.iter().any(|a| matches!(a, Action::StartSharing(_))));
        deliver(reply, &mut win);
        assert!(matches!(win.controlling, Controlling::Active { .. }));

        // Second session, declined; the sharer can also end an active one.
        deliver(mac.stop_sharing(), &mut win);
        assert_eq!(win.controlling, Controlling::Idle);
        deliver(win.request_control(vec![VideoCodec::H264], None), &mut mac);
        let shown = deliver(mac.answer_request(false, streams), &mut win);
        assert_eq!(shown, vec![Action::Rejected(RejectReason::Declined)]);
    }

    /// The controller's number of monitors changed: it ends and asks again.
    #[test]
    fn an_approved_controller_may_resume_at_once() {
        let policy = Policy {
            access_code: Some("1234".into()),
            ..Policy::default()
        };
        let ask = |win: &mut Session, mac: &mut Session, code: Option<&str>| {
            let request = win.request_control(vec![VideoCodec::H264], code.map(Into::into));
            deliver(request, mac)
        };
        let asked = |a: &[Action]| matches!(a, [Action::AskUser { .. }]);
        let started = |a: &[Action]| a.iter().any(|a| matches!(a, Action::StartSharing(_)));
        let approved = || {
            let (mut win, mut mac) = pair(open(), policy.clone());
            assert!(asked(&ask(&mut win, &mut mac, Some("1234"))));
            deliver(mac.answer_request(true, streams), &mut win);
            (win, mac)
        };

        let (mut win, mut mac) = approved();
        deliver(win.stop_controlling(), &mut mac);
        assert!(started(&ask(&mut win, &mut mac, None)));

        // Ended by the person at the Mac: asks everything again.
        let (mut win, mut mac) = approved();
        deliver(mac.stop_sharing(), &mut win);
        assert!(!started(&ask(&mut win, &mut mac, Some("1234"))));

        // Rules changed meanwhile, or too late: asks again.
        let (mut win, mut mac) = approved();
        deliver(win.stop_controlling(), &mut mac);
        mac.set_policy(Policy::default());
        assert!(asked(&ask(&mut win, &mut mac, None)));
        let (mut win, mut mac) = approved();
        deliver(win.stop_controlling(), &mut mac);
        mac.resume_until_us = 1;
        assert!(asked(&ask(&mut win, &mut mac, Some("1234"))));

        // A question given up on was never an approval.
        let (mut win, mut mac) = pair(open(), Policy::default());
        ask(&mut win, &mut mac, None);
        deliver(win.stop_controlling(), &mut mac);
        assert!(asked(&ask(&mut win, &mut mac, None)));
    }

    #[test]
    fn remote_giving_up_dismisses_question() {
        let (mut win, mut mac) = pair(open(), Policy::default());
        deliver(win.request_control(vec![VideoCodec::H264], None), &mut mac);
        // The requester cancels before the user answered (real path: Requested).
        assert_eq!(win.controlling, Controlling::Requested);
        assert_eq!(
            deliver(win.stop_controlling(), &mut mac),
            vec![Action::DismissAsk]
        );
        assert_eq!(mac.sharing, Sharing::Idle);
    }

    #[test]
    fn access_code_and_disabled() {
        let code = Policy {
            access_code: Some("4321".into()),
            ..open()
        };
        let (mut win, mut mac) = pair(open(), code);
        let shown = deliver(
            deliver(win.request_control(vec![VideoCodec::H264], None), &mut mac),
            &mut win,
        );
        assert_eq!(
            shown,
            vec![Action::Rejected(RejectReason::AccessCode { wrong: false })]
        );
        let shown = deliver(
            deliver(
                win.request_control(vec![VideoCodec::H264], Some("0000".into())),
                &mut mac,
            ),
            &mut win,
        );
        assert_eq!(
            shown,
            vec![Action::Rejected(RejectReason::AccessCode { wrong: true })]
        );
        let ok = deliver(
            win.request_control(vec![VideoCodec::H264], Some("4321".into())),
            &mut mac,
        );
        assert!(ok.iter().any(|a| matches!(a, Action::StartSharing(_))));

        let (mut win, mut mac) = pair(
            open(),
            Policy {
                sharing_enabled: false,
                ..open()
            },
        );
        assert!(!mac.local.allow_control);
        let shown = deliver(
            deliver(win.request_control(vec![VideoCodec::H264], None), &mut mac),
            &mut win,
        );
        assert_eq!(shown, vec![Action::Rejected(RejectReason::Disabled)]);
    }

    #[test]
    fn wrong_codes_lock_out_even_the_right_one() {
        let code = Policy {
            access_code: Some("4321".into()),
            ..open()
        };
        let (mut win, mut mac) = pair(open(), code);
        for _ in 0..3 {
            deliver(
                win.request_control(vec![VideoCodec::H264], Some("0000".into())),
                &mut mac,
            );
            win.controlling = Controlling::Idle;
        }
        let shown = deliver(
            deliver(
                win.request_control(vec![VideoCodec::H264], Some("4321".into())),
                &mut mac,
            ),
            &mut win,
        );
        assert_eq!(
            shown,
            vec![Action::Rejected(RejectReason::AccessCode { wrong: true })]
        );
    }

    #[test]
    fn insane_accept_is_refused() {
        let (mut win, _) = pair(open(), open());
        win.request_control(vec![VideoCodec::H264], None);
        let mut s = streams(&StreamRequest {
            displays: vec![1],
            codecs: vec![VideoCodec::H264],
            extend: None,
        })
        .unwrap();
        s[0].width = 100_000;
        let out = win.on_message(Control::Accept { streams: s }, streams);
        assert_eq!(out[0], Action::Send(Control::StopViewing));
        assert_eq!(win.controlling, Controlling::Idle);
    }

    #[test]
    fn rejects_incompatible_version() {
        let mut a = Session::new(info("a", Os::Windows), open());
        let mut old = info("b", Os::MacOs);
        old.version = 0;
        old.app_version = "0.1.0".into();
        let actions = a.on_message(Control::Hello(old), streams);
        let [Action::ShowError(text)] = &actions[..] else {
            panic!("expected one ShowError, got {actions:?}");
        };
        assert!(text.contains("Atualize os dois"), "{text}");
        assert!(
            text.contains("0.1.0") && text.contains(env!("CARGO_PKG_VERSION")),
            "{text}"
        );
        assert!(a.remote.is_none());
    }

    /// A Hello from an older release may not even decode: the user still
    /// gets the "update both" message.
    #[test]
    fn undecodable_hello_asks_to_update() {
        let mut a = Session::new(info("a", Os::Windows), open());
        let actions = a.on_malformed();
        let [Action::ShowError(text)] = &actions[..] else {
            panic!("expected one ShowError, got {actions:?}");
        };
        assert!(text.contains("versão diferente"), "{text}");
        assert!(text.contains("Atualize os dois"), "{text}");
        // Once the remote has introduced itself, a bad message is no
        // version problem.
        a.on_message(Control::Hello(info("b", Os::MacOs)), streams);
        assert_eq!(a.on_malformed(), vec![]);
    }

    /// "Use my monitors as extra screens" reaches the sharer's stream
    /// chooser, also after the local user confirms.
    #[test]
    fn extend_request_reaches_the_sharer() {
        let ask = Policy::default();
        let (mut win, mut mac) = pair(open(), ask);
        let extend = tablex_proto::ExtendRequest {
            monitors: vec![
                tablex_proto::VirtualSpec {
                    width: 1920,
                    height: 1080,
                    refresh_hz: 60.0,
                    scale: 1.0,
                };
                2
            ],
            side: tablex_proto::Side::Left,
        };
        let asked = deliver(
            win.request_control_with(vec![VideoCodec::H264], None, Some(extend.clone())),
            &mut mac,
        );
        assert!(matches!(asked[..], [Action::AskUser { .. }]));
        let mut seen = None;
        let out = mac.answer_request(true, |r| {
            seen = r.extend.clone();
            streams(r)
        });
        assert_eq!(seen, Some(extend));
        assert!(out.iter().any(|a| matches!(a, Action::StartSharing(_))));
    }

    #[test]
    fn nothing_counts_before_hello() {
        let mut mac = Session::new(info("mac", Os::MacOs), open());
        let req = Control::RequestControl {
            displays: vec![1],
            codecs: vec![VideoCodec::H264],
            access_code: None,
            extend: None,
        };
        assert_eq!(mac.on_message(req.clone(), streams), vec![]);
        assert_eq!(mac.sharing, Sharing::Idle);
        let mut old = info("win", Os::Windows);
        old.version = PROTOCOL_VERSION + 1;
        let shown = mac.on_message(Control::Hello(old), streams);
        let [Action::ShowError(text)] = &shown[..] else {
            panic!("expected one ShowError, got {shown:?}");
        };
        assert!(text.contains("Atualize os dois"), "{text}");
        assert_eq!(mac.on_message(req, streams), vec![]);
    }

    #[test]
    fn stray_reject_keeps_active_session() {
        let (mut win, mut mac) = pair(open(), open());
        deliver(
            deliver(win.request_control(vec![VideoCodec::H264], None), &mut mac),
            &mut win,
        );
        assert!(matches!(win.controlling, Controlling::Active { .. }));
        let late = Control::Reject {
            reason: RejectReason::Declined,
        };
        assert_eq!(win.on_message(late, streams), vec![]);
        assert!(matches!(win.controlling, Controlling::Active { .. }));
    }

    #[test]
    fn disabling_while_asked_closes_the_question() {
        let (mut win, mut mac) = pair(open(), Policy::default());
        deliver(win.request_control(vec![VideoCodec::H264], None), &mut mac);
        let actions = mac.stop_sharing();
        assert!(actions.contains(&Action::DismissAsk));
        assert_eq!(
            deliver(actions, &mut win),
            vec![Action::Rejected(RejectReason::Declined)]
        );
    }
}
