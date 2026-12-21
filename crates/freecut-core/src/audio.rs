//! One sample-clock and envelope contract for live and exported stereo PCM.
use crate::{
    Clip, Fade, Id, Track,
    animation::{Curve, source_clock_ms},
    fade_gain,
};
use serde::{Deserialize, Serialize};

pub const RATE: u32 = 48000;
pub const SAMPLE: f64 = 1.0 / 48000.0;
pub type Stereo = [f32; 2];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GainDb(i16);
impl GainDb {
    pub const MIN: i16 = -6000;
    pub const MAX: i16 = 1200;
    pub fn from_centidb(value: i16) -> Self {
        Self(value.clamp(Self::MIN, Self::MAX))
    }
    pub fn from_db(value: f64) -> Option<Self> {
        value
            .is_finite()
            .then(|| Self::from_centidb((value * 100.).round() as i16))
    }
    pub fn centidb(self) -> i16 {
        self.0
    }
    pub fn db(self) -> f64 {
        f64::from(self.0) / 100.
    }
    pub fn linear(self) -> f64 {
        10.0_f64.powf(self.db() / 20.)
    }
    pub fn is_unity(&self) -> bool {
        self.0 == 0
    }
    pub fn valid(self) -> bool {
        (Self::MIN..=Self::MAX).contains(&self.0)
    }
}

/// First discrete sample whose timestamp is within a half-open interval.
pub fn at(seconds: f64) -> u64 {
    if seconds.is_finite() {
        ((seconds * f64::from(RATE)) - 1e-7).ceil().max(0.0) as u64
    } else {
        0
    }
}
pub fn time(sample: u64) -> f64 {
    sample as f64 * SAMPLE
}
pub fn peak_dbfs(peak: f32) -> Option<f32> {
    (peak.is_finite() && peak > 0.0).then(|| 20.0 * peak.log10())
}

