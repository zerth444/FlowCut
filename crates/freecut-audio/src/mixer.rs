//! The production 48 kHz stereo mix, also exercised without a device.
use freecut_core::audio::{self, AudioClipPlan, GainDb, Stereo};

pub const BLOCK: usize = 1024;
pub const METERS: usize = 32;

pub struct Layer<'a> {
    pub plan: &'a AudioClipPlan,
    /// Timeline position of pcm[0], already decoded with the plan's clock.
    pub first: u64,
    pub pcm: &'a [Stereo],
    /// Slot in timeline order. Larger projects still mix unmetered slots.
    pub meter: usize,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Peaks {
    /// Per-track stereo sum measured after track gain, before master.
    pub tracks: [Stereo; METERS],
    /// Sample peaks before the sole output clamp (not oversampled dBTP).
    pub master: Stereo,
    pub overload: bool,
}
impl Default for Peaks {
    fn default() -> Self {
        Self {
            tracks: [[0.0; 2]; METERS],
            master: [0.; 2],
            overload: false,
        }
    }
}
pub struct Mixer {
    track: Vec<Vec<Stereo>>,
    used: [bool; METERS],
}
impl Default for Mixer {
    fn default() -> Self {
        Self {
            track: (0..METERS).map(|_| vec![[0.0; 2]; BLOCK]).collect(),
            used: [false; METERS],
        }
    }
}
impl Mixer {
    /// Reused scratch, no allocation/lock in the sample loop. Per-track
    /// telemetry measures overlap as a sum; only the final sample is clipped.
    pub fn render(
        &mut self,
        start: u64,
        layers: &[Layer<'_>],
        master: GainDb,
        data: &mut [Stereo],
    ) -> Peaks {
        self.render_inner(start, layers, master, data, true)
    }
    /// The exact same engine for independent raw PCM peak/phase tests.
    pub fn before_clamp(
        &mut self,
        start: u64,
        layers: &[Layer<'_>],
        master: GainDb,
        data: &mut [Stereo],
    ) -> Peaks {
        self.render_inner(start, layers, master, data, false)
    }
    fn render_inner(
        &mut self,
        start: u64,
        layers: &[Layer<'_>],
        master: GainDb,
        data: &mut [Stereo],
        clamp: bool,
    ) -> Peaks {
        debug_assert!(data.len() <= BLOCK);
        data.fill([0.; 2]);
        let num = data.len().min(BLOCK);
        self.used.fill(false);
        let end = start.saturating_add(num as u64);
        for layer in layers {
            let Layer {
                plan,
                first,
                pcm,
                meter,
            } = layer;
            let a = start.max(*first).max(plan.first);
            let b = end
                .min(first.saturating_add(pcm.len() as u64))
                .min(plan.end);
            if b <= a {
                continue;
            }
            let dest = if let Some(track) = self.track.get_mut(*meter) {
                if !self.used[*meter] {
                    self.used[*meter] = true;
                    track[..num].fill([0.; 2]);
                }
                &mut *track
            } else {
                &mut *data
            };
            let constant = plan.envelope.gain.linear();
            let track_factor = if *meter < METERS {
                1.0
            } else {
                plan.envelope.track_gain.linear() as f32
            };
            let mut hint = 0;
            for n in a..b {
                let x = pcm[(n - first) as usize];
                let k = plan.gain_at(n, constant, &mut hint) * track_factor;
                let f = &mut dest[(n - start) as usize];
                f[0] += x[0] * k;
                f[1] += x[1] * k;
            }
        }
        let mut peak = Peaks::default();
        for (slot, &used) in self.used.iter().enumerate() {
            if !used {
                continue;
            }
            let track_gain = layers
                .iter()
                .find(|p| p.meter == slot)
                .map_or(1., |p| p.plan.envelope.track_gain.linear() as f32);
            for (dst, raw) in data.iter_mut().zip(&self.track[slot][..num]) {
                let [l, r] = [raw[0] * track_gain, raw[1] * track_gain];
                peak.tracks[slot][0] = peak.tracks[slot][0].max(l.abs());
                peak.tracks[slot][1] = peak.tracks[slot][1].max(r.abs());
                dst[0] += l;
                dst[1] += r;
            }
        }
        let master = master.linear() as f32;
        for f in data.iter_mut() {
            for (channel, s) in f.iter_mut().enumerate() {
                let mixed = *s * master;
                peak.master[channel] = peak.master[channel].max(mixed.abs());
                peak.overload |= mixed.abs() > 1.0;
                *s = if clamp { mixed.clamp(-1.0, 1.0) } else { mixed };
            }
        }
        peak
    }
}

#[derive(Debug, Clone)]
pub struct MeterSnapshot {
    pub tracks: [Stereo; METERS],
    pub track_holds: [Stereo; METERS],
    pub master: Stereo,
    pub master_hold: Stereo,
    pub overload: bool,
    pub available: bool,
}
impl Default for MeterSnapshot {
    fn default() -> Self {
        Self {
            tracks: [[0.; 2]; METERS],
            track_holds: [[0.; 2]; METERS],
            master: [0.; 2],
            master_hold: [0.; 2],
            overload: false,
            available: false,
        }
    }
}

/// Measured, sample-clock-based peak/hold for both native playback and
/// synthetic offscreen proof. There is no fake injected "meter number".
pub struct MeterClock {
    peak: MeterSnapshot,
    track_until: [[u64; 2]; METERS],
    master_until: [u64; 2],
    clip_until: u64,
}
impl Default for MeterClock {
    fn default() -> Self {
        Self {
            peak: MeterSnapshot::default(),
            track_until: [[0; 2]; METERS],
            master_until: [0; 2],
            clip_until: 0,
        }
    }
}
impl MeterClock {
    pub fn observe(&mut self, at: u64, x: Peaks) -> &MeterSnapshot {
        let hold = u64::from(audio::RATE) * 3 / 4;
        let update = |peak: f32, out: &mut f32, limit: &mut u64| {
            if peak >= *out || at >= *limit {
                *out = peak;
                *limit = at + hold;
            }
        };
        self.peak.tracks = x.tracks;
        for i in 0..METERS {
            for ch in 0..2 {
                update(
                    x.tracks[i][ch],
                    &mut self.peak.track_holds[i][ch],
                    &mut self.track_until[i][ch],
                );
            }
        }
        self.peak.master = x.master;
        for ch in 0..2 {
            update(
                x.master[ch],
                &mut self.peak.master_hold[ch],
                &mut self.master_until[ch],
            );
        }
        if x.overload {
            self.clip_until = at + u64::from(audio::RATE);
        }
        self.peak.overload = at < self.clip_until;
        self.peak.available = true;
        &self.peak
    }
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use freecut_core::{Clip, Track, TrackKind, new_id};
    #[test]
    fn overlaps_are_detected_before_clamp_and_hold_has_real_clock() {
        let mut c = Clip::new(new_id());
        c.source_duration = 1.0;
        c.track_start = 0.000_01;
        let t = Track::new("tone", TrackKind::Audio);
        let plan = AudioClipPlan::audible(&t, &c).unwrap();
        let x = [[0.75, -0.40]; 16];
        let layers = [
            Layer {
                plan: &plan,
                first: 1,
                pcm: &x,
                meter: 0,
            },
            Layer {
                plan: &plan,
                first: 1,
                pcm: &x,
                meter: 0,
            },
        ];
        let mut output = [[0.; 2]; 10];
        let measured = Mixer::default().render(0, &layers, GainDb::default(), &mut output);
        assert_eq!(output[0], [0.; 2]);
        assert_eq!(output[1], [1., -0.8]);
        assert_eq!(measured.tracks[0], [1.5, 0.8]);
        assert_eq!(measured.master, [1.5, 0.8]);
        assert!(measured.overload);
        let mut meter = MeterClock::default();
        assert!(meter.observe(10, measured).overload);
        let peak = meter.observe(4800, Peaks::default());
        assert_eq!(peak.master, [0.; 2]);
        assert_eq!(peak.master_hold, [1.5, 0.8]);
        assert!(!meter.observe(49000, Peaks::default()).overload);
    }
}
