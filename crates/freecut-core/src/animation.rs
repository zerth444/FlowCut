//! Source-time keyframes. Edits move/trim/split clip windows, not the underlying curves.
use crate::{Clip, CompositePlacement, Framing, Transform};
use serde::{Deserialize, Serialize};

pub const MAX_KEYS: usize = 32;
pub const MAX_SOURCE_MS: u64 = 7 * 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Ease {
    #[default]
    Linear,
    Hold,
    Smooth,
}

impl Ease {
    pub fn weight(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::Hold => {
                if t < 1.0 {
                    0.0
                } else {
                    1.0
                }
            }
            Self::Smooth => t * t * (3.0 - 2.0 * t),
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Linear => "Линейно",
            Self::Hold => "Удержание",
            Self::Smooth => "Плавно",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Property {
    Position,
    Scale,
    Opacity,
    Volume,
}

impl Property {
    pub const ALL: [Self; 4] = [Self::Position, Self::Scale, Self::Opacity, Self::Volume];
    pub fn label(self) -> &'static str {
        match self {
            Self::Position => "Позиция",
            Self::Scale => "Масштаб",
            Self::Opacity => "Непрозрачность",
            Self::Volume => "Громкость",
        }
    }
    fn sanitize(self, value: [f64; 2]) -> Result<[f64; 2], KeyIssue> {
        if !value.iter().all(|v| v.is_finite()) {
            return Err(KeyIssue::NonFinite);
        }
        Ok(match self {
            Self::Position => value.map(|v| v.clamp(-100.0, 100.0)),
            Self::Scale => [value[0].clamp(10.0, 200.0), 0.0],
            Self::Opacity => [value[0].clamp(0.0, 100.0), 0.0],
            Self::Volume => [value[0].clamp(0.0, 2.0), 0.0],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub source_ms: u64,
    pub value: [f64; 2],
    #[serde(default)]
    pub ease: Ease,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Curve(Vec<Keyframe>);
impl Curve {
    pub fn keys(&self) -> &[Keyframe] {
        &self.0
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn exact(&self, ms: u64) -> Option<&Keyframe> {
        self.0
            .binary_search_by_key(&ms, |k| k.source_ms)
            .ok()
            .map(|i| &self.0[i])
    }
    fn upsert(&mut self, frame: Keyframe) -> Result<bool, KeyIssue> {
        if frame.source_ms > MAX_SOURCE_MS {
            return Err(KeyIssue::Time);
        }
        match self
            .0
            .binary_search_by_key(&frame.source_ms, |k| k.source_ms)
        {
            Ok(i) if self.0[i] == frame => Ok(false),
            Ok(i) => {
                self.0[i] = frame;
                Ok(true)
            }
            Err(i) if self.0.len() < MAX_KEYS => {
                self.0.insert(i, frame);
                Ok(true)
            }
            Err(_) => Err(KeyIssue::Limit),
        }
    }
    fn remove(&mut self, ms: u64) -> Option<Keyframe> {
        let i = self.0.binary_search_by_key(&ms, |k| k.source_ms).ok()?;
        Some(self.0.remove(i))
    }
    /// Allocation-free. The segment hint can be retained by a real-time caller.
    pub fn evaluate_with_hint(&self, source_ms: f64, hint: &mut usize) -> Option<[f64; 2]> {
        let first = *self.0.first()?;
        if source_ms <= first.source_ms as f64 || !source_ms.is_finite() {
            *hint = 0;
            return Some(first.value);
        }
        let last = *self.0.last()?;
        if source_ms >= last.source_ms as f64 {
            *hint = self.0.len() - 1;
            return Some(last.value);
        }
        if self
            .0
            .get(*hint)
            .zip(self.0.get(hint.saturating_add(1)))
            .is_none_or(|(a, b)| source_ms < a.source_ms as f64 || source_ms >= b.source_ms as f64)
        {
            *hint = self
                .0
                .partition_point(|k| k.source_ms as f64 <= source_ms)
                .saturating_sub(1);
        }
        let a = self.0[*hint];
        let b = self.0[*hint + 1];
        let p = a
            .ease
            .weight((source_ms - a.source_ms as f64) / (b.source_ms - a.source_ms) as f64);
        Some(std::array::from_fn(|i| {
            a.value[i] + (b.value[i] - a.value[i]) * p
        }))
    }
    pub fn evaluate(&self, ms: f64) -> Option<[f64; 2]> {
        self.evaluate_with_hint(ms, &mut 0)
    }
    fn validate(&self, prop: Property) -> Result<(), KeyIssue> {
        if self.0.len() > MAX_KEYS {
            return Err(KeyIssue::Limit);
        }
        if !self
            .0
            .windows(2)
            .all(|pair| pair[0].source_ms < pair[1].source_ms)
        {
            return Err(KeyIssue::Order);
        }
        for key in &self.0 {
            if key.source_ms > MAX_SOURCE_MS {
                return Err(KeyIssue::Time);
            }
            if prop.sanitize(key.value)? != key.value {
                return Err(KeyIssue::Value);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Animation {
    pub position: Curve,
    pub scale: Curve,
    pub opacity: Curve,
    pub volume: Curve,
}
impl Animation {
    pub fn curve(&self, p: Property) -> &Curve {
        match p {
            Property::Position => &self.position,
            Property::Scale => &self.scale,
            Property::Opacity => &self.opacity,
            Property::Volume => &self.volume,
        }
    }
    fn curve_mut(&mut self, p: Property) -> &mut Curve {
        match p {
            Property::Position => &mut self.position,
            Property::Scale => &mut self.scale,
            Property::Opacity => &mut self.opacity,
            Property::Volume => &mut self.volume,
        }
    }
    pub fn geometry_animated(&self) -> bool {
        !self.position.is_empty() || !self.scale.is_empty()
    }
    pub fn video_animated(&self) -> bool {
        self.geometry_animated() || !self.opacity.is_empty()
    }
    pub fn validate(&self) -> Result<(), KeyIssue> {
        for prop in Property::ALL {
            self.curve(prop).validate(prop)?;
        }
        Ok(())
    }
    pub fn put(
        &mut self,
        p: Property,
        source_ms: u64,
        value: [f64; 2],
        ease: Ease,
    ) -> Result<bool, KeyIssue> {
        let value = p.sanitize(value)?;
        self.curve_mut(p).upsert(Keyframe {
            source_ms,
            value,
            ease,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyIssue {
    #[error("Значения ключа должны быть конечными")]
    NonFinite,
    #[error("Время ключа за пределами диапазона источника")]
    Time,
    #[error("Максимум 32 ключа на свойство")]
    Limit,
    #[error("Ключи должны быть по возрастанию, без повторов")]
    Order,
    #[error("Значение ключа за допустимыми пределами")]
    Value,
}

/// Half-open frame interval and local phase, shared by media graph and tests.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameSpan {
    pub first: u64,
    pub end: u64,
    pub phase: f64,
}
impl FrameSpan {
    pub fn new(start: f64, len: f64, fps: u32) -> Self {
        if fps == 0 {
            return Self {
                first: 0,
                end: 0,
                phase: 0.0,
            };
        }
        let fps = f64::from(fps);
        let frame = |s: f64| ((s * fps) - 1e-9).ceil().max(0.0) as u64;
        let first = frame(start);
        let end = frame(start + len.max(0.0));
        let phase = (first as f64 / fps - start).max(0.0);
        Self { first, end, phase }
    }
    pub fn frames(self) -> u64 {
        self.end.saturating_sub(self.first)
    }
}

/// The media clock is independent of proxy geometry, clip effects and output frame rate.
pub fn source_time(source_in: f64, local: f64, speed: f64) -> f64 {
    source_in + local.max(0.0) * speed
}

pub fn source_clock_ms(source_in: f64, local: f64, speed: f64) -> f64 {
    source_time(source_in, local, speed) * 1000.0
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimatedPlacement {
    pub frame: CompositePlacement,
    pub opacity: f64,
}
impl Clip {
    pub fn key_time(&self, timeline_seconds: f64) -> f64 {
        source_clock_ms(
            self.source_in,
            timeline_seconds - self.track_start,
            self.speed,
        )
    }
    pub fn keyable_at(&self, timeline_seconds: f64) -> Option<u64> {
        if timeline_seconds < self.track_start || timeline_seconds >= self.end() {
            return None;
        }
        let left = (self.source_in * 1000.0).ceil() as u64;
        let right = ((self.source_in + self.source_duration) * 1000.0).ceil() as u64;
        (left < right)
            .then(|| (self.key_time(timeline_seconds).round() as u64).clamp(left, right - 1))
    }
    pub fn value_at(&self, property: Property, source_ms: f64) -> [f64; 2] {
        self.animation
            .curve(property)
            .evaluate(source_ms)
            .unwrap_or_else(|| match property {
                Property::Position => [
                    f64::from(self.transform.x.clamp(-100, 100)),
                    f64::from(self.transform.y.clamp(-100, 100)),
                ],
                Property::Scale => [f64::from(self.transform.scale.clamp(10, 200)), 0.0],
                Property::Opacity => [f64::from(self.transform.opacity()), 0.0],
                Property::Volume => [self.volume, 0.0],
            })
    }
    pub fn set_static_value(&mut self, p: Property, value: [f64; 2]) -> Result<bool, KeyIssue> {
        let v = p.sanitize(value)?;
        let before = (self.transform, self.volume);
        match p {
            Property::Position => {
                self.transform.x = v[0].round() as i8;
                self.transform.y = v[1].round() as i8;
            }
            Property::Scale => self.transform.scale = v[0].round() as u8,
            Property::Opacity => self.transform.opacity = v[0].round() as u8,
            Property::Volume => self.volume = v[0],
        }
        Ok(before != (self.transform, self.volume))
    }

    pub fn remove_key(&mut self, p: Property, source_ms: u64) -> bool {
        let c = self.animation.curve_mut(p);
        let Some(key) = c.remove(source_ms) else {
            return false;
        };
        if c.is_empty() {
            let v = key.value;
            match p {
                Property::Position => {
                    self.transform.x = v[0].round() as i8;
                    self.transform.y = v[1].round() as i8;
                }
                Property::Scale => self.transform.scale = v[0].round() as u8,
                Property::Opacity => self.transform.opacity = v[0].round() as u8,
                Property::Volume => self.volume = v[0],
            }
        }
        true
    }
    pub fn placement_at(
        &self,
        source: [u32; 2],
        canvas: [u32; 2],
        timeline_seconds: f64,
    ) -> AnimatedPlacement {
        let time = self.key_time(timeline_seconds);
        let opacity = self.value_at(Property::Opacity, time)[0];
        let frame = if self.animation.geometry_animated() {
            animated_geometry(
                self.framing,
                source,
                canvas,
                self.value_at(Property::Scale, time)[0],
                self.value_at(Property::Position, time),
                opacity,
            )
        } else {
            let mut frame = self.transform.place(self.framing, source, canvas);
            frame.opacity = opacity.round() as u8;
            frame
        };
        AnimatedPlacement { frame, opacity }
    }
}

/// Fixed crop and base dimensions in canvas-sized pixels. Both preview and the
/// expression builder use this instead of deriving source crop from a rounded scale.
pub fn base_geometry(framing: Framing, source: [u32; 2], canvas: [u32; 2]) -> CompositePlacement {
    Transform::default().place(framing, source, canvas)
}
pub fn animated_geometry(
    framing: Framing,
    source: [u32; 2],
    canvas: [u32; 2],
    scale: f64,
    pos: [f64; 2],
    opacity: f64,
) -> CompositePlacement {
    let base = base_geometry(framing, source, canvas);
    let size = base
        .size
        .map(|side| ((f64::from(side) * scale / 200.0).round().max(1.0) as u32) * 2);
    let offset = std::array::from_fn(|i| {
        let side = f64::from(canvas[i]);
        (((side - f64::from(size[i])) / 2.0 + side * pos[i] / 200.0) / 2.0).trunc() as i32 * 2
    });
    CompositePlacement {
        source: base.source,
        size,
        offset,
        opacity: opacity.round() as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::new_id;

    #[test]
    fn key_order_clamps_easing_limits_and_static_restoration() -> Result<(), KeyIssue> {
        let mut clip = Clip::new(new_id());
        let p = Property::Opacity;
        assert_eq!(clip.value_at(p, 1000.0), [100.0, 0.0]);
        clip.animation.put(p, 2000, [0.0, 0.0], Ease::Linear)?;
        clip.animation.put(p, 1000, [200.0, 0.0], Ease::Smooth)?;
        assert_eq!(clip.value_at(p, 1250.0), [84.375, 0.0]);
        assert_eq!(clip.value_at(p, -1.0), [100.0, 0.0]);
        assert_eq!(clip.value_at(p, 5000.0), [0.0, 0.0]);
        clip.animation.put(p, 1000, [85.0, 0.0], Ease::Hold)?;
        assert_eq!(clip.animation.opacity.keys().len(), 2);
        assert_eq!(clip.value_at(p, 1999.999), [85.0, 0.0]);
        assert_eq!(clip.value_at(p, 2000.0), [0.0, 0.0]);
        assert_eq!(
            clip.animation.put(p, 0, [f64::NAN, 0.], Ease::Linear),
            Err(KeyIssue::NonFinite)
        );
        assert!(clip.remove_key(p, 2000));
        assert!(clip.remove_key(p, 1000));
        assert_eq!(clip.transform.opacity, 85);
        for ms in 0..MAX_KEYS as u64 {
            clip.animation.put(p, ms, [0.0, 0.0], Ease::Linear)?;
        }
        assert_eq!(
            clip.animation.put(p, 10_000, [0.0, 0.0], Ease::Linear),
            Err(KeyIssue::Limit)
        );
        Ok(())
    }

    #[test]
    fn trim_extend_split_move_and_speed_preserve_source_curve() -> Result<(), KeyIssue> {
        let mut clip = Clip::new(new_id());
        clip.track_start = 5.0;
        clip.source_duration = 5.0;
        clip.animation
            .put(Property::Volume, 2000, [0.0, 0.0], Ease::Linear)?;
        clip.animation
            .put(Property::Volume, 4000, [2.0, 0.0], Ease::Linear)?;
        for speed in [0.5, 2.0, 4.0] {
            clip.speed = speed;
            let original = clip.value_at(Property::Volume, clip.key_time(5.0 + 3.0 / speed));
            assert_eq!(original, [1.0, 0.0]);
            let mut trim = clip.clone();
            trim.source_in = 2.5;
            trim.source_duration -= 2.5;
            trim.track_start += 2.5 / speed;
            assert_eq!(
                trim.value_at(Property::Volume, trim.key_time(5.0 + 3.0 / speed)),
                original
            );
            assert_eq!(
                trim.value_at(Property::Volume, trim.key_time(trim.track_start)),
                [0.5, 0.0]
            );
            let mut right = trim.clone();
            right.source_in += 0.5;
            right.source_duration -= 0.5;
            right.track_start += 0.5 / speed;
            assert_eq!(
                right.value_at(Property::Volume, right.key_time(right.track_start)),
                original
            );
            trim.source_in = 0.0;
            trim.source_duration = 5.0;
            trim.track_start = 7.0;
            assert_eq!(
                trim.value_at(Property::Volume, trim.key_time(7.0 + 3.0 / speed)),
                original
            );
        }
        Ok(())
    }

    #[test]
    fn keyable_window_excludes_the_right_edge_and_has_only_integer_ticks() {
        let mut clip = Clip::new(new_id());
        clip.track_start = 0.0;
        clip.source_in = 0.0014;
        clip.source_duration = 0.0026;
        assert_eq!(clip.keyable_at(0.0), Some(2));
        assert_eq!(clip.keyable_at(0.00259), Some(3));
        assert_eq!(clip.keyable_at(clip.end()), None);
        clip.source_duration = 0.0001;
        assert_eq!(clip.keyable_at(0.0), None);
    }

    #[test]
    fn phase_and_short_intervals_are_half_open() {
        let s = FrameSpan::new(0.501, 0.566, 30);
        assert_eq!((s.first, s.end, s.frames()), (16, 33, 17));
        assert!((s.phase - (16.0 / 30.0 - 0.501)).abs() < 1e-9);
        let s = FrameSpan::new(0.501, 0.566, 60);
        assert_eq!((s.first, s.end, s.frames()), (31, 65, 34));
        assert_eq!(FrameSpan::new(0.0005, 0.0002, 30).frames(), 0);
    }
}
