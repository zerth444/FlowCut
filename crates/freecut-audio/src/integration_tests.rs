//! Studio R7 production Consumer and FFmpeg graph, no CPAL device.
#![allow(clippy::unwrap_used)]
use crate::{Consumer, SourceRequest, Transport};
use freecut_core::{
    Asset, AssetKind, Document, TrackKind,
    animation::{Ease, Property},
    audio::{self, AudioClipPlan, GainDb, Stereo},
    new_id,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

fn wav(path: &Path, n: usize, f: impl Fn(usize) -> [i16; 2]) {
    let len = n as u32 * 4;
    let mut b = Vec::with_capacity(len as usize + 44);
    b.extend(b"RIFF");
    b.extend((len + 36).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16_u32.to_le_bytes());
    b.extend(1_u16.to_le_bytes());
    b.extend(2_u16.to_le_bytes());
    b.extend(48_000_u32.to_le_bytes());
    b.extend(192_000_u32.to_le_bytes());
    b.extend(4_u16.to_le_bytes());
    b.extend(16_u16.to_le_bytes());
    b.extend(b"data");
    b.extend(len.to_le_bytes());
    for i in 0..n {
        for s in f(i) {
            b.extend(s.to_le_bytes());
        }
    }
    fs::write(path, b).unwrap();
}
fn fixture() -> PathBuf {
    let p = std::env::var_os("FLOWCUT_QA_DIR")
        .map_or_else(std::env::temp_dir, PathBuf::from)
        .join(format!("fc-r7-{}", new_id()));
    fs::create_dir(&p).unwrap();
    p.join("stereo.wav")
}
fn doc(path: &Path) -> Document {
    let mut d = Document::new_empty();
    let mut a = Asset::new(AssetKind::Audio, path.to_owned());
    a.duration = 6.0;
    a.has_audio = true;
    let id = a.id;
    d.assets.push(a);
    let mut c = d.make_clip(id).unwrap();
    c.track_start = 0.013_014;
    c.source_in = 0.083_23;
    c.source_duration = 0.981_3;
    c.audio_fade = freecut_core::Fade::with(0.017);
    c.volume = 0.0;
    c.animation
        .put(Property::Volume, 150, [0.72, 0.], Ease::Linear)
        .unwrap();
    c.animation
        .put(Property::Volume, 330, [1.0, 0.], Ease::Linear)
        .unwrap();
    c.normalize_gain = GainDb::from_centidb(150);
    let t = d
        .timeline
        .tracks
        .iter_mut()
        .find(|t| t.kind == TrackKind::Audio)
        .unwrap();
    t.audio_gain = GainDb::from_centidb(-200);
    t.clips.push(c);
    d.timeline.master_gain = GainDb::from_centidb(100);
    d
}
fn sources(d: &Document) -> Vec<SourceRequest> {
    d.timeline
        .tracks
        .iter()
        .enumerate()
        .flat_map(|(meter, t)| {
            t.clips.iter().filter_map(move |c| {
                let plan = AudioClipPlan::audible(t, c)?;
                Some(SourceRequest {
                    path: d.asset(plan.asset)?.path.clone(),
                    plan,
                    meter,
                })
            })
        })
        .collect()
}
fn read(c: &mut Consumer, n: usize) -> Vec<Stereo> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        if let Some(p) = c.read() {
            out.push(p);
        } else {
            assert!(Instant::now() < deadline, "timeout at {}/{n}", out.len());
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    out
}
fn difference(a: &[Stereo], b: &[Stereo]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .flat_map(|(l, r)| [(l[0] - r[0]).abs(), (l[1] - r[1]).abs()])
        .fold(0., f32::max)
}

#[test]
fn real_pcm_clock_gain_rapid_seek_and_rates() {
    let path = fixture();
    wav(&path, 96_000, |i| {
        [
            ((i * 31 % 509) as i16 - 254) * 36,
            ((i * 13 % 487) as i16 - 243) * 21,
        ]
    });
    let d = doc(&path);
    let no = AtomicBool::new(false);
    let raw = freecut_media::audio::export_pcm(&d, false, true, &no).unwrap();
    let copyts = freecut_media::audio::export_pcm(&d, true, true, &no).unwrap();
    assert!(difference(&raw, &copyts) < 1e-6);
    assert!(raw[..3700].iter().all(|p| p == &[0.0; 2]));
    let master = d.timeline.master_gain;
    let (t, mut c) = Transport::headless(48_000);
    let n = raw.len();
    t.start(0, n as u64, sources(&d), master);
    let error = difference(&raw, &read(&mut c, n));
    assert!(error < 0.000_002, "production PCM vs graph: {error}");
    assert_eq!(t.cursor(), n as u64);
    assert!(c.read().is_none());
    t.start(3000, n as u64, sources(&d), master);
    let _ = read(&mut c, 111);
    t.pause();
    assert!(c.read().is_none());
    let old = t.cursor();
    std::thread::sleep(Duration::from_millis(15));
    assert_eq!(t.cursor(), old);
    t.start(7500, n as u64, sources(&d), master);
    t.start(9111, n as u64, sources(&d), master);
    assert!(difference(&read(&mut c, 4507), &raw[9111..13618]) < 0.000_002);
    for rate in [44_100_u32, 96_000] {
        let (t, mut c) = Transport::headless(rate);
        let first = 9111_u64;
        let len = 4802_u64;
        t.start(first, first + len, sources(&d), master);
        let num = (len * u64::from(rate)).div_ceil(u64::from(audio::RATE));
        let out = read(&mut c, num as usize);
        assert_eq!(t.cursor(), first + len);
        assert!(c.read().is_none());
        assert!((out[0][0] - raw[first as usize][0]).abs() < 0.000_002);
    }
    eprintln!("R7 transport exact {n} frames, max error {error}");
}

#[test]
fn atempo_stereo_same_on_export_and_live_from_same_start() {
    let path = fixture();
    wav(&path, 4 * 48_000, |n| {
        let k = n as f64 * std::f64::consts::TAU / 48_000.;
        [
            ((440. * k).sin() * 8200.) as i16,
            ((880. * k).sin() * 6400.) as i16,
        ]
    });
    let mut d = doc(&path);
    let no = AtomicBool::new(false);
    let master = d.timeline.master_gain;
    let magnitude = |x: &[Stereo], hz: f64, ch: usize| {
        let q = std::f64::consts::TAU * hz / 48_000.;
        let (r, i) = x.iter().enumerate().fold((0., 0.), |(r, i), (n, p)| {
            let (s, c) = (n as f64 * q).sin_cos();
            (r + c * f64::from(p[ch]), i + s * f64::from(p[ch]))
        });
        r.hypot(i) / x.len() as f64
    };
    for speed in [0.5, 1.6, 2.0] {
        let c = d
            .timeline
            .tracks
            .iter_mut()
            .find_map(|t| t.clips.first_mut())
            .unwrap();
        c.speed = speed;
        c.source_duration = 2.25;
        c.track_start = 0.05;
        c.animation.volume = Default::default();
        c.volume = 0.82;
        let expected = freecut_media::audio::export_pcm(&d, true, true, &no).unwrap();
        let (t, mut c) = Transport::headless(48_000);
        t.start(0, expected.len() as u64, sources(&d), master);
        let observed = read(&mut c, expected.len());
        assert!(
            difference(&expected, &observed) < 0.000_002,
            "speed {speed}"
        );
        assert!(observed[..2400].iter().all(|p| p == &[0.0; 2]));
        let middle = &observed[12_000..21_600];
        assert!(magnitude(middle, 440., 0) > magnitude(middle, 880., 0) * 25.);
        assert!(magnitude(middle, 880., 1) > magnitude(middle, 440., 1) * 25.);
        t.start(audio::at(0.53), expected.len() as u64, sources(&d), master);
        let seek = read(&mut c, 9600);
        // Post-seek atempo window can choose a different waveform phase.
        assert!(magnitude(&seek, 440., 0) > 0.04 && magnitude(&seek, 880., 1) > 0.03);
    }
}

#[test]
fn real_loudness_and_source_identity_invalidation() {
    let path = fixture();
    let signal = |gain: f64| {
        move |i: usize| {
            let t = i as f64 / 48_000.;
            let s =
                gain * (0.65 + 0.35 * (t * 5.4).cos()) * (t * 440. * std::f64::consts::TAU).sin();
            [s as i16, (s * 0.76) as i16]
        }
    };
    wav(&path, 6 * 48_000, signal(2600.0));
    let mut d = doc(&path);
    let tr = d
        .timeline
        .tracks
        .iter_mut()
        .find(|t| t.kind == TrackKind::Audio)
        .unwrap();
    tr.clips[0].source_duration = 5.0;
    tr.clips[0].source_in = 0.0;
    let p = AudioClipPlan::for_clip(tr, &tr.clips[0]).unwrap();
    let w = p.window(p.first).unwrap();
    let no = AtomicBool::new(false);
    let q = freecut_media::audio::measure(&path, w, &no).unwrap();
    assert!(freecut_media::audio::measure(&path, w, &no).unwrap().cached);
    wav(&path, 6 * 48_000, signal(5200.0));
    let a = freecut_media::audio::measure(&path, w, &no).unwrap();
    assert!(!a.cached && a.fingerprint != q.fingerprint);
    assert!((a.loudness.integrated - q.loudness.integrated - 6.02).abs() < 0.35);
    assert!((a.loudness.true_peak - q.loudness.true_peak - 6.02).abs() < 0.35);
    let g = audio::advise(q.loudness, -16.).unwrap();
    assert!(g.gain.db() > 0.0 && g.predicted_peak <= -1.10);
}
