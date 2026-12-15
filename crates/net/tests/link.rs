//! Two peers on localhost: either one can dial, and the link behaves the same.

use bytes::Bytes;
use tablex_net::{Identity, Peer};
use tablex_proto::{Control, Os, PROTOCOL_VERSION, PeerInfo};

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
