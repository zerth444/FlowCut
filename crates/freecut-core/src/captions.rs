//! Plain timed text, independent from media assets and fully part of timeline history.
use crate::{Id, Timeline, new_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_CUE_MS: u64 = 359_999_999; // 99:59:59,999
pub const MAX_CUES: usize = 10_000;
pub const MAX_TEXT_BYTES: usize = 16_384;
pub const MAX_SRT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_TEXT_TRACKS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextAnchor {
    Top,
    #[default]
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct TextStyle {
    /// Percentage of the shorter canvas side (minimum 3%, maximum 12%).
    pub size: u8,
    pub color: [u8; 3],
    pub background: bool,
    pub anchor: TextAnchor,
}
impl Default for TextStyle {
    fn default() -> Self {
        Self {
            size: 6,
            color: [255; 3],
            background: true,
            anchor: TextAnchor::Bottom,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cue {
    pub id: Id,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    #[serde(default)]
    pub style: TextStyle,
}
impl Cue {
    pub fn new(start_ms: u64, end_ms: u64, text: &str) -> Result<Self, TextIssue> {
        let cue = Self {
            id: new_id(),
            start_ms,
            end_ms,
            text: normalize_text(text),
            style: TextStyle::default(),
        };
        cue.validate()?;
        Ok(cue)
    }
    pub fn validate(&self) -> Result<(), TextIssue> {
        if self.end_ms <= self.start_ms || self.end_ms > MAX_CUE_MS {
            return Err(TextIssue::Range);
        }
        if self.text.len() > MAX_TEXT_BYTES
            || self.text.trim().is_empty()
            || self.text.split('\n').any(|l| l.trim().is_empty())
            || self.text.chars().any(|c| c.is_control() && c != '\n')
        {
            return Err(TextIssue::Text);
        }
        if !(3..=12).contains(&self.style.size) {
            return Err(TextIssue::Style);
        }
        Ok(())
    }
    pub fn active_at(&self, ms: u64) -> bool {
        self.start_ms <= ms && ms < self.end_ms
    }
    pub fn with_text(mut self, text: &str) -> Self {
        self.text = normalize_text(text);
        self
    }
}

fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextTrack {
    pub id: Id,
    pub name: String,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub cues: Vec<Cue>,
}
impl TextTrack {
    pub fn new(name: &str) -> Self {
        Self {
            id: new_id(),
            name: name.to_owned(),
            hidden: false,
            locked: false,
            cues: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TextIssue {
    #[error("Блок или текстовая дорожка не найдены")]
    Missing,
    #[error("Текстовая дорожка заблокирована")]
    Locked,
    #[error("Укажите конец позже начала (до 99:59:59,999)")]
    Range,
    #[error("Введите непустой текст без управляющих символов (до 16 КБ)")]
    Text,
    #[error("Размер текста должен быть от 3 до 12%")]
    Style,
    #[error("Достигнут предел текстовых дорожек или блоков")]
    Limit,
    #[error("Текстовые идентификаторы повторяются")]
    Duplicated,
}

impl Timeline {
    pub fn text_track_index(&self, id: Id) -> Option<usize> {
        self.text_tracks.iter().position(|t| t.id == id)
    }
    pub fn cue_location(&self, id: Id) -> Option<(usize, usize)> {
        self.text_tracks
            .iter()
            .enumerate()
            .find_map(|(row, t)| t.cues.iter().position(|c| c.id == id).map(|pos| (row, pos)))
    }
    pub fn cue(&self, id: Id) -> Option<&Cue> {
        let (row, pos) = self.cue_location(id)?;
        Some(&self.text_tracks[row].cues[pos])
    }
    pub fn add_text_track(&mut self, label: &str) -> Result<Id, TextIssue> {
        if self.text_tracks.len() == MAX_TEXT_TRACKS {
            return Err(TextIssue::Limit);
        }
        let name = label.trim().chars().take(64).collect::<String>();
        let track = TextTrack::new(if name.is_empty() { "Текст" } else { &name });
        let id = track.id;
        self.text_tracks.push(track);
        Ok(id)
    }
    pub fn append_cues(&mut self, track: Id, cues: Vec<Cue>) -> Result<(), TextIssue> {
        let row = self.text_track_index(track).ok_or(TextIssue::Missing)?;
        if self.text_tracks[row].locked {
            return Err(TextIssue::Locked);
        }
        if self.text_tracks.iter().map(|t| t.cues.len()).sum::<usize>() + cues.len() > MAX_CUES {
            return Err(TextIssue::Limit);
        }
        let mut ids = BTreeSet::new();
        ids.extend(
            self.text_tracks
                .iter()
                .flat_map(|t| t.cues.iter().map(|c| c.id)),
        );
        for cue in &cues {
            cue.validate()?;
            if !ids.insert(cue.id) {
                return Err(TextIssue::Duplicated);
            }
        }
        let row = &mut self.text_tracks[row];
        row.cues.extend(cues);
        // Stable with equal starts; keep import/file order on collisions.
        row.cues.sort_by_key(|c| c.start_ms);
        Ok(())
    }
    pub fn set_cue(&mut self, cue: Cue) -> Result<bool, TextIssue> {
        let (r, i) = self.cue_location(cue.id).ok_or(TextIssue::Missing)?;
        let row = &mut self.text_tracks[r];
        if row.locked {
            return Err(TextIssue::Locked);
        }
        cue.validate()?;
        if row.cues[i] == cue {
            return Ok(false);
        }
        row.cues[i] = cue;
        row.cues.sort_by_key(|c| c.start_ms);
        Ok(true)
    }
    pub fn remove_cue(&mut self, id: Id) -> Result<(), TextIssue> {
        let (r, i) = self.cue_location(id).ok_or(TextIssue::Missing)?;
        let row = &mut self.text_tracks[r];
        if row.locked {
            return Err(TextIssue::Locked);
        }
        row.cues.remove(i);
        Ok(())
    }
    pub fn split_cue(&mut self, id: Id, ms: u64) -> Result<Id, TextIssue> {
        if self.text_tracks.iter().map(|t| t.cues.len()).sum::<usize>() >= MAX_CUES {
            return Err(TextIssue::Limit);
        }
        let (r, i) = self.cue_location(id).ok_or(TextIssue::Missing)?;
        let row = &mut self.text_tracks[r];
        if row.locked {
            return Err(TextIssue::Locked);
        }
        let old = &row.cues[i];
        if !old.active_at(ms) || old.start_ms == ms {
            return Err(TextIssue::Range);
        }
        let mut right = old.clone();
        let id = new_id();
        right.id = id;
        right.start_ms = ms;
        row.cues[i].end_ms = ms;
        row.cues.push(right);
        row.cues.sort_by_key(|c| c.start_ms);
        Ok(id)
    }
    pub fn active_text(&self, ms: u64) -> Vec<&Cue> {
        self.text_tracks
            .iter()
            .filter(|t| !t.hidden)
            .flat_map(|t| t.cues.iter().filter(|c| c.active_at(ms)))
            .collect()
    }
    pub fn text_cues(&self) -> Vec<&Cue> {
        let mut cues: Vec<_> = self
            .text_tracks
            .iter()
            .filter(|t| !t.hidden)
            .flat_map(|t| t.cues.iter())
            .collect();
        cues.sort_by_key(|c| c.start_ms);
        cues
    }
    pub fn validate_text(&self) -> Result<(), TextIssue> {
        if self.text_tracks.len() > MAX_TEXT_TRACKS
            || self.text_tracks.iter().map(|t| t.cues.len()).sum::<usize>() > MAX_CUES
        {
            return Err(TextIssue::Limit);
        }
        let mut ids = BTreeSet::new();
        for row in &self.text_tracks {
            if !ids.insert(row.id) {
                return Err(TextIssue::Duplicated);
            }
            for cue in &row.cues {
                cue.validate()?;
                if !ids.insert(cue.id) {
                    return Err(TextIssue::Duplicated);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlaps_split_lock_and_boundaries() -> Result<(), TextIssue> {
        let mut timeline = Timeline::default();
        let id = timeline.add_text_track("Титры")?;
        let a = Cue::new(1_001, 2_117, "первая\nвторая")?;
        let aid = a.id;
        let b = Cue::new(1_200, 2_001, "другое")?;
        timeline.append_cues(id, vec![a, b])?;
        assert_eq!(timeline.active_text(1_000).len(), 0);
        assert_eq!(timeline.active_text(1_200).len(), 2);
        let right = timeline.split_cue(aid, 1_777)?;
        assert_eq!(timeline.cue(aid).map(|c| c.end_ms), Some(1_777));
        assert_eq!(timeline.cue(right).map(|c| c.start_ms), Some(1_777));
        assert_eq!(timeline.active_text(1_777).len(), 2);
        assert_eq!(timeline.active_text(2_001).len(), 1);
        assert_eq!(timeline.active_text(2_117).len(), 0);
        timeline.text_tracks[0].locked = true;
        assert_eq!(timeline.remove_cue(right), Err(TextIssue::Locked));
        assert_eq!(timeline.active_text(1_777).len(), 2);
        timeline.text_tracks[0].hidden = true;
        assert!(timeline.active_text(1_777).is_empty());
        Ok(())
    }
}