#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub base: f64,
    pub volume: Curve,
    pub fade_in: Fade,
    pub fade_out: Fade,
    pub gain: GainDb,
    pub track_gain: GainDb,
}
impl Envelope {
    pub fn eligible(clip: &Clip) -> bool {
        let keys = clip.animation.volume.keys();
        if keys.is_empty() {
            clip.volume > 0.
        } else {
            keys.iter().any(|k| k.value[0] > 0.)
        }
    }
    pub fn volume_at(&self, source_ms: f64, hint: &mut usize) -> f64 {
        if self.base == 0.0
            && self
                .volume
                .keys()
                .first()
                .is_some_and(|p| source_ms < p.source_ms as f64)
        {
            return 0.0;
        }
        self.volume
            .evaluate_with_hint(source_ms, hint)
            .map_or(self.base, |a| a[0])
    }
    pub fn constant_gain(&self) -> f64 {
        self.gain.linear() * self.track_gain.linear()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClipPlan {
    pub clip: Id,
    pub track: Id,
    pub asset: Id,
    pub first: u64,
    pub end: u64,
    pub track_start: f64,
    pub source_in: f64,
    pub duration: f64,
    pub speed: f64,
    pub envelope: Envelope,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecodeWindow {
    /// Raw clip-local timeline segment, before user gain/fades.
    pub first: u64,
    pub frames: u64,
    /// Requested position in the original source's common media timeline.
    pub source_start: f64,
    pub source_end: f64,
    /// Warm atempo on up to 250 ms of already elapsed clip, never before its
    /// editable in-point. Skip this many *output* samples after atempo.
    pub preroll: u64,
    pub speed: f64,
}
impl ClipPlan {
    pub fn audible(track: &Track, clip: &Clip) -> Option<Self> {
        track
            .plays_audio(clip)
            .then(|| Self::for_clip(track, clip))
            .flatten()
    }
    /// The same section can be measured before gain, even when muted.
    pub fn for_clip(track: &Track, clip: &Clip) -> Option<Self> {
        let duration = clip.duration();
        if !clip.track_start.is_finite()
            || !clip.source_in.is_finite()
            || !duration.is_finite()
            || !(0.25..=4.0).contains(&clip.speed)
        {
            return None;
        }
        let first = at(clip.track_start);
        let end = at(clip.track_start + duration);
        (end > first).then(|| Self {
            clip: clip.id,
            track: track.id,
            asset: clip.asset_id,
            first,
            end,
            track_start: clip.track_start,
            source_in: clip.source_in,
            duration,
            speed: clip.speed,
            envelope: Envelope {
                base: clip.volume,
                volume: clip.animation.volume.clone(),
                fade_in: clip.audio_fade,
                fade_out: clip.audio_fade_out,
                gain: clip.normalize_gain,
                track_gain: track.audio_gain,
            },
        })
    }
    pub fn frames(&self) -> u64 {
        self.end.saturating_sub(self.first)
    }
    pub fn local_at(&self, sample: u64) -> f64 {
        (time(sample) - self.track_start).max(0.)
    }
    pub fn source_at(&self, sample: u64) -> f64 {
        self.source_in + self.local_at(sample) * self.speed
    }
    pub fn gain_at(&self, sample: u64, constant: f64, hint: &mut usize) -> f32 {
        if sample < self.first || sample >= self.end {
            return 0.0;
        }
        let local = self.local_at(sample);
        let v = self
            .envelope
            .volume_at(source_clock_ms(self.source_in, local, self.speed), hint);
        let fades = fade_gain(
            self.envelope.fade_in,
            self.envelope.fade_out,
            self.duration,
            local,
        );
        (constant * v * fades) as f32
    }
    pub fn window(&self, from: u64) -> Option<DecodeWindow> {
        let first = from.max(self.first);
        if first >= self.end {
            return None;
        }
        let warm = if self.speed == 1.0 {
            0
        } else {
            (first - self.first).min(u64::from(RATE) / 4)
        };
        Some(DecodeWindow {
            first,
            frames: self.end - first,
            source_start: self.source_at(first - warm),
            source_end: self.source_in + self.duration * self.speed,
            preroll: warm,
            speed: self.speed,
        })
    }
}
pub use ClipPlan as AudioClipPlan;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    pub integrated: f64,
    pub true_peak: f64,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SuggestedGain {
    pub gain: GainDb,
    pub target: f64,
    pub predicted_lufs: f64,
    pub predicted_peak: f64,
    pub limited: bool,
}
pub fn advise(input: Loudness, target: f64) -> Option<SuggestedGain> {
    if !input.integrated.is_finite()
        || !input.true_peak.is_finite()
        || !target.is_finite()
        || !(-90.0..=10.0).contains(&input.integrated)
        || !(-120.0..=12.0).contains(&input.true_peak)
        || !(-30.0..=-10.0).contains(&target)
    {
        return None;
    }
    let ideal = target - input.integrated;
    // Include a small reserve for final rounding/resampling. This controls the
    // clip alone before mix; concurrent sources can still overload the master.
    let peak_max = -1.10 - input.true_peak;
    let db = ideal.min(12.0).min(peak_max);
    let gain = GainDb::from_centidb((db * 100.).floor() as i16);
    Some(SuggestedGain {
        gain,
        target,
        predicted_lufs: input.integrated + gain.db(),
        predicted_peak: input.true_peak + gain.db(),
        limited: (ideal - gain.db()) > 0.04,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{
        TrackKind,
        animation::{Ease, Property},
    };
    #[test]
    fn sample_clock_is_half_open_nonframe_offset_and_zero_before_first_positive_key() {
        let mut clip = Clip::new(crate::new_id());
        clip.track_start = 0.350_01;
        clip.source_in = 1.575_01;
        clip.source_duration = 0.458_0;
        clip.volume = 0.0;
        clip.animation
            .put(Property::Volume, 1680, [1.0, 0.0], Ease::Linear)
            .unwrap();
        let t = Track::new("voice", TrackKind::Audio);
        let p = ClipPlan::audible(&t, &clip).unwrap();
        assert_eq!(p.first, 16_801);
        assert!(time(p.end) >= clip.end() && time(p.end - 1) < clip.end());
        assert!(p.source_at(p.first) > clip.source_in);
        assert_eq!(p.gain_at(p.first, 1., &mut 0), 0.);
        assert_eq!(p.gain_at(at(0.60), 1., &mut 0), 1.);
        assert_eq!(p.gain_at(p.end, 1., &mut 0), 0.);
        assert_eq!(p.window(p.first + 17).unwrap().first, p.first + 17);
    }
    #[test]
    fn limited_gain_does_not_claim_unreachable_loudness() {
        let g = advise(
            Loudness {
                integrated: -31.53,
                true_peak: -1.75,
            },
            -16.,
        )
        .unwrap();
        assert!(g.limited && g.predicted_peak <= -1.10 && g.predicted_lufs < -25.);
        assert!(
            advise(
                Loudness {
                    integrated: f64::NEG_INFINITY,
                    true_peak: -44.
                },
                -16.
            )
            .is_none()
        );
    }
}
