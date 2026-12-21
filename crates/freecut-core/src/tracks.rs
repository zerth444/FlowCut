//! Structural timeline edits shared by UI and tests.
use crate::{Clip, Id, Timeline, Track, TrackKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackIssue {
    Missing,
    Locked,
    Automatic,
    BlankName,
    NotVideo,
    Confirm { clips: usize, linked: usize },
}

impl std::fmt::Display for TrackIssue {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(out, "Дорожка не найдена"),
            Self::Locked => write!(out, "Сначала разблокируйте дорожку или связанный звук"),
            Self::Automatic => write!(out, "Связанная дорожка создаётся автоматически"),
            Self::BlankName => write!(out, "Введите имя дорожки"),
            Self::NotVideo => write!(out, "Видимость меняется только у видеодорожки"),
            Self::Confirm { clips, linked } => {
                write!(
                    out,
                    "Удалить дорожку и клипы ({clips})? Связанные клипы: {linked}"
                )
            }
        }
    }
}

impl Timeline {
    pub fn add_track(&mut self, kind: TrackKind) -> Id {
        let base = match kind {
            TrackKind::Video => "Видео",
            TrackKind::Audio => "Аудио",
        };
        let name = (1..)
            .map(|n| {
                if n == 1 {
                    base.to_owned()
                } else {
                    format!("{base} {n}")
                }
            })
            .find(|name| !self.tracks.iter().any(|t| t.name == *name))
            .unwrap_or_else(|| base.to_owned());
        let track = Track::new(name, kind);
        let id = track.id;
        let pos = match kind {
            TrackKind::Video => self.tracks.iter().position(|t| t.kind == TrackKind::Video),
            TrackKind::Audio => None,
        };
        self.tracks.insert(
            pos.unwrap_or_else(|| {
                if kind == TrackKind::Video {
                    0
                } else {
                    self.tracks.len()
                }
            }),
            track,
        );
        id
    }

    pub fn track_index(&self, id: Id) -> Option<usize> {
        self.tracks.iter().position(|track| track.id == id)
    }

    pub fn rename_track(&mut self, id: Id, name: &str) -> Result<bool, TrackIssue> {
        let index = self.track_index(id).ok_or(TrackIssue::Missing)?;
        let track = &mut self.tracks[index];
        if track.locked {
            return Err(TrackIssue::Locked);
        }
        let name: String = name.trim().chars().take(64).collect();
        if name.is_empty() {
            return Err(TrackIssue::BlankName);
        }
        if name == track.name {
            return Ok(false);
        }
        track.name = name;
        Ok(true)
    }

    pub fn reorder_track(&mut self, id: Id, up: bool) -> Result<bool, TrackIssue> {
        let index = self.track_index(id).ok_or(TrackIssue::Missing)?;
        let track = &self.tracks[index];
        if track.locked {
            return Err(TrackIssue::Locked);
        }
        if track.video_sound {
            return Err(TrackIssue::Automatic);
        }
        let eligible = |other: &Track| !other.video_sound && other.kind == track.kind;
        let next = if up {
            self.tracks[..index].iter().rposition(eligible)
        } else {
            self.tracks[index + 1..]
                .iter()
                .position(eligible)
                .map(|p| p + index + 1)
        };
        let Some(next) = next else { return Ok(false) };
        if self.tracks[next].locked {
            return Err(TrackIssue::Locked);
        }
        self.tracks.swap(index, next);
        Ok(true)
    }

    /// The caller can present the counts before confirming. Failure never changes data.
    pub fn remove_track(&mut self, id: Id, confirmed: bool) -> Result<bool, TrackIssue> {
        use std::collections::HashSet;
        let index = self.track_index(id).ok_or(TrackIssue::Missing)?;
        let removed = &self.tracks[index];
        if removed.locked {
            return Err(TrackIssue::Locked);
        }
        if removed.video_sound {
            return Err(TrackIssue::Automatic);
        }
        let ids: HashSet<_> = removed.clips.iter().map(|c| c.id).collect();
        let parents: HashSet<_> = removed
            .clips
            .iter()
            .filter_map(|c| c.audio_parent)
            .collect();
        let affected = |clip: &Clip| {
            clip.audio_parent.is_some_and(|p| ids.contains(&p)) || parents.contains(&clip.id)
        };
        let mut linked = 0;
        for (i, track) in self.tracks.iter().enumerate() {
            if i != index {
                let n = track.clips.iter().filter(|c| affected(c)).count();
                if n != 0 && track.locked {
                    return Err(TrackIssue::Locked);
                }
                linked += n;
            }
        }
        if !confirmed && !removed.clips.is_empty() {
            return Err(TrackIssue::Confirm {
                clips: removed.clips.len(),
                linked,
            });
        }
        self.tracks.remove(index);
        for track in &mut self.tracks {
            track.clips.retain_mut(|clip| {
                if parents.contains(&clip.id) {
                    // This clip's explicitly removed audio stays removed.
                    clip.audio_detached = true;
                    clip.separate_audio = true;
                }
                if clip.audio_parent.is_some_and(|p| ids.contains(&p)) {
                    if track.video_sound {
                        return false;
                    }
                    // Manual linked audio outside the deleted row stays at its time.
                    clip.audio_parent = None;
                }
                true
            });
        }
        Ok(true)
    }

