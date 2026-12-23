//! Two peers on localhost: either one can dial, and the link behaves the same.

use bytes::Bytes;
use tablex_net::{Identity, Peer};
use tablex_proto::{
    ClipboardData, Control, InputEvent, MouseButton, Os, PROTOCOL_VERSION, PeerInfo,
};

fn hello(name: &str, os: Os) -> Control {
    Control::Hello(PeerInfo {
        version: PROTOCOL_VERSION,
        name: name.into(),
        os,
        allow_control: true,
        displays: vec![],
        app_version: "test".into(),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn both_directions_and_datagrams() {
    let a = Peer::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let b = Peer::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let (ha, hb) = (hello("win", Os::Windows), hello("mac", Os::MacOs));

    for dial_from_a in [true, false] {
        let (mut la, mut lb) = if dial_from_a {
            let addr = b.local_addr().unwrap();
            tokio::try_join!(a.connect(addr, &ha), b.accept(&hb)).unwrap()
        } else {
            let addr = a.local_addr().unwrap();
            let (lb, la) = tokio::try_join!(b.connect(addr, &hb), a.accept(&ha)).unwrap();
            (la, lb)
        };

        assert_eq!(la.recv().await.unwrap(), hb);
        assert_eq!(lb.recv().await.unwrap(), ha);
        assert_eq!(la.remote_fingerprint(), Some(b.fingerprint()));
        assert_eq!(lb.remote_fingerprint(), Some(a.fingerprint()));

        la.send(&Control::Ping { t0: 42 }).await.unwrap();
        assert_eq!(lb.recv().await.unwrap(), Control::Ping { t0: 42 });

        lb.send_datagram(Bytes::from_static(b"frame")).unwrap();
        assert_eq!(&la.recv_datagram().await.unwrap()[..], b"frame");
        la.close();
        lb.close();
    }
}

#[test]
fn identity_round_trips() {
    let id = Identity::generate().unwrap();
    let (cert, key) = id.to_der();
    let back = Identity::from_der(cert, key).unwrap();
    assert_eq!(back.fingerprint, id.fingerprint);
    assert!(Identity::from_der(vec![1, 2, 3], vec![4, 5, 6]).is_err());
}

/// `recv` inside a `select!` that keeps getting cancelled by a timer must
/// never lose or garble messages (the main loop of the app does this).
#[tokio::test(flavor = "multi_thread")]
async fn recv_survives_cancellation() {
    let a = Peer::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let b = Peer::bind(
        "127.0.0.1:0".parse().unwrap(),
        &Identity::generate().unwrap(),
    )
    .unwrap();
    let (ha, hb) = (hello("a", Os::Windows), hello("b", Os::MacOs));
    let addr = b.local_addr().unwrap();
    let (mut la, mut lb) = tokio::try_join!(a.connect(addr, &ha), b.accept(&hb)).unwrap();
    assert_eq!(la.recv().await.unwrap(), hb);
    assert_eq!(lb.recv().await.unwrap(), ha);

    const N: u64 = 2000;
    let sender = tokio::spawn(async move {
        for t0 in 0..N {
            // The queue is bounded: wait for the writer when it is full.
            while let Err(e) = la.send(&Control::Ping { t0 }).await {
                assert!(matches!(e, tablex_net::NetError::Congested), "{e}");
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        }
        la
    });
    let mut next = 0;
    let mut tick = tokio::time::interval(std::time::Duration::from_micros(50));
    while next < N {
        tokio::select! {
            _ = tick.tick() => {}
            msg = lb.recv() => {
                assert_eq!(msg.unwrap(), Control::Ping { t0: next });
                next += 1;
            }
        }
    }
    let _la = sender.await.unwrap();
}

/// Two connected peers (the endpoints must stay alive with the links).
async fn linked() -> (Peer, Peer, tablex_net::Link, tablex_net::Link) {
    let bind = || {
        Peer::bind(
            "127.0.0.1:0".parse().unwrap(),
            &Identity::generate().unwrap(),
        )
        .unwrap()
    };
    let (a, b) = (bind(), bind());
    let (ha, hb) = (hello("a", Os::Windows), hello("b", Os::MacOs));
    let addr = b.local_addr().unwrap();
    let (mut la, mut lb) = tokio::try_join!(a.connect(addr, &ha), b.accept(&hb)).unwrap();
    la.recv().await.unwrap();
    lb.recv().await.unwrap();
    (a, b, la, lb)
}

/// A big clipboard image must not hold back what is typed meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn bulk_content_does_not_block_control() {
    let (_a, _b, mut la, mut lb) = linked().await;
    lb.set_max_message(32 * 1024 * 1024);
    let image = Control::Clipboard(ClipboardData::Png(vec![7; 6 * 1024 * 1024]));
    la.send_bulk(&image).unwrap();
    for t0 in 0..50 {
        la.send(&Control::Ping { t0 }).await.unwrap();
    }
    // Every ping is there before the image, which still arrives whole.
    for t0 in 0..50 {
        assert_eq!(lb.recv().await.unwrap(), Control::Ping { t0 });
    }
    assert!(lb.recv().await.unwrap() == image);
}

/// Content over the limit costs only itself, never the connection.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_bulk_content_keeps_the_link() {
    let (_a, _b, mut la, mut lb) = linked().await;
    lb.set_max_message(1024 * 1024);
    let big = Control::Clipboard(ClipboardData::Png(vec![7; 3 * 1024 * 1024]));
    la.send_bulk(&big).unwrap();
    la.send(&Control::Ping { t0: 1 }).await.unwrap();
    assert_eq!(lb.recv().await.unwrap(), Control::Ping { t0: 1 });
    // Not queued together with the big one (only the newest is sent).
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let small = Control::Clipboard(ClipboardData::Text("ok".into()));
    la.send_bulk(&small).unwrap();
    assert_eq!(lb.recv().await.unwrap(), small);
}

/// The size limit is raised when a session starts, while the reader is
/// already waiting for the next message.
#[tokio::test(flavor = "multi_thread")]
async fn raised_limit_applies_to_the_next_message() {
    let (_a, _b, mut la, mut lb) = linked().await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    lb.set_max_message(1024 * 1024);
    // A 256x256 pointer image is just over the initial 256 KB limit.
    let cursor = Control::CursorShape {
        width: 256,
        height: 256,
        hot_x: 0,
        hot_y: 0,
        scale: 2.0,
        rgba: vec![9; 256 * 256 * 4],
    };
    la.send(&cursor).await.unwrap();
    assert!(lb.recv().await.unwrap() == cursor);
}

/// The network stalls while the mouse moves a lot: no click may be lost, and
/// each one still happens at the position the pointer had.
#[tokio::test]
async fn pointer_flood_never_costs_a_click() {
    let (_a, _b, mut la, mut lb) = linked().await;
    let at = |i: u32| {
        Control::Input(InputEvent::MouseAbs {
            display_id: 0,
            x: i as f32,
            y: 0.0,
        })
    };
    let click = |down| {
        Control::Input(InputEvent::Button {
            button: MouseButton::Left,
            down,
        })
    };
    // Single-threaded test: the writer task does not run meanwhile.
    for i in 0..20_000 {
        la.send(&at(i)).await.unwrap();
    }
    la.send(&click(true)).await.unwrap();
    la.send(&at(20_000)).await.unwrap();
    la.send(&click(false)).await.unwrap();
    let (mut last, mut clicks) = (None, vec![]);
    while clicks.len() < 2 {
        let msg = lb.recv().await.unwrap();
        if matches!(msg, Control::Input(InputEvent::Button { .. })) {
            clicks.push((last.clone(), msg));
        } else {
            last = Some(msg);
        }
    }
    let expected = [
        (Some(at(19_999)), click(true)),
        (Some(at(20_000)), click(false)),
    ];
    assert!(clicks == expected, "{clicks:?}");
}

/// An image is on its way and a text is copied after it: the text arrives
/// before the Ctrl+V typed next, and the old image never replaces it.
#[tokio::test(flavor = "multi_thread")]
async fn newer_text_beats_an_image_in_progress() {
    let (_a, _b, mut la, mut lb) = linked().await;
    lb.set_max_message(32 * 1024 * 1024);
    let image = Control::Clipboard(ClipboardData::Png(vec![7; 20 * 1024 * 1024]));
    la.send_clipboard(&image).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let text = Control::Clipboard(ClipboardData::Text("novo".into()));
    la.send_clipboard(&text).await.unwrap();
    la.send(&Control::Ping { t0: 1 }).await.unwrap();
    assert!(lb.recv().await.unwrap() == text);
    assert!(lb.recv().await.unwrap() == Control::Ping { t0: 1 });
    let after = tokio::time::timeout(std::time::Duration::from_secs(3), lb.recv()).await;
    assert!(after.is_err(), "the old image arrived");
}
