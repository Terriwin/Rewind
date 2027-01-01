//! Opt-in hardware check with generated video. Never opens a desktop or a microphone.
use crate::{
    buffer::Codec,
    capture::{self, Recorder, Source},
    encoder::{self, Backend, Route},
    mux,
};
use std::time::{Duration, Instant};

fn roundtrip(backend: Backend, codec: Codec, rate: Option<u32>) -> Result<(), &'static str> {
    let rec = Recorder::routed(
        Source::Synthetic,
        30,
        21,
        rate,
        codec,
        Route {
            backend,
            download: true,
        },
    )
    .map_err(|_| "launch")?;
    let start = Instant::now();
    loop {
        if rec.ring.lock().unwrap().stats().0 >= 2 {
            break;
        }
        if !rec.error.lock().unwrap().is_empty() {
            return Err("capture");
        }
        if start.elapsed() > Duration::from_secs(8) {
            return Err("timeout");
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    let clip = rec.clip().last(1);
    drop(rec);
    if clip.backend() != backend || clip.codec() != codec {
        return Err("metadata");
    }
    // Decode the second GOP independently. A working first keyframe alone
    // does not guarantee that seeking into an existing replay will work.
    let pixels = capture::preview(clip.clone()).map_err(|_| "seek")?;
    if pixels.len() != 480 * 270 * 3 {
        return Err("thumbnail");
    }
    let bytes = mux::encode(
        clip,
        None,
        &Default::default(),
        false,
        false,
        mux::Edit {
            leading: 2,
            trailing: 2,
            fps: 30,
            qp: 21,
            right: None,
            ..Default::default()
        },
    )
    .map_err(|_| "export")?;
    if !bytes.windows(4).any(|s| s == b"mdat") || !bytes.windows(4).any(|s| s == b"moof") {
        return Err("MP4");
    }
    Ok(())
}

pub fn run() -> i32 {
    let report = crate::compat::Report::check();
    println!(
        "Rewind {} / Windows build {} / FFmpeg {}",
        env!("CARGO_PKG_VERSION"),
        report
            .build
            .map(|b| b.to_string())
            .unwrap_or_else(|| "unknown".into()),
        report.ffmpeg.as_deref().unwrap_or("missing")
    );
    println!(
        "ddagrab={} AAC={} process_loopback={} (self only)",
        report.desktop,
        report.aac,
        report.loopback_error.is_none()
    );
    if report.ffmpeg.is_none() {
        println!("{}", report.video_warning().unwrap_or("FFmpeg missing"));
        return 2;
    }
    let devices = encoder::adapters();
    let mut passed = 0;
    let mut failed = 0;
    for backend in Backend::ALL {
        if !devices.contains(&Some(backend)) && devices.iter().any(Option::is_some) {
            println!("{}: no matching DXGI adapter", backend.label());
            continue;
        }
        for codec in Codec::ALL {
            let quality = capture::available(backend, codec, None);
            let cbr = capture::available(backend, codec, Some(12));
            let result = if quality || cbr {
                match roundtrip(backend, codec, (!quality).then_some(12)) {
                    Ok(()) => {
                        passed += 1;
                        "ok".to_owned()
                    }
                    Err(stage) => {
                        failed += 1;
                        format!("FAILED at {stage}")
                    }
                }
            } else {
                "unavailable".into()
            };
            println!(
                "{} {} quality={quality} CBR={cbr} replay={result}",
                backend.label(),
                codec.label()
            );
        }
    }
    println!("Passed={passed} failed={failed}");
    if failed > 0 {
        3
    } else if passed == 0 || !report.desktop || !report.aac {
        2
    } else {
        0
    }
}