    /// Also protects an attached sound clip or its parent in another locked row.
    pub fn may_edit_clip(&self, id: Id) -> bool {
        self.tracks
            .iter()
            .find_map(|track| {
                track
                    .clips
                    .iter()
                    .find(|c| c.id == id)
                    .map(|clip| (track, clip))
            })
            .is_some_and(|(own, clip)| {
                !own.locked
                    && !self.tracks.iter().filter(|t| t.locked).any(|t| {
                        t.clips
                            .iter()
                            .any(|c| c.audio_parent == Some(id) || clip.audio_parent == Some(c.id))
                    })
            })
    }
}

impl Track {
    pub fn plays_video(&self) -> bool {
        self.kind == TrackKind::Video && !self.hidden
    }

    pub fn plays_audio(&self, clip: &Clip) -> bool {
        !self.muted && !clip.muted && !clip.separate_audio && crate::audio::Envelope::eligible(clip)
    }

    /// Returns the active clip or a dissolve on this single track at a half-open time.
    pub fn visual_at(&self, time: f64) -> Option<VisualAt<'_>> {
        if !self.plays_video() {
            return None;
        }
        let present = |c: &Clip| c.track_start <= time && time < c.end();
        let (index, current) = self.clips.iter().enumerate().rfind(|(_, c)| present(c))?;
        let overlap = self.overlap(index);
        if overlap > 0.0
            && time < current.track_start + overlap
            && let Some(previous) = index.checked_sub(1).and_then(|i| self.clips.get(i))
            && present(previous)
        {
            return Some(VisualAt {
                clip: previous,
                incoming: Some((
                    current,
                    ((time - current.track_start) / overlap).clamp(0.0, 1.0),
                )),
            });
        }
        Some(VisualAt {
            clip: current,
            incoming: None,
        })
    }
}

#[derive(Clone, Copy)]
pub struct VisualAt<'a> {
    pub clip: &'a Clip,
    pub incoming: Option<(&'a Clip, f64)>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Document, Transition, new_id};

    #[test]
    fn structure_keeps_names_order_ids_and_linked_lock() -> Result<(), TrackIssue> {
        let mut t = Timeline::default();
        let base = t.tracks[0].id;
        let above = t.add_track(TrackKind::Video);
        assert_ne!(base, above);
        assert_eq!(t.tracks[0].id, above);
        assert!(t.rename_track(above, "   B-roll ")?);
        assert_eq!(t.tracks[0].name, "B-roll");
        assert!(t.reorder_track(above, false)?);
        assert_eq!(t.tracks[0].id, base);
        let mut c = Clip::new(new_id());
        let parent = c.id;
        t.tracks[1].clips.push(c.clone());
        c.id = new_id();
        c.audio_parent = Some(parent);
        let audio = t.add_track(TrackKind::Audio);
        let row = t.track_index(audio).ok_or(TrackIssue::Missing)?;
        t.tracks[row].clips.push(c);
        t.tracks[row].locked = true;
        assert!(!t.may_edit_clip(parent));
        assert_eq!(t.remove_track(above, true), Err(TrackIssue::Locked));
        t.tracks[row].locked = false;
        assert!(t.may_edit_clip(parent));
        assert_eq!(
            t.remove_track(above, false),
            Err(TrackIssue::Confirm {
                clips: 1,
                linked: 1
            })
        );
        assert!(t.remove_track(above, true)?);
        let row = t.track_index(audio).ok_or(TrackIssue::Missing)?;
        assert_eq!(t.tracks[row].clips[0].audio_parent, None);
        Ok(())
    }

    #[test]
    fn hidden_mute_lock_are_independent_and_dissolve_is_half_open() {
        let mut t = Track::new("V1", TrackKind::Video);
        let mut a = Clip::new(new_id());
        a.source_duration = 2.0;
        a.transition_out = Some(Transition::default());
        let mut b = Clip::new(new_id());
        b.source_duration = 2.0;
        b.track_start = 1.5;
        let b_id = b.id;
        t.clips = vec![a, b];
        t.locked = true;
        let mid = t.visual_at(1.75).and_then(|v| v.incoming);
        assert_eq!(mid.map(|(c, p)| (c.id, p)), Some((b_id, 0.5)));
        assert_eq!(t.visual_at(2.0).map(|v| v.clip.id), Some(b_id));
        assert!(t.visual_at(3.5).is_none());
        t.hidden = true;
        assert!(t.visual_at(2.0).is_none());
        assert!(t.plays_audio(&t.clips[0]));
        t.muted = true;
        assert!(!t.plays_audio(&t.clips[0]));
        t.hidden = false;
        assert!(t.visual_at(2.0).is_some());
    }

    #[test]
    fn legacy_defaults_keep_all_tracks_and_mute_only_affects_audio() -> serde_json::Result<()> {
        let mut source = serde_json::to_value(Document::default())?;
        let tracks = source["timeline"]["tracks"].as_array_mut();
        if let Some(tracks) = tracks {
            for _ in 0..8 {
                tracks.push(serde_json::to_value(Track::new("V", TrackKind::Video))?);
            }
            for row in tracks {
                if let Some(fields) = row.as_object_mut() {
                    fields.remove("hidden");
                    fields.insert("muted".into(), true.into());
                }
            }
        }
        let project: Document = serde_json::from_value(source)?;
        assert_eq!(project.timeline.tracks.len(), 10);
        assert!(!project.timeline.tracks.iter().any(|t| t.hidden));
        assert!(project.timeline.tracks.iter().all(|t| t.muted));
        Ok(())
    }
}
