//! `tablex bench`: runs the real video pipeline on this machine through a
//! localhost QUIC link (capture → encode → FEC → network → reassemble →
//! decode) and reports per-stage latency. Same command on every OS.
//!
//! `--session` runs the app's own session between two local peers instead
//! (test pattern; only `--seconds` applies).
//!
//! Usage: tablex bench [--session] [--synthetic] [--seconds N] [--codec hevc|h264] [--scale F] [--fec PCT] [--loss PCT]

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use bytes::Bytes;
use tablex_net::fec::{FrameMeta, Output, Reassembler, Sharder};
use tablex_net::{Identity, Peer};
use tablex_proto::clock::now_us;
use tablex_proto::video::flags;
use tablex_proto::{Control, Os, PROTOCOL_VERSION, PeerInfo, StreamParams, VideoCodec};

struct Opts {
    seconds: u64,
    codec: VideoCodec,
    scale: f32,
    fec: usize,
    loss: u32,
    synthetic: bool,
    session: bool,
    fps: Option<u32>,
}

fn parse(args: &[String]) -> anyhow::Result<Opts> {
    let mut o = Opts {
        seconds: 10,
        codec: VideoCodec::Hevc,
        scale: 1.0,
        fec: 20,
        loss: 0,
        synthetic: false,
        session: false,
        fps: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().context(format!("missing value for {a}"));
        match a.as_str() {
            "--fps" => o.fps = Some(val()?.parse()?),
            "--synthetic" => o.synthetic = true,
            "--session" => o.session = true,
            "--seconds" => o.seconds = val()?.parse()?,
            "--scale" => o.scale = val()?.parse()?,
            "--fec" => o.fec = val()?.parse()?,
            "--loss" => o.loss = val()?.parse()?,
            "--codec" => {
                o.codec = match val()?.as_str() {
                    "h264" => VideoCodec::H264,
                    "hevc" | "h265" => VideoCodec::Hevc,
                    c => bail!("unknown codec {c}"),
                }
            }
            other => bail!("unknown option {other}"),
        }
    }
    Ok(o)
}

#[derive(Default)]
struct Samples {
    encode: Vec<u64>,
    handoff: Vec<u64>,
    network: Vec<u64>,
    decode: Vec<u64>,
    total: Vec<u64>,
    bytes: u64,
    keyframes: u32,
    lost: u32,
    dropped_by_encoder: u32,
    skipped_busy: u32,
}

fn pct(v: &mut [u64], p: f64) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_unstable();
    let i = ((v.len() - 1) as f64 * p).round() as usize;
    v[i] as f64 / 1000.0
}

/// Pseudo-random loss without pulling in a RNG crate.
fn lose(seq: &mut u64, loss_pct: u32) -> bool {
    *seq ^= *seq << 13;
    *seq ^= *seq >> 7;
    *seq ^= *seq << 17;
    (*seq % 100) < loss_pct as u64
}

pub fn run(args: &[String]) -> anyhow::Result<()> {
    tracing::info!("starting bench");
    let opts = parse(args)?;
    if opts.session {
        let o = crate::loopback::run(Duration::from_secs(opts.seconds))
            .map_err(|e| anyhow::anyhow!(e))?;
        println!(
            "session: first frame {:.0} ms, {:.0} fps, capture->screen p50 {:.1} ms p95 {:.1} ms, lost {}; reconnected",
            o.first_frame_ms, o.fps, o.p50_ms, o.p95_ms, o.lost
        );
        return Ok(());
    }
    let rt = tokio::runtime::Runtime::new()?;

    let mut capturer = if opts.synthetic {
        tablex_capture::test_pattern().context("no synthetic source on this OS yet")?
    } else {
        tablex_capture::platform()?
    };
    let display = capturer
        .displays()?
        .into_iter()
        .find(|d| d.primary)
        .context("no display found")?;
    let even = |v: f32| ((v * opts.scale) as u32) & !1;
    let params = StreamParams {
        display_id: display.id,
        codec: opts.codec,
        width: even(display.width as f32),
        height: even(display.height as f32),
        fps: opts.fps.unwrap_or(display.refresh_hz.round() as u32),
        bitrate_kbps: 50_000,
        local_monitor: None,
        area: None,
    };
    println!(
        "display {} {}x{} @{:.0}Hz -> stream {}x{} {:?} @{}fps, FEC {}%, simulated loss {}%",
        display.name,
        display.width,
        display.height,
        display.refresh_hz,
        params.width,
        params.height,
        params.codec,
        params.fps,
        opts.fec,
        opts.loss
    );

    // Two peers on localhost, exactly like two machines.
    let hello = Control::Hello(PeerInfo {
        version: PROTOCOL_VERSION,
        name: "bench".into(),
        os: Os::current(),
        allow_control: true,
        displays: vec![],
        app_version: env!("CARGO_PKG_VERSION").into(),
    });
    let (tx_link, rx_link) = rt.block_on(async {
        let a = Peer::bind("127.0.0.1:0".parse().unwrap(), &Identity::generate()?)?;
        let b = Peer::bind("127.0.0.1:0".parse().unwrap(), &Identity::generate()?)?;
        let addr = b.local_addr()?;
        let links = tokio::try_join!(a.connect(addr, &hello), b.accept(&hello))?;
        // Keep endpoints alive for the whole run.
        std::mem::forget((a, b));
        anyhow::Ok(links)
    })?;
    let max_dgram = tx_link.max_datagram().unwrap_or(1200).min(1200);
    let sender = tx_link.datagrams();
    let receiver = rx_link.datagrams();

    let samples = Arc::new(Mutex::new(Samples::default()));

    // Capture → encode: capacity 1, a frame that arrives while the encoder is
    // busy is skipped instead of queued (queuing adds latency).
    let (frame_tx, frame_rx) = mpsc::sync_channel::<tablex_capture::GpuFrame>(1);
    let s = samples.clone();
    capturer.start(
        &params,
        Box::new(move |frame| {
            if frame_tx.try_send(frame).is_err() {
                s.lock().unwrap().skipped_busy += 1;
            }
        }),
    )?;

    // Encode + shard + send.
    let s = samples.clone();
    let enc_params = params.clone();
    let fec = opts.fec;
    let loss = opts.loss;
    let encode_thread = std::thread::spawn(move || -> anyhow::Result<()> {
        let mut encoder = tablex_codec::encoder(&enc_params)?;
        let mut sharder = Sharder::new(max_dgram, fec);
        let mut frame_id = 0u32;
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let mut first = true;
        let warmup_until = now_us() + 1_000_000;
        while let Ok(frame) = frame_rx.recv() {
            let handoff = now_us() - frame.capture_us;
            let outputs = encoder.encode(frame, first)?;
            if outputs.is_empty() {
                s.lock().unwrap().dropped_by_encoder += 1;
                continue;
            }
            first = false;
            let encoded_at = now_us();
            for encoded in outputs {
                // Late outputs carry their own capture time.
                let captured = encoded.capture_us;
                let meta = FrameMeta {
                    stream_id: 0,
                    flags: if encoded.keyframe { flags::KEYFRAME } else { 0 },
                    frame_id,
                    capture_us: captured,
                    encode_us: 0,
                };
                frame_id = frame_id.wrapping_add(1);
                for d in sharder.shard(&meta, &encoded.data) {
                    if loss > 0 && lose(&mut rng, loss) {
                        continue;
                    }
                    let _ = sender.send(d);
                }
                if captured < warmup_until {
                    continue;
                }
                let mut st = s.lock().unwrap();
                st.encode.push(encoded_at - captured);
                st.handoff.push(handoff);
                st.bytes += encoded.data.len() as u64;
                st.keyframes += encoded.keyframe as u32;
            }
        }
        Ok(())
    });

    // Receive + reassemble + decode.
    let s = samples.clone();
    let dec_params = params.clone();
    let deadline = Instant::now() + Duration::from_secs(opts.seconds);
    rt.block_on(async move {
        let mut reasm = Reassembler::default();
        let mut decoder = tablex_codec::decoder(&dec_params)?;
        let mut need_key = false;
        let warmup_until = now_us() + 1_000_000;
        while Instant::now() < deadline {
            let d: Bytes =
                match tokio::time::timeout(Duration::from_millis(500), receiver.recv()).await {
                    Ok(r) => r?,
                    Err(_) => continue, // static screen: nothing to send
                };
            for out in reasm.push(&d) {
                match out {
                    Output::Lost { frames } => {
                        s.lock().unwrap().lost += frames;
                        need_key = true;
                    }
                    Output::Frame(f) => {
                        if need_key && !f.keyframe {
                            continue;
                        }
                        need_key = false;
                        let received = now_us();
                        if let Some(_frame) = decoder.decode(&f.data, f.capture_us)? {
                            let decoded = now_us();
                            if f.capture_us < warmup_until {
                                continue;
                            }
                            let mut st = s.lock().unwrap();
                            st.network.push(received.saturating_sub(f.capture_us));
                            st.decode.push(decoded - received);
                            st.total.push(decoded.saturating_sub(f.capture_us));
                        }
                    }
                }
            }
        }
        anyhow::Ok(())
    })?;

    capturer.stop();
    drop(capturer);
    let _ = encode_thread.join();

    let mut st = samples.lock().unwrap();
    let n = st.total.len();
    let mut net: Vec<u64> = st
        .network
        .iter()
        .zip(&st.encode)
        .map(|(n, e)| n.saturating_sub(*e))
        .collect();
    println!(
        "\nframes decoded: {n} in {}s ({:.1} fps with changes)",
        opts.seconds,
        n as f64 / opts.seconds as f64
    );
    println!(
        "keyframes: {}, lost: {}, dropped by encoder: {}, skipped (encoder busy): {}",
        st.keyframes, st.lost, st.dropped_by_encoder, st.skipped_busy
    );
    println!(
        "bitrate: {:.1} Mbit/s, avg frame {:.1} KB",
        st.bytes as f64 * 8.0 / opts.seconds as f64 / 1e6,
        st.bytes as f64 / st.encode.len().max(1) as f64 / 1024.0
    );
    println!("\nlatency (ms)            p50     p95     p99     max");
    let line = |name: &str, v: &mut Vec<u64>| {
        println!(
            "{name:<20} {:>7.2} {:>7.2} {:>7.2} {:>7.2}",
            pct(v, 0.5),
            pct(v, 0.95),
            pct(v, 0.99),
            pct(v, 1.0)
        );
    };
    line("capture->encoder", &mut st.handoff);
    line("capture+encode", &mut st.encode);
    line("fec+network", &mut net);
    line("decode", &mut st.decode);
    line("TOTAL (no present)", &mut st.total);
    if n == 0 {
        println!(
            "\nno frames: move a window or play a video during the bench (only changed frames are sent)"
        );
    }
    Ok(())
}
