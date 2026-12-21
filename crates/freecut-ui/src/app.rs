//! Корневое состояние приложения и разбиение окна на панели.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Instant;

use egui::{Context, TextureHandle, Ui};

use freecut_core::{Asset, AssetKind, Clip, Document, Id, Timeline, Track, TrackKind};

use crate::{
    composite::{Layer, Raster},
    project_ui::{ProjectAction, ProjectUi},
    theme, widgets,
};

/// Payload drag&drop ассета из медиатеки на дорожку.
#[derive(Debug, Clone, Copy)]
pub struct AssetDragPayload {
    pub asset_id: Id,
    pub is_audio: bool,
}

/// Длительность статичного изображения после импорта, сек.
const IMAGE_DEFAULT_DURATION: f64 = 5.0;
/// Максимальная высота кадров декодирования/превью (экономия памяти).
const PREVIEW_MAX_HEIGHT: u32 = 540;

#[derive(Clone, Copy, PartialEq)]
struct FrameKey {
    asset: Id,
    time: f64,
    filters: freecut_core::Filters,
    indexed: Option<freecut_media::timing::IndexedPicture>,
    proxy: bool,
    media_token: Option<[u64; 2]>,
}

type ImportResult = Result<(Asset, Option<egui::ColorImage>), String>;

#[derive(Clone, Copy)]
pub(crate) struct TimelineDrop {
    pub track_id: Id,
    pub time: f64,
}

struct ImportBatch {
    paths: Vec<PathBuf>,
    destination: Option<TimelineDrop>,
}

enum ImportEvent {
    Assets(Vec<ImportResult>, Option<TimelineDrop>),
    Waveform(Id, egui::ColorImage),
}

enum Art {
    Thumbnail(Id, egui::ColorImage),
    Waveform(Id, egui::ColorImage),
}

/// Состояние плеера превью: живой поток кадров или статичный seek.
#[derive(Default)]
struct VideoPlayer {
    /// Активный поток декодирования (жив при воспроизведении).
    stream: Option<freecut_media::decoder::FrameStream>,
    /// Сессия потока: (asset, стартовый source_t, fps, speed).
    session: Option<StreamSession>,
    opening: Option<StreamOpen>,
    /// Момент последнего перезапуска потока (троттлинг спавна ffmpeg).
    last_restart: Option<Instant>,
    /// Фоновой seek занят (не больше одного ffmpeg-процесса за раз).
    seek: Option<(
        FrameKey,
        crate::timing_ui::Job<Result<egui::ColorImage, String>>,
    )>,
    recent: VecDeque<(FrameKey, std::sync::Arc<egui::ColorImage>)>,
    display: bool,
    /// Какой момент времени отражает текущий статичный кадр.
    static_frame: Option<FrameKey>,
    texture: Option<TextureHandle>,
    image: Option<std::sync::Arc<egui::ColorImage>>,
    generation: u64,
    error: Option<String>,
    clip: Option<Id>,
}

type StreamOpen = (
    StreamSession,
    crate::timing_ui::Job<Result<freecut_media::decoder::FrameStream, String>>,
);

#[derive(Clone, Copy)]
struct StreamSession {
    clip: Id,
    start: f64,
    fps: f64,
    speed: f64,
    filters: freecut_core::Filters,
    indexed: bool,
    proxy: bool,
    media_token: Option<[u64; 2]>,
}

#[derive(PartialEq)]
struct AudioScene {
    end: u64,
    master: freecut_core::audio::GainDb,
    sources: Vec<freecut_audio::SourceRequest>,
}

#[derive(Default)]
struct Player {
    videos: HashMap<Id, VideoPlayer>,
    timing: crate::timing_ui::Queue,
    fast: bool,
    dissolves: HashMap<Id, (DissolveKey, TextureHandle)>,
    audio: Option<freecut_audio::AudioPlayer>,
    audio_failed: bool,
    audio_scene: Option<u64>,
    audio_spec: Option<AudioScene>,
    audio_bound: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct PreviewPart {
    id: Id,
    placement: freecut_core::CompositePlacement,
    source: [u32; 2],
    gain: f64,
    opacity: f64,
}

#[derive(PartialEq)]
struct DissolveKey {
    canvas: [u32; 2],
    outgoing: Option<(PreviewPart, u64)>,
    incoming: Option<(PreviewPart, u64)>,
    mix: f64,
}

struct VideoFrame {
    clip_id: Id,
    key: FrameKey,
    path: PathBuf,
    size: [u32; 2],
    fps: f64,
    speed: f64,
    still: bool,
    source_t: f64,
    index_phase: f64,
    timeline_fps: u32,
}

impl VideoFrame {
    fn at(clip: &Clip, asset: &Asset, time: f64) -> Option<Self> {
        if asset.kind == AssetKind::Audio
            || asset.width == 0
            || asset.height == 0
            || !asset.path.is_file()
        {
            return None;
        }
        let still = asset.kind == AssetKind::Image;
        let fps = if asset.fps > 0.0 {
            asset.fps.clamp(1.0, 120.0)
        } else {
            30.0
        };
        let source_t = freecut_core::animation::source_time(
            clip.source_in,
            time - clip.track_start,
            clip.speed,
        );
        let frame = source_t * fps;
        let source_end = (clip.source_in + clip.source_duration).min(asset.duration);
        let last_frame = (source_end * fps - 1e-7).ceil() - 1.0;
        let time = if still {
            0.0
        } else {
            (frame + 1e-7).floor().min(last_frame).max(0.0) / fps
        };
        let (w, h) = display_size(asset.width, asset.height);
        Some(Self {
            clip_id: clip.id,
            key: FrameKey {
                asset: asset.id,
                time,
                filters: clip.filters,
                indexed: None,
                proxy: false,
                media_token: None,
            },
            path: asset.path.clone(),
            size: [w, h],
            fps,
            speed: clip.speed,
            still,
            source_t,
            index_phase: 0.0,
            timeline_fps: 30,
        })
    }

    fn use_index(
        mut self,
        index: &freecut_media::timing::FrameIndex,
        proxy: Option<&freecut_media::proxy::Proxy>,
    ) -> Option<Self> {
        let actual = index.picture(self.source_t)?;
        self.index_phase = (self.source_t - index.relative_seconds(actual.tick)).max(0.0);
        self.key.time = 0.0;
        self.key.indexed = Some(actual);
        self.key.media_token = index.cache_token();
        if let Some(proxy) = proxy
            && let Some(pic) = proxy.picture(index, actual)
        {
            self.key.indexed = Some(pic);
            self.key.proxy = true;
            self.path = proxy.path().to_owned();
            let [w, h] = proxy.index.display_size();
            let (w, h) = display_size(w, h);
            self.size = [w, h];
        }
        Some(self)
    }
}
/// Размер кадров декодирования: укладываемся в PREVIEW_MAX_HEIGHT, чётные стороны.
#[must_use]
fn display_size(width: u32, height: u32) -> (u32, u32) {
    let even = |v: u32| (v - (v % 2)).max(2);
    if height == 0 || width == 0 {
        return (16, 16);
    }
    let scale = (f64::from(PREVIEW_MAX_HEIGHT) / f64::from(height))
        .min(960.0 / f64::from(width))
        .min(1.0);
    (
        even((f64::from(width) * scale).round() as u32),
        even((f64::from(height) * scale).round() as u32),
    )
}

pub(crate) fn plan_clips(clips: &[Clip], dur: f64, t: f64, magnetic: bool) -> (f64, usize) {
    if !magnetic {
        let mut start = if t.is_finite() {
            (t - dur * 0.5).max(0.0)
        } else {
            clips.last().map_or(0.0, Clip::end)
        };
        for (idx, clip) in clips.iter().enumerate() {
            if start + dur <= clip.track_start {
                return (start, idx);
            }
            start = start.max(clip.end());
        }
        return (start, clips.len());
    }
    let idx = clips.partition_point(|c| c.track_start + c.duration() * 0.5 <= t);
    let start = if idx == 0 { 0.0 } else { clips[idx - 1].end() };
    (start, idx)
}

fn snap_center(
    clips: &[Clip],
    t: f64,
    duration: f64,
    playhead: f64,
    pixels_per_second: f64,
) -> f64 {
    if !t.is_finite() {
        return t;
    }
    let half = duration * 0.5;
    clips
        .iter()
        .flat_map(|clip| [clip.track_start, clip.end()])
        .chain([0.0, playhead])
        .flat_map(|edge| [edge - half, edge + half])
        .filter(|center| *center >= half && (*center - t).abs() <= 8.0 / pixels_per_second)
        .min_by(|a, b| (a - t).abs().total_cmp(&(b - t).abs()))
        .unwrap_or(t)
}

fn pack(track: &mut Track) {
    if track.video_sound {
        return;
    }
    let mut time = 0.0;
    for index in 0..track.clips.len() {
        if index > 0 && track.kind == TrackKind::Video {
            time -= freecut_core::transition_duration(&track.clips[index - 1], &track.clips[index]);
        }
        let clip = &mut track.clips[index];
        clip.track_start = time;
        time = clip.end();
    }
}

/// Вкладки левой панели.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryTab {
    Media,
    Audio,
    Effects,
}

/// Какой край клипа тянут при тримминге.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrimSide {
    Left,
    Right,
}

/// Активный перетаскиваемый край клипа (тримминг на дорожке).
#[derive(Debug, Clone, Copy)]
pub struct TrimState {
    pub clip_id: Id,
    pub side: TrimSide,
    /// Время таймлайна под указателем в момент захвата края.
    pub anchor_t: f64,
    pub orig_track_start: f64,
    pub orig_source_in: f64,
    pub orig_source_duration: f64,
    pub speed: f64,
    pub min_start: f64,
    pub max_end: f64,
}

struct History {
    timeline: Timeline,
    assets: Vec<Asset>,
}
impl History {
    fn visual(timeline: Timeline) -> Self {
        Self {
            timeline,
            assets: Vec::new(),
        }
    }
}

/// Всё UI-состояние окна (вне модели проекта).
pub struct UiState {
    /// Модель проекта.
    pub doc: Document,
    /// Есть несохранённые изменения.
    pub dirty: bool,
    /// Воспроизведение.
    pub playing: bool,
    /// Позиция плейхеда, секунды.
    pub playhead: f64,
    /// Масштаб таймлайна, пикселей на секунду.
    pub pps: f64,
    /// Прокрутка таймлайна, секунды от начала.
    pub scroll: f64,
    pub tracks_scroll: f32,
    pub tracks_scroll_max: f32,
    pub pending_track_remove: Option<(Id, usize, usize)>,
    pub rename_track_buffer: Option<(Id, String)>,
    /// Текущая вкладка медиатеки.
    pub library_tab: LibraryTab,
    /// Выбранный клип (id).
    pub selected_clip: Option<Id>,
    extra_selection: HashSet<Id>,
    pub moving: Option<(Id, f64)>,
    /// Активный тримминг края клипа (зажатый краешек).
    pub trim: Option<TrimState>,
    /// Редактирование имени проекта в верхней панели.
    pub renaming: bool,
    /// Файлы, ожидающие импорта.
    pending_import: Vec<ImportBatch>,
    /// Открыть системный диалог импорта в начале следующего кадра (кнопка/Ctrl+I).
    pub want_import: bool,
    /// Миниатюры ассетов (кадр, снятый при импорте), по id ассета.
    pub thumbs: HashMap<Id, TextureHandle>,
    pub waves: HashMap<Id, TextureHandle>,
    /// Текущий кадр превью (живой при воспроизведении, статичный на паузе).
    pub(crate) preview_layers: Vec<Layer>,
    pub(crate) preview_budget: Option<(usize, usize)>,
    pub(crate) proxy_enabled: bool,
    pub(crate) preview_media: (&'static str, String),
    /// Высота строки видеодорожки (перетягивается мышью).
    pub video_row_h: f32,
    /// Высота строки аудиодорожки (перетягивается мышью).
    pub audio_row_h: f32,
    pub notice: Option<String>,
    pub(crate) text: crate::text_ui::State,
    pub(crate) color: crate::color_ui::State,
    pub importing: bool,
    pub(crate) project: ProjectUi,
    framing_drag: Option<Id>,
    key_drag: Option<(Id, freecut_core::animation::Property)>,
    undo: Vec<History>,
    redo: Vec<History>,
    trim_before: Option<Timeline>,
    linked_sound_dirty: bool,
    pub(crate) mix: crate::mix_ui::State,
    sound_revision: u64,
    pub(crate) edit_revision: u64,
    media_reset_requested: bool,
    clipboard: Vec<(TrackKind, Clip)>,
}

impl UiState {
    fn refresh_video_sound(&mut self) {
        if self.linked_sound_dirty {
            self.sync_video_sound();
        }
    }

    pub fn sync_video_sound(&mut self) {
        self.linked_sound_dirty = false;
        let assets = &self.doc.assets;
        let tracks = &mut self.doc.timeline.tracks;
        let manual_parents: HashSet<_> = tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Audio && !t.video_sound)
            .flat_map(|t| t.clips.iter().filter_map(|c| c.audio_parent))
            .collect();
        let manual_timing: HashMap<_, _> = tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video)
            .flat_map(|t| t.clips.iter())
            .filter(|c| manual_parents.contains(&c.id))
            .map(|c| {
                (
                    c.id,
                    (
                        c.track_start,
                        c.source_in,
                        c.source_duration,
                        c.speed,
                        c.volume,
                        c.normalize_gain,
                        c.animation.volume.clone(),
                    ),
                )
            })
            .collect();
        for row in tracks
            .iter_mut()
            .filter(|t| t.kind == TrackKind::Audio && !t.video_sound)
        {
            for c in &mut row.clips {
                if let Some((
                    track_start,
                    source_in,
                    source_duration,
                    speed,
                    volume,
                    normalization,
                    curve,
                )) = c.audio_parent.and_then(|id| manual_timing.get(&id))
                {
                    c.track_start = *track_start;
                    c.source_in = *source_in;
                    c.source_duration = *source_duration;
                    c.speed = *speed;
                    if !curve.is_empty() || !c.animation.volume.is_empty() {
                        c.volume = *volume;
                    }
                    c.animation.volume = curve.clone();
                    c.normalize_gain = *normalization;
                }
            }
            row.clips
                .sort_by(|a, b| a.track_start.total_cmp(&b.track_start));
        }
        let linked: Vec<_> = tracks
            .iter_mut()
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| {
                let muted = track.muted;
                let manual_parents = &manual_parents;
                track.clips.iter_mut().filter_map(move |clip| {
                    if clip.audio_detached
                        || !assets
                            .iter()
                            .any(|asset| asset.id == clip.asset_id && asset.has_audio)
                    {
                        return None;
                    }
                    clip.separate_audio = true;
                    (!manual_parents.contains(&clip.id)).then(|| (clip.clone(), muted))
                })
            })
            .collect();
        let row = match tracks.iter().position(|track| track.video_sound) {
            Some(index) => &mut tracks[index],
            None if linked.is_empty() => return,
            None => {
                let mut track = Track::new("Звук", TrackKind::Audio);
                track.video_sound = true;
                let index = tracks
                    .iter()
                    .position(|track| track.kind == TrackKind::Audio)
                    .unwrap_or(tracks.len());
                tracks.insert(index, track);
                &mut tracks[index]
            }
        };
        let mut old_ids = HashMap::new();
        row.clips.retain(|clip| {
            if let Some(parent) = clip.audio_parent {
                old_ids.insert(parent, clip.id);
                false
            } else {
                true
            }
        });
        for (mut clip, muted) in linked {
            let parent = clip.id;
            clip.id = old_ids
                .get(&parent)
                .copied()
                .unwrap_or_else(freecut_core::new_id);
            clip.audio_parent = Some(parent);
            clip.separate_audio = false;
            clip.muted |= muted;
            clip.transition_out = None;
            row.clips.push(clip);
        }
        row.clips
            .sort_by(|a, b| a.track_start.total_cmp(&b.track_start));
    }

    pub fn detach_audio(&mut self, audio_id: Id) {
        if !self.doc.timeline.may_edit_clip(audio_id) {
            return;
        }
        let Some(parent) = self
            .doc
            .timeline
            .find_clip(audio_id)
            .and_then(|clip| clip.audio_parent)
        else {
            return;
        };
        self.record_edit();
        for clip in self
            .doc
            .timeline
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
        {
            if clip.id == parent {
                clip.audio_detached = true;
            }
            if clip.id == audio_id {
                clip.audio_parent = None;
                clip.detached_parent = Some(parent);
            }
        }
    }
    pub(crate) fn reattach_audio(&mut self, audio_id: Id) {
        let timeline = &self.doc.timeline;
        let Some(audio) = timeline.find_clip(audio_id) else {
            return;
        };
        let normalization = audio.normalize_gain;
        let Some(parent_id) = audio.detached_parent else {
            return;
        };
        let Some(parent) = timeline.find_clip(parent_id) else {
            self.notice = Some("Исходный видеоклип больше не в проекте".into());
            return;
        };
        if !timeline.may_edit_clip(audio_id) || !timeline.may_edit_clip(parent_id) {
            self.notice = Some("Разблокируйте видео и звуковую дорожку".into());
            return;
        }
        let clips = timeline.tracks.iter().flat_map(|t| t.clips.iter());
        let existing = clips.clone().any(|c| c.audio_parent == Some(parent_id));
        let detached = clips
            .filter(|c| c.detached_parent == Some(parent_id))
            .count();
        if !parent.audio_detached || parent.asset_id != audio.asset_id || detached != 1 || existing
        {
            self.notice =
                Some("Связь нельзя восстановить однозначно: проверьте копии и части звука".into());
            return;
        }
        self.record_edit();
        for clip in self
            .doc
            .timeline
            .tracks
            .iter_mut()
            .flat_map(|t| t.clips.iter_mut())
        {
            if clip.id == parent_id {
                clip.audio_detached = false;
                clip.separate_audio = true;
                clip.normalize_gain = normalization;
            }
            if clip.id == audio_id {
                clip.detached_parent = None;
                clip.audio_parent = Some(parent_id);
            }
        }
        self.sync_video_sound();
    }
    pub(crate) fn new() -> Self {
        Self {
            doc: Document::new_empty(),
            dirty: false,
            playing: false,
            playhead: 0.0,
            pps: 90.0,
            scroll: 0.0,
            tracks_scroll: 0.0,
            tracks_scroll_max: 0.0,
            pending_track_remove: None,
            rename_track_buffer: None,
            library_tab: LibraryTab::Media,
            selected_clip: None,
            extra_selection: HashSet::new(),
            moving: None,
            trim: None,
            renaming: false,
            pending_import: Vec::new(),
            want_import: false,
            thumbs: HashMap::new(),
            waves: HashMap::new(),
            preview_layers: Vec::new(),
            preview_budget: None,
            proxy_enabled: false,
            preview_media: ("Оригинал", String::new()),
            video_row_h: 74.0,
            audio_row_h: 54.0,
            notice: None,
            text: crate::text_ui::State::default(),
            color: crate::color_ui::State::default(),
            importing: false,
            project: ProjectUi::default(),
            framing_drag: None,
            key_drag: None,
            undo: Vec::new(),
            redo: Vec::new(),
            trim_before: None,
            linked_sound_dirty: true,
            mix: crate::mix_ui::State::default(),
            sound_revision: 0,
            edit_revision: 0,
            media_reset_requested: false,
            clipboard: Vec::new(),
        }
    }

    /// Конец таймлайна.
    #[must_use]
    pub fn duration(&self) -> f64 {
        self.doc.timeline.end_time()
    }

    /// Шаг в один кадр (проект 60 fps по умолчанию).
    #[must_use]
    pub fn frame_step(&self) -> f64 {
        1.0 / 60.0
    }

    /// Клип, под которым находится плейхед (для превью).
    #[must_use]
    pub fn clip_under_playhead(&self) -> Option<&Clip> {
        let end = self.duration();
        let time = if (self.playhead - end).abs() < 1e-9 {
            (end - 1e-8).max(0.0)
        } else {
            self.playhead
        };
        self.doc
            .timeline
            .video_tracks()
            .find_map(|track| track.visual_at(time).map(|v| v.clip))
    }

    pub fn set_transition(&mut self, id: Id, transition: Option<freecut_core::Transition>) {
        let Some((row, index)) = self.clip_position(id) else {
            return;
        };
        if self.doc.timeline.tracks[row].clips.get(index + 1).is_some()
            && self.doc.timeline.magnetic
            && self.doc.timeline.tracks[row]
                .clips
                .iter()
                .all(|c| self.doc.timeline.may_edit_clip(c.id))
        {
            self.update_clip(id, |clip| clip.transition_out = transition);
            self.repack_track(id);
        }
    }

    pub fn project_fade(&mut self, at_end: bool) {
        let clips = self
            .doc
            .timeline
            .video_tracks()
            .flat_map(|track| &track.clips);
        let clip = if at_end {
            clips.max_by(|a, b| a.end().total_cmp(&b.end()))
        } else {
            clips.min_by(|a, b| a.track_start.total_cmp(&b.track_start))
        };
        if let Some(clip) = clip {
            self.update_clip(clip.id, |clip| {
                let fade = if at_end {
                    &mut clip.video_fade_out
                } else {
                    &mut clip.video_fade
                };
                *fade = freecut_core::Fade::with(0.5);
            });
        }
    }

    pub fn has_next_clip(&self, id: Id) -> bool {
        self.clip_position(id).is_some_and(|(row, index)| {
            self.doc.timeline.tracks[row].clips.get(index + 1).is_some()
        })
    }

    pub fn toggle_playback(&mut self) {
        if self.playing {
            self.playing = false;
        } else if self.duration() > 0.0 {
            if self.playhead >= self.duration() {
                self.playhead = 0.0;
            }
            self.playing = true;
        }
    }

    pub fn seek(&mut self, time: f64) {
        self.playing = false;
        self.playhead = time.max(0.0);
    }

    pub(crate) fn replace_document(&mut self, doc: Document) {
        self.project.export_name = None;
        self.doc = doc;
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.dirty = false;
        self.seek(0.0);
        self.scroll = 0.0;
        self.framing_drag = None;
        self.undo.clear();
        self.redo.clear();
        self.clipboard.clear();
        self.trim = None;
        self.trim_before = None;
        self.clear_selection();
        self.moving = None;
        self.thumbs.clear();
        self.preview_layers.clear();
        self.pending_import.clear();
        self.importing = false;
        self.notice = None;
        self.project.completed = None;
    }

    /// Сплан магнитной вставки ассета на дорожку `track_id` в момент `t`.
    #[must_use]
    pub fn plan_insert(&self, track_id: Id, asset_id: Id, t: f64) -> Option<(f64, usize)> {
        let asset = self.doc.asset(asset_id)?;
        let track = self
            .doc
            .timeline
            .tracks
            .iter()
            .find(|tr| tr.id == track_id)?;
        if track.locked
            || track.video_sound
            || (track.kind == TrackKind::Audio) != (asset.kind == AssetKind::Audio)
        {
            return None;
        }
        Some(self.plan_position(&track.clips, asset.duration, t))
    }

    fn plan_position(&self, clips: &[Clip], duration: f64, target: f64) -> (f64, usize) {
        let magnetic = self.doc.timeline.magnetic;
        let target = if magnetic {
            target
        } else {
            snap_center(clips, target, duration, self.playhead, self.pps)
        };
        plan_clips(clips, duration, target, magnetic)
    }

    /// Вставить клип ассета на дорожку в момент `t` (магнитно, со сдвигом
    /// последующих клипов). Возвращает id нового клипа.
    pub fn insert_clip(&mut self, asset_id: Id, track_id: Id, t: f64) -> Option<Id> {
        let clip = self.doc.make_clip(asset_id)?;
        self.insert_existing(clip, track_id, t)
    }

    fn insert_existing(&mut self, clip: Clip, track_id: Id, t: f64) -> Option<Id> {
        if !self.may_place(track_id, &clip) {
            return None;
        }
        self.record_edit();
        let result = self.place_clip(clip, track_id, t);
        if let Some(id) = result {
            self.select_only(id);
        }
        result
    }

    fn place_clip(&mut self, mut clip: Clip, track_id: Id, t: f64) -> Option<Id> {
        if !self.may_place(track_id, &clip) {
            return None;
        }
        let index = self
            .doc
            .timeline
            .tracks
            .iter()
            .position(|tr| tr.id == track_id)?;
        let magnetic = self.doc.timeline.magnetic;
        let (start, idx) =
            self.plan_position(&self.doc.timeline.tracks[index].clips, clip.duration(), t);
        clip.track_start = start;
        let track = &mut self.doc.timeline.tracks[index];
        let clip_id = clip.id;
        track.clips.insert(idx, clip);
        if magnetic {
            pack(track);
        }
        Some(clip_id)
    }

    /// Добавить ассет в конец первой дорожки нужного типа (двойной клик).
    /// Возвращает id нового клипа.
    pub fn add_asset_to_timeline(&mut self, asset_id: Id) -> Option<Id> {
        let kind = self.doc.asset(asset_id)?.kind;
        let track_kind = if kind == AssetKind::Audio {
            TrackKind::Audio
        } else {
            TrackKind::Video
        };
        // t = INFINITY: планировщик разобрал её как «в самый конец дорожки».
        let track_id = self
            .doc
            .timeline
            .tracks
            .iter()
            .find(|t| t.kind == track_kind && !t.video_sound && !t.locked)
            .map(|t| t.id)?;
        self.insert_clip(asset_id, track_id, f64::INFINITY)
    }

    fn insert_dropped_asset(
        &mut self,
        asset_id: Id,
        destination: TimelineDrop,
        next_starts: &mut HashMap<Id, f64>,
    ) {
        let Some(asset) = self.doc.asset(asset_id) else {
            return;
        };
        let kind = if asset.kind == AssetKind::Audio {
            TrackKind::Audio
        } else {
            TrackKind::Video
        };
        let eligible = |track: &&Track| track.kind == kind && !track.video_sound && !track.locked;
        let Some(track_id) = self
            .doc
            .timeline
            .tracks
            .iter()
            .filter(eligible)
            .find(|track| track.id == destination.track_id)
            .or_else(|| self.doc.timeline.tracks.iter().find(eligible))
            .map(|track| track.id)
        else {
            return;
        };
        let start = next_starts
            .get(&track_id)
            .copied()
            .unwrap_or(destination.time);
        // Свободная вставка принимает координату центра, магнитная — точку вставки.
        let target = if self.doc.timeline.magnetic {
            start
        } else {
            start + asset.duration * 0.5
        };
        if let Some(id) = self.insert_clip(asset_id, track_id, target)
            && let Some(clip) = self.doc.timeline.find_clip(id)
        {
            next_starts.insert(track_id, clip.end());
        }
    }

    /// Изменить клип по id (и пометить документ грязным).
    pub fn update_clip(&mut self, clip_id: Id, f: impl FnOnce(&mut Clip)) {
        if !self.doc.timeline.may_edit_clip(clip_id) {
            return;
        }
        if self.trim.is_none() && self.doc.timeline.find_clip(clip_id).is_some() {
            self.record_edit();
        }
        if let Some(clip) = self
            .doc
            .timeline
            .tracks
            .iter_mut()
            .flat_map(|track| track.clips.iter_mut())
            .find(|clip| clip.id == clip_id)
        {
            f(clip);
            self.linked_sound_dirty = true;
            self.changed();
        }
    }

    /// Уплотнить дорожку с клипом `clip_id` (магнитный режим: без зазоров).
    pub fn repack_track(&mut self, clip_id: Id) {
        if !self.doc.timeline.magnetic {
            return;
        }
        let Some((i, _)) = self.clip_position(clip_id) else {
            return;
        };
        if self.doc.timeline.tracks[i]
            .clips
            .iter()
            .any(|c| !self.doc.timeline.may_edit_clip(c.id))
        {
            return;
        }
        let Some(track) = self.doc.timeline.tracks.get_mut(i) else {
            return;
        };
        pack(track);
    }

    pub fn end_framing_drag(&mut self) {
        self.framing_drag = None;
    }
    pub fn edit_framing(&mut self, id: Id, frame: freecut_core::Framing, dragging: bool) {
        if !self.doc.timeline.may_edit_clip(id) {
            return;
        }
        let Some(old) = self.doc.timeline.find_clip(id).map(|c| c.framing) else {
            self.framing_drag = None;
            return;
        };
        if old != frame {
            if !(dragging && self.framing_drag == Some(id)) {
                self.record_edit();
            }
            if let Some(c) = self
                .doc
                .timeline
                .tracks
                .iter_mut()
                .flat_map(|t| t.clips.iter_mut())
                .find(|c| c.id == id)
            {
                c.framing = frame;
            }
            self.changed();
            self.framing_drag = dragging.then_some(id);
        }
        if !dragging {
            self.framing_drag = None;
        }
    }
    pub fn edit_transform(&mut self, id: Id, transform: freecut_core::Transform, dragging: bool) {
        if !self.doc.timeline.may_edit_clip(id) {
            return;
        }
        let Some((row, i)) = self.clip_position(id) else {
            return;
        };
        if self.doc.timeline.tracks[row].clips[i].transform != transform {
            if !(dragging && self.framing_drag == Some(id)) {
                self.record_edit();
            }
            self.doc.timeline.tracks[row].clips[i].transform = transform;
            self.framing_drag = dragging.then_some(id);
            self.changed();
        }
    }

    pub fn set_canvas(&mut self, canvas: freecut_core::Canvas) {
        if self.doc.timeline.canvas != canvas {
            self.record_edit();
            self.doc.timeline.canvas = canvas;
        }
    }

    fn edit_property(
        &mut self,
        id: Id,
        p: freecut_core::animation::Property,
        dragging: bool,
        change: impl FnOnce(&mut Clip) -> Result<bool, freecut_core::animation::KeyIssue>,
    ) {
        if !self.doc.timeline.may_edit_clip(id) {
            return;
        }
        let Some((r, i)) = self.clip_position(id) else {
            return;
        };
        let mut clip = self.doc.timeline.tracks[r].clips[i].clone();
        match change(&mut clip) {
            Ok(false) => {}
            Ok(true) => {
                if !(dragging && self.key_drag == Some((id, p))) {
                    self.record_edit();
                }
                self.doc.timeline.tracks[r].clips[i] = clip;
                self.key_drag = dragging.then_some((id, p));
                self.linked_sound_dirty = true;
                self.changed();
            }
            Err(e) => self.notice = Some(e.to_string()),
        }
    }
    pub(crate) fn edit_key_value(
        &mut self,
        id: Id,
        p: freecut_core::animation::Property,
        value: [f64; 2],
        dragging: bool,
        force_key: bool,
    ) {
        let time = self.playhead;
        self.edit_property(id, p, dragging, |clip| {
            if !force_key && clip.animation.curve(p).is_empty() {
                return clip.set_static_value(p, value);
            }
            let Some(ms) = clip.keyable_at(time) else {
                return Ok(false);
            };
            let ease = clip
                .animation
                .curve(p)
                .exact(ms)
                .map_or(freecut_core::animation::Ease::Linear, |k| k.ease);
            clip.animation.put(p, ms, value, ease)
        });
    }
    pub(crate) fn remove_key_at_playhead(&mut self, id: Id, p: freecut_core::animation::Property) {
        let time = self.playhead;
        self.edit_property(id, p, false, |clip| {
            Ok(clip
                .keyable_at(time)
                .is_some_and(|ms| clip.remove_key(p, ms)))
        });
    }
    pub(crate) fn change_key_ease(
        &mut self,
        id: Id,
        p: freecut_core::animation::Property,
        ms: u64,
        ease: freecut_core::animation::Ease,
    ) {
        self.edit_property(id, p, false, |clip| {
            let Some(frame) = clip.animation.curve(p).exact(ms).copied() else {
                return Ok(false);
            };
            clip.animation.put(p, ms, frame.value, ease)
        });
    }
    pub(crate) fn end_key_drag(&mut self, id: Id, p: freecut_core::animation::Property) {
        if self.key_drag == Some((id, p)) {
            self.key_drag = None;
            if p == freecut_core::animation::Property::Volume {
                self.sound_revision = self.sound_revision.wrapping_add(1);
            }
        }
    }

    pub(crate) fn set_mix_gain(&mut self, track: Option<Id>, value: freecut_core::audio::GainDb) {
        if let Some(id) = track {
            let Some(index) = self
                .doc
                .timeline
                .tracks
                .iter()
                .position(|t| t.id == id && !t.locked && t.audio_gain != value)
            else {
                return;
            };
            self.record_edit();
            self.doc.timeline.tracks[index].audio_gain = value;
        } else if self.doc.timeline.master_gain != value {
            self.record_edit();
            self.doc.timeline.master_gain = value;
        }
    }

    fn record_edit(&mut self) {
        self.sound_revision = self.sound_revision.wrapping_add(1);
        self.key_drag = None;
        self.linked_sound_dirty = true;
        self.framing_drag = None;
        self.undo.push(History::visual(self.doc.timeline.clone()));
        self.redo.clear();
        self.changed();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty() && self.trim.is_none()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty() && self.trim.is_none()
    }

    fn exchange_history(&mut self, history: History) -> History {
        let mut previous =
            History::visual(std::mem::replace(&mut self.doc.timeline, history.timeline));
        for asset in history.assets {
            if let Some(current) = self.doc.assets.iter_mut().find(|a| a.id == asset.id) {
                previous.assets.push(std::mem::replace(current, asset));
            }
        }
        if !previous.assets.is_empty() {
            self.media_reset_requested = true;
        }
        previous
    }

    pub fn undo(&mut self) {
        if self.can_undo()
            && let Some(old) = self.undo.pop()
        {
            let now = self.exchange_history(old);
            self.redo.push(now);
            self.after_history_change();
        }
    }
    pub fn redo(&mut self) {
        if self.can_redo()
            && let Some(next) = self.redo.pop()
        {
            let now = self.exchange_history(next);
            self.undo.push(now);
            self.after_history_change();
        }
    }
    pub(crate) fn replace_text_timeline(&mut self, next: Timeline) {
        self.undo.push(History::visual(std::mem::replace(
            &mut self.doc.timeline,
            next,
        )));
        self.redo.clear();
        self.after_history_change();
    }

    pub(crate) fn apply_relinked_media(&mut self, revision: u64, replacement: Vec<Asset>) -> bool {
        if self.edit_revision != revision
            || replacement.is_empty()
            || self.importing
            || self.recovery_gesture_active()
        {
            return false;
        }
        let mut ids = HashSet::with_capacity(replacement.len());
        let present = replacement
            .iter()
            .map(|a| {
                if !ids.insert(a.id) {
                    return None;
                }
                self.doc.assets.iter().position(|old| old.id == a.id)
            })
            .collect::<Option<Vec<_>>>();
        let Some(indices) = present else {
            return false;
        };
        let mut history = History::visual(self.doc.timeline.clone());
        for (index, new) in indices.into_iter().zip(replacement) {
            history
                .assets
                .push(std::mem::replace(&mut self.doc.assets[index], new));
        }
        self.undo.push(history);
        self.redo.clear();
        self.media_reset_requested = true;
        self.after_history_change();
        true
    }

    pub(crate) fn changed(&mut self) {
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.dirty = true;
    }

    pub(crate) fn recovery_gesture_active(&self) -> bool {
        self.trim.is_some()
            || self.moving.is_some()
            || self.key_drag.is_some()
            || self.framing_drag.is_some()
            || self.renaming
    }

    fn after_history_change(&mut self) {
        self.sound_revision = self.sound_revision.wrapping_add(1);
        self.key_drag = None;
        self.text.invalidate(&self.doc.timeline);
        self.linked_sound_dirty = true;
        self.framing_drag = None;
        self.seek(self.playhead);
        self.changed();
        self.selected_clip = self
            .selected_clip
            .filter(|id| self.doc.timeline.find_clip(*id).is_some());
        self.extra_selection
            .retain(|id| self.doc.timeline.find_clip(*id).is_some());
        if self.selected_clip.is_none() {
            self.selected_clip = self.extra_selection.iter().next().copied();
            if let Some(id) = self.selected_clip {
                self.extra_selection.remove(&id);
            }
        }
    }

    fn clip_position(&self, id: Id) -> Option<(usize, usize)> {
        self.doc
            .timeline
            .tracks
            .iter()
            .enumerate()
            .find_map(|(track, row)| {
                row.clips
                    .iter()
                    .position(|clip| clip.id == id)
                    .map(|index| (track, index))
            })
    }

    pub fn begin_trim(&mut self, trim: TrimState) {
        let Some((i, _)) = self.clip_position(trim.clip_id) else {
            return;
        };
        if !self.doc.timeline.may_edit_clip(trim.clip_id)
            || (self.doc.timeline.magnetic
                && self.doc.timeline.tracks[i]
                    .clips
                    .iter()
                    .any(|c| !self.doc.timeline.may_edit_clip(c.id)))
        {
            return;
        }
        self.trim_before = Some(self.doc.timeline.clone());
        self.trim = Some(trim);
        self.playing = false;
        self.select_only(trim.clip_id);
    }

    pub fn finish_trim(&mut self) {
        if let (Some(trim), Some(before)) = (self.trim.take(), self.trim_before.take())
            && self
                .doc
                .timeline
                .find_clip(trim.clip_id)
                .is_some_and(|clip| {
                    clip.source_in != trim.orig_source_in
                        || clip.source_duration != trim.orig_source_duration
                })
        {
            self.undo.push(History::visual(before));
            self.redo.clear();
            self.changed();
        }
    }

    pub fn toggle_magnet(&mut self) {
        self.record_edit();
        self.doc.timeline.magnetic = !self.doc.timeline.magnetic;
    }

    pub fn add_track(&mut self, kind: TrackKind) {
        if self.trim.is_none() {
            self.record_edit();
            self.doc.timeline.add_track(kind);
        }
    }

    fn edit_tracks(
        &mut self,
        edit: impl FnOnce(&mut Timeline) -> Result<bool, freecut_core::TrackIssue>,
    ) {
        if self.trim.is_some() {
            return;
        }
        let mut next = self.doc.timeline.clone();
        match edit(&mut next) {
            Ok(true) => {
                self.framing_drag = None;
                self.undo.push(History::visual(std::mem::replace(
                    &mut self.doc.timeline,
                    next,
                )));
                self.redo.clear();
                self.after_history_change();
            }
            Ok(false) => {}
            Err(issue) => self.notice = Some(issue.to_string()),
        }
    }

    pub fn rename_track(&mut self, id: Id, name: &str) {
        self.edit_tracks(|t| t.rename_track(id, name));
    }

    pub fn reorder_track(&mut self, id: Id, up: bool) {
        self.edit_tracks(|t| t.reorder_track(id, up));
    }

    pub fn remove_track(&mut self, id: Id, confirmed: bool) {
        self.pending_track_remove = None;
        if !confirmed {
            let mut probe = self.doc.timeline.clone();
            if let Err(freecut_core::TrackIssue::Confirm { clips, linked }) =
                probe.remove_track(id, false)
            {
                self.pending_track_remove = Some((id, clips, linked));
                return;
            }
        }
        self.edit_tracks(|t| t.remove_track(id, confirmed));
    }

    pub fn toggle_track_lock(&mut self, id: Id) {
        self.edit_tracks(|t| {
            let i = t.track_index(id).ok_or(freecut_core::TrackIssue::Missing)?;
            t.tracks[i].locked = !t.tracks[i].locked;
            Ok(true)
        });
    }

    pub fn toggle_track_visibility(&mut self, id: Id) {
        self.edit_tracks(|t| {
            let i = t.track_index(id).ok_or(freecut_core::TrackIssue::Missing)?;
            let row = &mut t.tracks[i];
            if row.kind != TrackKind::Video {
                return Err(freecut_core::TrackIssue::NotVideo);
            }
            row.hidden = !row.hidden;
            Ok(true)
        });
    }

    fn may_place(&self, id: Id, clip: &Clip) -> bool {
        let timeline = &self.doc.timeline;
        let Some(row) = timeline.track_index(id).map(|i| &timeline.tracks[i]) else {
            return false;
        };
        let matching = self.doc.asset(clip.asset_id).is_none_or(|a| {
            (row.kind == TrackKind::Audio) == (a.kind == AssetKind::Audio)
                || (row.kind == TrackKind::Audio && !clip.separate_audio && a.has_audio)
        });
        let required_sound_row = row.kind == TrackKind::Video
            && !clip.audio_detached
            && self.doc.asset(clip.asset_id).is_some_and(|a| a.has_audio);
        matching
            && !row.locked
            && !row.video_sound
            && !(required_sound_row && timeline.tracks.iter().any(|t| t.video_sound && t.locked))
            && (!timeline.magnetic || row.clips.iter().all(|c| timeline.may_edit_clip(c.id)))
    }

    pub fn toggle_track_mute(&mut self, id: Id) {
        if self.trim.is_some() {
            return;
        }
        if let Some(index) = self
            .doc
            .timeline
            .tracks
            .iter()
            .position(|track| track.id == id)
        {
            self.record_edit();
            let track = &mut self.doc.timeline.tracks[index];
            track.muted = !track.muted;
        }
    }

    pub fn split_target(&self) -> Option<&Clip> {
        let can_split = |clip: &&Clip| {
            clip.audio_parent.is_none()
                && self.playhead > clip.track_start + 1e-8
                && self.playhead < clip.end() - 1e-8
                && self.doc.timeline.may_edit_clip(clip.id)
        };
        match self.selected_clip {
            Some(id) => self.doc.timeline.find_clip(id).filter(can_split),
            None => self
                .doc
                .timeline
                .tracks
                .iter()
                .flat_map(|track| &track.clips)
                .find(can_split),
        }
    }

    pub fn split_at_playhead(&mut self) {
        let Some(clip) = self.split_target() else {
            return;
        };
        let Some((track, index)) = self.clip_position(clip.id) else {
            return;
        };
        let consumed = (self.playhead - clip.track_start) * clip.speed;
        let mut right = clip.clone();
        right.id = freecut_core::new_id();
        right.source_in += consumed;
        right.source_duration -= consumed;
        right.track_start = self.playhead;
        self.record_edit();
        let clips = &mut self.doc.timeline.tracks[track].clips;
        clips[index].source_duration = consumed;
        clips[index].transition_out = None;
        self.select_only(right.id);
        let clips = &mut self.doc.timeline.tracks[track].clips;
        clips.insert(index + 1, right);
    }

    pub fn clear_selection(&mut self) {
        self.text.selected = None;
        self.selected_clip = None;
        self.extra_selection.clear();
    }

    pub fn select_only(&mut self, id: Id) {
        self.clear_selection();
        self.selected_clip = Some(id);
    }

    pub fn is_selected(&self, id: Id) -> bool {
        self.selected_clip == Some(id) || self.extra_selection.contains(&id)
    }

    pub fn select_clip(&mut self, id: Id, modifiers: egui::Modifiers) {
        self.text.selected = None;
        if modifiers.shift
            && let (Some((row, index)), Some((anchor_row, anchor))) = (
                self.clip_position(id),
                self.selected_clip
                    .and_then(|selected| self.clip_position(selected)),
            )
            && row == anchor_row
        {
            self.extra_selection.extend(
                self.doc.timeline.tracks[row].clips[index.min(anchor)..=index.max(anchor)]
                    .iter()
                    .filter(|clip| Some(clip.id) != self.selected_clip)
                    .map(|clip| clip.id),
            );
            return;
        }
        if modifiers.ctrl || modifiers.shift {
            if self.selected_clip == Some(id) {
                self.selected_clip = self.extra_selection.iter().next().copied();
                if let Some(id) = self.selected_clip {
                    self.extra_selection.remove(&id);
                }
            } else if !self.extra_selection.remove(&id)
                && let Some(previous) = self.selected_clip.replace(id)
            {
                self.extra_selection.insert(previous);
            }
        } else {
            self.select_only(id);
        }
    }

    pub fn delete_selected(&mut self, ripple: bool) {
        let blocked = self.doc.timeline.tracks.iter().any(|t| {
            let selected = t.clips.iter().any(|c| self.is_selected(c.id));
            t.clips.iter().any(|c| {
                (self.is_selected(c.id) || (ripple && selected && !t.video_sound))
                    && !self.doc.timeline.may_edit_clip(c.id)
            })
        });
        if blocked {
            self.notice = Some(freecut_core::TrackIssue::Locked.to_string());
            return;
        }
        if self.selected_clip.is_none() {
            return;
        }
        self.record_edit();
        let removed_audio: HashSet<_> = self
            .doc
            .timeline
            .audio_tracks()
            .flat_map(|track| &track.clips)
            .filter(|clip| self.is_selected(clip.id))
            .filter_map(|clip| clip.audio_parent)
            .collect();
        let magnetic = self.doc.timeline.magnetic;
        for row in &mut self.doc.timeline.tracks {
            let ripple = ripple && !row.video_sound;
            let mut removed_duration = 0.0;
            let before = row.clips.len();
            row.clips.retain_mut(|clip| {
                if removed_audio.contains(&clip.id) {
                    clip.audio_detached = true;
                }
                let remove =
                    self.selected_clip == Some(clip.id) || self.extra_selection.contains(&clip.id);
                if remove {
                    removed_duration += clip.duration();
                } else if ripple && !magnetic {
                    clip.track_start = (clip.track_start - removed_duration).max(0.0);
                }
                !remove
            });
            if ripple && magnetic && row.clips.len() != before {
                pack(row);
            }
        }
        self.clear_selection();
        self.seek(self.playhead);
    }

    pub fn move_clip(&mut self, id: Id, target: f64) {
        if !self.doc.timeline.may_edit_clip(id) {
            return;
        }
        let Some((track, index)) = self.clip_position(id) else {
            return;
        };
        let row = &self.doc.timeline.tracks[track];
        let mut candidates = row.clips.clone();
        let mut clip = candidates.remove(index);
        if clip.audio_parent.is_some() {
            return;
        }
        let (start, position) = self.plan_move(&candidates, clip.duration(), target);
        if index == position && (start - clip.track_start).abs() < 1e-8 {
            return;
        }
        self.record_edit();
        clip.track_start = start;
        candidates.insert(position, clip);
        let row = &mut self.doc.timeline.tracks[track];
        row.clips = candidates;
        self.seek(self.playhead);
    }

    pub fn move_clip_to(&mut self, id: Id, to: Id) {
        let Some((from, pos)) = self.clip_position(id) else {
            return;
        };
        let Some(target) = self.doc.timeline.track_index(to) else {
            return;
        };
        let timeline = &self.doc.timeline;
        let old = &timeline.tracks[from];
        let new = &timeline.tracks[target];
        let clip = &old.clips[pos];
        if from == target
            || old.kind != new.kind
            || clip.audio_parent.is_some()
            || !timeline.may_edit_clip(id)
            || !self.may_place(to, clip)
            || (timeline.magnetic && old.clips.iter().any(|c| !timeline.may_edit_clip(c.id)))
        {
            return;
        }
        let desired = clip.track_start + clip.duration() * 0.5;
        let (start, pos_target) = self.plan_move(&new.clips, clip.duration(), desired);
        self.record_edit();
        let mut clip = self.doc.timeline.tracks[from].clips.remove(pos);
        clip.track_start = start;
        self.doc.timeline.tracks[target]
            .clips
            .insert(pos_target, clip);
        if self.doc.timeline.magnetic {
            pack(&mut self.doc.timeline.tracks[from]);
            pack(&mut self.doc.timeline.tracks[target]);
        }
        self.sync_video_sound();
        self.seek(self.playhead);
    }

    pub fn plan_move(&self, clips: &[Clip], duration: f64, target: f64) -> (f64, usize) {
        let target = if self.doc.timeline.magnetic {
            snap_center(clips, target, duration, self.playhead, self.pps)
        } else {
            target
        };
        plan_clips(clips, duration, target, false)
    }

    fn selected_clips(&self) -> Vec<(TrackKind, Clip)> {
        self.doc
            .timeline
            .tracks
            .iter()
            .flat_map(|row| {
                row.clips
                    .iter()
                    .filter(|clip| clip.audio_parent.is_none() && self.is_selected(clip.id))
                    .map(|clip| (row.kind, clip.clone()))
            })
            .collect()
    }

    pub fn copy_selected(&mut self) {
        let selected = self.selected_clips();
        if !selected.is_empty() {
            self.clipboard = selected;
        }
    }

    pub fn paste(&mut self, duplicate: bool) {
        let clips = if duplicate {
            self.selected_clips()
        } else {
            self.clipboard.clone()
        };
        if clips.is_empty() {
            return;
        }
        let first = clips
            .iter()
            .map(|(_, clip)| clip.track_start)
            .fold(f64::INFINITY, f64::min);
        let start = if duplicate {
            clips.iter().map(|(_, clip)| clip.end()).fold(0.0, f64::max)
        } else {
            self.playhead
        };
        self.record_edit();
        self.clear_selection();
        for (kind, mut clip) in clips {
            let Some(track) = self.doc.timeline.tracks.iter().find(|track| {
                track.kind == kind
                    && !track.video_sound
                    && !track.locked
                    && self.may_place(track.id, &clip)
            }) else {
                continue;
            };
            clip.id = freecut_core::new_id();
            let target = start + clip.track_start - first + clip.duration() * 0.5;
            if let Some(id) = self.place_clip(clip, track.id, target)
                && let Some(previous) = self.selected_clip.replace(id)
            {
                self.extra_selection.insert(previous);
            }
        }
    }

    /// Длительность ассета (0.0, если не найден).
    #[must_use]
    pub fn asset_duration(&self, asset_id: Id) -> f64 {
        self.doc
            .asset(asset_id)
            .map(|asset| asset.duration.max(0.0))
            .unwrap_or_default()
    }
}

/// Приложение FlowCut: одно окно, вход сразу в редактор.
pub struct FlowCutApp {
    st: UiState,
    player: Player,
    imports: Option<Receiver<ImportEvent>>,
    thumbnails: Option<Receiver<Art>>,
    last_tick: Instant,
}

impl FlowCutApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);
        tracing::info!("FlowCut запущен");
        let mut app = Self {
            st: UiState::new(),
            player: Player::default(),
            imports: None,
            thumbnails: None,
            last_tick: Instant::now(),
        };
        ProjectUi::restore(&mut app.st, &cc.egui_ctx);
        app.st.refresh_video_sound();
        app.reload_thumbnails(&cc.egui_ctx);
        app
    }

    fn update_preview(&mut self, ctx: &Context) {
        if self.st.playing {
            self.update_audio();
        } else {
            self.stop_audio();
        }

        let stream_video = self.st.playing && !self.st.mix.buffering;
        const DECODERS: usize = 4;
        let end = self.st.duration();
        let time = if (self.st.playhead - end).abs() < 1e-9 {
            (end - 1e-8).max(0.0)
        } else {
            self.st.playhead
        };
        let canvas = self
            .st
            .doc
            .timeline
            .canvas
            .dimensions(self.st.project.settings.export.height);
        let fast = self.st.proxy_enabled;
        if self.player.fast != fast {
            self.player.timing.retry();
            self.player.fast = fast;
        }
        let mut active = Vec::new();
        let mut status = (
            "Оригинал",
            String::from(
                "Предпросмотр с оригинальных файлов. Экспорт и аудио всегда используют оригиналы.",
            ),
        );
        let mut store_status = |label: &'static str, tip: String| {
            let rank = |s| match s {
                "Нет файла" => 6,
                "Упрощено" => 5,
                "Подготовка" => 4,
                "Индекс" => 3,
                "Прокси" => 2,
                "Точный" => 1,
                _ => 0,
            };
            if rank(label) > rank(status.0) {
                status = (label, tip);
            }
        };
        let mut make = |clip: &Clip| {
            let asset = self.st.doc.asset(clip.asset_id)?;
            let source = [asset.width, asset.height];
            if clip.transform.opacity() == 0 && clip.animation.opacity.is_empty() {
                return None;
            }
            if asset.kind != AssetKind::Audio && !asset.path.is_file() {
                store_status(
                    "Нет файла",
                    format!(
                        "Не найден оригинал «{}». Укажите новый путь в медиатеке.",
                        asset.display_name
                    ),
                );
                return None;
            }
            let mut frame = VideoFrame::at(clip, asset, time)?;
            frame.key.filters = self.st.color.effective(clip);
            frame.timeline_fps = self.st.project.settings.export.fps;
            let frame = if asset.kind == AssetKind::Video {
                if active.len() < DECODERS && !active.iter().any(|(id, _)| *id == asset.id) {
                    active.push((asset.id, asset.path.clone()));
                }
                match self.player.timing.original(asset.id, &asset.path) {
                    Some(Ok(index)) => {
                        let proxy = if fast
                            && index.display_size().iter().copied().max().unwrap_or(0) >= 1920
                        {
                            match self.player.timing.proxy(asset.id, &asset.path, index) {
                                Some(Ok(proxy)) => Some(proxy),
                                Some(Err(error)) => {
                                    store_status(
                                        "Упрощено",
                                        format!(
                                            "Прокси недоступен: {error}. Предпросмотр с оригинала."
                                        ),
                                    );
                                    None
                                }
                                None => {
                                    store_status(
                                        "Подготовка",
                                        "Создаётся прокси в фоне; пока используется оригинал."
                                            .into(),
                                    );
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        if let Some(proxy) = proxy {
                            let [w, h] = proxy.index.display_size();
                            store_status(
                                "Прокси",
                                format!(
                                    "Предпросмотр {w}×{h}; локальный прокси {:.1} МиБ. Экспорт и звук используют оригинал.",
                                    proxy.bytes as f64 / 1048576.
                                ),
                            );
                        } else {
                            store_status(
                                "Точный",
                                format!(
                                    "{}: проверенный индекс из {} кадров. Шаг и пауза выбирают последний PTS не позднее курсора.",
                                    asset.display_name,
                                    index.len()
                                ),
                            );
                        }
                        frame.use_index(index, proxy)?
                    }
                    Some(Err(error)) => {
                        store_status(
                            "Упрощено",
                            format!(
                                "Нет точного индекса: {error}. Используется обычный предпросмотр."
                            ),
                        );
                        frame
                    }
                    None => {
                        store_status(
                            "Индекс",
                            "Индекс кадров в фоне; до окончания предпросмотр приблизительный."
                                .into(),
                        );
                        frame
                    }
                }
            } else {
                frame
            };
            let placement = clip.placement_at(source, canvas, time);
            let part = PreviewPart {
                id: clip.id,
                source,
                gain: clip.video_gain(time),
                placement: placement.frame,
                opacity: placement.opacity,
            };
            Some((part, frame))
        };
        let mut stack = Vec::new();
        let mut requested = Vec::new();
        let mut count = 0;
        for track in self.st.doc.timeline.video_tracks() {
            let Some(visual) = track.visual_at(time) else {
                continue;
            };
            let (mut second, mix) = visual
                .incoming
                .map_or((None, 0.0), |(clip, p)| (make(clip), p));
            let mut first = make(visual.clip);
            let take = |part: &mut Option<(PreviewPart, VideoFrame)>, count: &mut usize| {
                if let Some((part, frame)) = part.take() {
                    *count += 1;
                    if *count <= DECODERS {
                        return Some((part, frame));
                    }
                }
                None
            };
            let prior = take(&mut first, &mut count).map(|(part, frame)| {
                requested.push((part.id, frame));
                part
            });
            let next = take(&mut second, &mut count).map(|(part, frame)| {
                requested.push((part.id, frame));
                part
            });
            if prior.is_some() || next.is_some() {
                stack.push((track.id, prior, next, visual.incoming.is_some(), mix));
            }
        }
        self.player.timing.pulse(ctx, &active, fast);
        self.st.preview_media = status;
        let wanted = requested.iter().map(|(id, _)| *id).collect::<HashSet<_>>();
        let mut pending = 0;
        self.player.videos.retain(|id, v| {
            if wanted.contains(id) {
                return true;
            }
            v.stream = None;
            v.opening = None;
            if let Some((_, job)) = &v.seek {
                job.cancel();
                if matches!(job.rx.try_recv(), Err(TryRecvError::Empty)) {
                    pending += 1;
                    return true;
                }
            }
            false
        });

        let shown = requested.len();
        for (id, frame) in requested {
            if let Some(v) = self.player.videos.get_mut(&id) {
                v.update(ctx, Some(frame), stream_video);
            } else if self.player.videos.len() < DECODERS {
                self.player
                    .videos
                    .entry(id)
                    .or_default()
                    .update(ctx, Some(frame), stream_video);
            }
        }
        self.st.preview_budget = (count > DECODERS).then_some((shown, count));
        self.st.preview_layers.clear();
        let mut blended = HashSet::new();
        let videos = &self.player.videos;
        for (row, old, next, dissolve, mix) in stack.into_iter().rev() {
            if dissolve {
                let raster = |p: Option<PreviewPart>| {
                    let p = p?;
                    let v = videos.get(&p.id).filter(|v| v.display)?;
                    Some(Raster {
                        image: v.image.as_deref()?,
                        source: p.source,
                        placement: p.placement,
                        gain: p.gain,
                        opacity: p.opacity,
                    })
                };
                let (a, b) = (raster(old), raster(next));
                if a.is_none() && b.is_none() {
                    continue;
                }
                let generation = |p: Option<PreviewPart>| {
                    let p = p?;
                    let v = videos.get(&p.id).filter(|v| v.display)?;
                    v.image.as_ref().map(|_| (p, v.generation))
                };
                let key = DissolveKey {
                    canvas,
                    outgoing: generation(old),
                    incoming: generation(next),
                    mix,
                };
                let texture = match self.player.dissolves.entry(row) {
                    std::collections::hash_map::Entry::Occupied(mut entry) => {
                        let (prior, texture) = entry.get_mut();
                        if *prior != key {
                            texture.set(
                                crate::composite::dissolve(canvas, a, b, mix),
                                egui::TextureOptions::default(),
                            );
                            *prior = key;
                        }
                        texture.clone()
                    }
                    std::collections::hash_map::Entry::Vacant(entry) => {
                        let image = crate::composite::dissolve(canvas, a, b, mix);
                        let texture =
                            ctx.load_texture("dissolve", image, egui::TextureOptions::default());
                        entry.insert((key, texture.clone()));
                        texture
                    }
                };
                blended.insert(row);
                self.st.preview_layers.push(Layer {
                    texture,
                    source: canvas,
                    gain: 1.0,
                    opacity: 100.0,
                    placement: freecut_core::CompositePlacement {
                        source: [0, 0, canvas[0], canvas[1]],
                        offset: [0, 0],
                        size: canvas,
                        opacity: 100,
                    },
                });
            } else if let Some(p) = old
                && let Some(texture) = videos
                    .get(&p.id)
                    .filter(|v| v.display)
                    .and_then(|v| v.texture.clone())
            {
                self.st.preview_layers.push(Layer {
                    texture,
                    source: p.source,
                    placement: p.placement,
                    gain: p.gain,
                    opacity: p.opacity,
                });
            }
        }
        self.player.dissolves.retain(|id, _| blended.contains(id));
        if let Some(err) = self.player.videos.values_mut().find_map(|v| v.error.take()) {
            self.st.notice = Some(err);
        }
        if pending > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(25));
        }
    }
    /// A single sample-clock session with audio prepared beyond the cursor.
    fn update_audio(&mut self) {
        use freecut_core::audio::{AudioClipPlan, at};
        if self.player.audio_scene != Some(self.st.sound_revision) {
            let first = at(self.st.playhead);
            let end = at(self.st.duration());
            let mut desired = Vec::new();
            for (meter, track) in self.st.doc.timeline.tracks.iter().enumerate() {
                for clip in &track.clips {
                    if let Some(plan) = AudioClipPlan::audible(track, clip)
                        && let Some(asset) = self.st.doc.asset(plan.asset)
                        && asset.has_audio
                    {
                        desired.push(freecut_audio::SourceRequest {
                            path: asset.path.clone(),
                            plan,
                            meter,
                        });
                    }
                }
            }
            let scene = AudioScene {
                end,
                master: self.st.doc.timeline.master_gain,
                sources: desired,
            };
            if self.player.audio_spec.as_ref() != Some(&scene) {
                self.stop_audio();
                self.st.mix.error = None;
                if scene.sources.iter().any(|source| source.plan.end > first) {
                    self.ensure_audio_player();
                    if let Some(player) = &self.player.audio {
                        player
                            .transport
                            .start(first, end, scene.sources.clone(), scene.master);
                        self.player.audio_bound = true;
                    }
                }
                self.player.audio_spec = Some(scene);
            }
            self.player.audio_scene = Some(self.st.sound_revision);
        }
        self.st.mix.unavailable = self.player.audio_failed;
        if let Some(player) = &self.player.audio
            && self.player.audio_bound
        {
            let audio = &player.transport;
            self.st.mix.buffering = audio.state() == freecut_audio::State::Buffering;
            self.st.mix.limited = audio.limited();
            self.st.mix.meters = audio.meters();
            if let Some(e) = audio.take_error() {
                self.st.mix.error = Some(format!("Аудио предпросмотра недоступно для клипа: {e}"));
            }
        }
    }

    fn stop_audio(&mut self) {
        if self.player.audio_bound
            && let Some(audio) = &self.player.audio
        {
            audio.transport.pause();
        }
        self.player.audio_scene = None;
        self.player.audio_spec = None;
        self.player.audio_bound = false;
        self.st.mix.buffering = false;
        self.st.mix.limited = false;
        self.st.mix.meters = Default::default();
    }

    fn ensure_audio_player(&mut self) {
        if self.player.audio.is_some() || self.player.audio_failed {
            return;
        }
        // All automated QA uses Transport::headless, never the user's speakers.
        if cfg!(test) || std::env::var_os("FLOWCUT_NO_AUDIO_DEVICE").is_some() {
            self.player.audio_failed = true;
            return;
        }
        match freecut_audio::AudioPlayer::open() {
            Ok(player) => self.player.audio = Some(player),
            Err(error) => {
                self.player.audio_failed = true;
                self.st.mix.error = Some(format!("Аудиовыход недоступен: {error}"));
            }
        }
    }

    fn update_imports(&mut self, ctx: &Context) {
        if let Some(rx) = &self.imports {
            loop {
                match rx.try_recv() {
                    Ok(ImportEvent::Assets(results, destination)) => {
                        let mut next_starts = HashMap::new();
                        for result in results {
                            match result {
                                Ok((asset, thumbnail)) => {
                                    let id = asset.id;
                                    if let Some(image) = thumbnail {
                                        self.st
                                            .thumbs
                                            .insert(id, artwork_texture(ctx, id, "thumb", image));
                                    }
                                    self.st.doc.assets.push(asset);
                                    self.st.changed();
                                    if let Some(destination) = destination {
                                        self.st.insert_dropped_asset(
                                            id,
                                            destination,
                                            &mut next_starts,
                                        );
                                    }
                                }
                                Err(error) => self.st.notice = Some(error),
                            }
                        }
                    }
                    Ok(ImportEvent::Waveform(id, image)) => {
                        self.st
                            .waves
                            .insert(id, artwork_texture(ctx, id, "wave", image));
                    }
                    Err(TryRecvError::Empty) => return,
                    Err(TryRecvError::Disconnected) => break,
                }
            }
            self.imports = None;
            self.st.importing = false;
        }
        if self.st.pending_import.is_empty() {
            return;
        }
        if ["ffprobe", "ffmpeg"]
            .iter()
            .any(|name| freecut_media::probe::find_tool(name).is_none())
        {
            self.st.notice = Some(freecut_media::Error::ToolchainMissing.to_string());
            self.st.pending_import.clear();
            return;
        }
        let batches = std::mem::take(&mut self.st.pending_import);
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        match std::thread::Builder::new()
            .name("flowcut_import".into())
            .spawn(move || {
                for batch in batches {
                    let results: Vec<_> = batch.paths.into_iter().map(import_asset).collect();
                    let audio: Vec<_> = results
                        .iter()
                        .filter_map(|result| result.as_ref().ok())
                        .map(|(asset, _)| asset)
                        .filter(|asset| asset.has_audio)
                        .cloned()
                        .collect();
                    if tx
                        .send(ImportEvent::Assets(results, batch.destination))
                        .is_err()
                    {
                        return;
                    }
                    repaint.request_repaint();
                    for asset in audio {
                        if let Some(image) = asset_waveform(&asset) {
                            if tx.send(ImportEvent::Waveform(asset.id, image)).is_err() {
                                return;
                            }
                            repaint.request_repaint();
                        }
                    }
                }
                drop(tx);
                repaint.request_repaint();
            }) {
            Ok(_) => {
                self.imports = Some(rx);
                self.st.importing = true;
            }
            Err(error) => self.st.notice = Some(error.to_string()),
        }
    }

    fn reload_thumbnails(&mut self, ctx: &Context) {
        let assets = self.st.doc.assets.clone();
        self.st.thumbs.clear();
        self.st.waves.clear();
        if assets.is_empty() {
            self.thumbnails = None;
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        self.thumbnails = std::thread::Builder::new()
            .name("flowcut_thumbnails".into())
            .spawn(move || {
                for asset in assets.into_iter().filter(|asset| asset.path.is_file()) {
                    if let Some(image) = asset_thumbnail(&asset) {
                        if tx.send(Art::Thumbnail(asset.id, image)).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                    }
                    if asset.has_audio
                        && let Some(image) = asset_waveform(&asset)
                    {
                        if tx.send(Art::Waveform(asset.id, image)).is_err() {
                            break;
                        }
                        repaint.request_repaint();
                    }
                }
            })
            .ok()
            .map(|_| rx);
    }

    fn poll_thumbnails(&mut self, ctx: &Context) {
        if let Some(rx) = &self.thumbnails {
            for art in rx.try_iter() {
                match art {
                    Art::Thumbnail(id, image) => {
                        self.st
                            .thumbs
                            .insert(id, artwork_texture(ctx, id, "thumb", image));
                    }
                    Art::Waveform(id, image) => {
                        self.st
                            .waves
                            .insert(id, artwork_texture(ctx, id, "wave", image));
                    }
                }
            }
        }
    }
    /// Движение плейхеда во время воспроизведения.
    fn advance_playhead(&mut self, dt: f64) {
        if !(self.st.playing && self.st.duration() > 0.0) {
            return;
        }
        if self.player.audio_bound
            && let Some(player) = &self.player.audio
        {
            self.st.playhead = freecut_core::audio::time(player.transport.cursor());
        } else if self.player.audio_scene.is_some() {
            self.st.playhead += dt;
        }
        let end = self.st.duration();
        if self.st.playhead >= end {
            self.st.playhead = end;
            self.st.playing = false; // автостоп в конце, без зацикливания
        }
    }

    /// Глобальные хоткеи.
    fn hotkeys(&mut self, ctx: &Context) {
        let wants_kb = ctx.text_edit_focused();
        let duration = self.st.duration();
        let frame_step = self.st.frame_step();

        ctx.input(|i| {
            if i.modifiers.ctrl {
                if i.key_pressed(egui::Key::S) {
                    self.st.project.action = Some(if i.modifiers.shift {
                        ProjectAction::SaveAs
                    } else {
                        ProjectAction::Save
                    });
                } else if i.key_pressed(egui::Key::E) {
                    self.st.project.export_open = !self.st.project.export_open;
                } else if i.key_pressed(egui::Key::O) {
                    self.st.project.action = Some(ProjectAction::Open);
                } else if i.key_pressed(egui::Key::N) {
                    self.st.project.action = Some(ProjectAction::New);
                } else if i.key_pressed(egui::Key::I) {
                    self.st.want_import = true;
                } else if !wants_kb && self.st.trim.is_none() {
                    if i.key_pressed(egui::Key::Z) && !i.modifiers.shift {
                        self.st.undo();
                    } else if i.key_pressed(egui::Key::Z) || i.key_pressed(egui::Key::Y) {
                        self.st.redo();
                    } else if i.key_pressed(egui::Key::B) {
                        self.st.split_or_media();
                    } else if i.key_pressed(egui::Key::C) {
                        self.st.copy_selected();
                    } else if i.key_pressed(egui::Key::V) {
                        self.st.paste(false);
                    } else if i.key_pressed(egui::Key::D) {
                        self.st.paste(true);
                    }
                }
                return;
            }

            if i.key_pressed(egui::Key::Escape) {
                self.st.renaming = false;
                self.st.clear_selection();
            }

            if wants_kb || self.st.trim.is_some() {
                return; // рядом с текстовыми полями глобальные хоткеи не срабатывают
            }
            if i.key_pressed(egui::Key::Space) {
                self.st.toggle_playback();
            } else if i.key_pressed(egui::Key::S) {
                self.st.split_or_media();
            } else if i.key_pressed(egui::Key::Delete) {
                self.st.delete_or_media(!i.modifiers.shift);
            } else if i.key_pressed(egui::Key::ArrowLeft) {
                self.st.seek(self.st.playhead - frame_step);
            } else if i.key_pressed(egui::Key::ArrowRight) {
                self.st.seek(self.st.playhead + frame_step);
            } else if i.key_pressed(egui::Key::Home) {
                self.st.seek(0.0);
            } else if i.key_pressed(egui::Key::End) {
                self.st.seek(duration);
            } else if i.key_pressed(egui::Key::J) {
                self.st.seek(self.st.playhead - frame_step * 10.0);
            } else if i.key_pressed(egui::Key::K) {
                self.st.playing = false;
            } else if i.key_pressed(egui::Key::L) {
                self.st.seek(self.st.playhead + frame_step * 10.0);
            }
        });
    }
}

impl eframe::App for FlowCutApp {
    #[cfg(windows)]
    fn raw_input_hook(&mut self, ctx: &Context, input: &mut egui::RawInput) {
        use windows_sys::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};

        if !input.dropped_files.is_empty()
            && let Some(rect) = input.viewport().inner_rect
            && let Some(native_scale) = input.viewport().native_pixels_per_point
        {
            // OLE передаёт winit файл, но при внешнем перетаскивании не обновляет
            // обычные события движения курсора окна.
            let mut point = POINT { x: 0, y: 0 };
            // GetCursorPos записывает данные в валидный указатель на POINT.
            if unsafe { GetCursorPos(&mut point) } != 0 {
                let scale = native_scale * ctx.zoom_factor();
                let pos =
                    egui::pos2(point.x as f32 / scale, point.y as f32 / scale) - rect.min.to_vec2();
                input.events.push(egui::Event::PointerMoved(pos));
            }
        }
    }

    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        ProjectUi::handle_close(&mut self.st, ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.editor_ui(ui);
    }
}

impl FlowCutApp {
    fn editor_ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();

        // Drag&drop файлов из ОС: собираем пути (импорт сразу же в этом кадре).
        let dropped: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_owned())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });

        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        self.advance_playhead(dt);
        if self.st.project.confirmation.is_none()
            && !self.st.project.recovery.open
            && !self.st.project.relink.open
            && self.st.pending_track_remove.is_none()
            && self.st.rename_track_buffer.is_none()
            && self.st.text.pending_remove.is_none()
            && self.st.text.rename.is_none()
        {
            self.hotkeys(&ctx);
        }
        self.st.refresh_video_sound();
        let replaced = ProjectUi::tick(&mut self.st, &ctx);
        if replaced {
            self.st.media_reset_requested = false;
            self.reset_media(&ctx);
        } else if std::mem::take(&mut self.st.media_reset_requested) {
            self.reset_media_paths(&ctx);
        }

        // Кнопка «Импортировать файлы» / Ctrl+I: системный диалог выбора файлов.
        if self.st.want_import {
            self.st.want_import = false;
            self.st.playing = false;
            self.stop_audio();
            let picked = rfd::FileDialog::new()
                .add_filter(
                    "Медиафайлы",
                    &[
                        "mp4", "mkv", "webm", "mov", "avi", "m4v", "mp3", "wav", "ogg", "m4a",
                        "aac", "flac", "opus", "png", "jpg", "jpeg", "bmp", "webp", "gif",
                    ],
                )
                .pick_files();
            if let Some(paths) = picked {
                self.st.pending_import.push(ImportBatch {
                    paths,
                    destination: None,
                });
            }
        }

        self.poll_thumbnails(&ctx);

        // Payload перетаскивания из медиатеки живёт ровно пока тянем мышь:
        // без этого «призрак» залип бы после отмененного дропа.
        let dnd_stale =
            ctx.input(|i| !i.pointer.is_decidedly_dragging() && !i.pointer.any_released());
        if dnd_stale {
            egui::DragAndDrop::clear_payload(&ctx);
        }

        if self.st.playing {
            ctx.request_repaint();
        }

        // The global bar spans the window. Keep the left rail, but reserve the full
        // bottom editing area before adding the right-side inspector or export pane.
        widgets::top_bar::show(ui, &mut self.st);
        widgets::top_bar::status(ui, &mut self.st);
        widgets::library::navigation(ui, &mut self.st);
        let destination = widgets::timeline::show(ui, &mut self.st);
        if !dropped.is_empty()
            && self.st.project.confirmation.is_none()
            && !self.st.project.closing
            && self.st.pending_track_remove.is_none()
            && self.st.rename_track_buffer.is_none()
        {
            tracing::info!(count = dropped.len(), "перетащены файлы");
            self.st.pending_import.push(ImportBatch {
                paths: dropped,
                destination,
            });
        }
        self.update_imports(&ctx);
        crate::color_ui::pulse(&ctx, &mut self.st);
        crate::mix_ui::pulse(&ctx, &mut self.st);
        widgets::library::show(ui, &mut self.st);
        if self.st.project.export_open {
            ProjectUi::show_export(ui, &mut self.st);
        } else {
            widgets::inspector::show(ui, &mut self.st);
        }
        // Resolve the newly selected clip and any A/B or color commit before
        // painting pixels, so labels and the texture never describe different grades.
        self.st.refresh_video_sound();
        if std::mem::take(&mut self.st.media_reset_requested) {
            self.reset_media_paths(&ctx);
        }
        self.update_preview(&ctx);
        self.st.update_caption_image(&ctx);
        widgets::preview::show(ui, &mut self.st);
        self.st.refresh_video_sound();
        crate::recovery_ui::dialog(ui, &mut self.st);
        crate::relink_ui::dialog(ui, &mut self.st);
        if ProjectUi::confirmation(ui, &mut self.st) {
            self.reset_media(&ctx);
        }
    }
}

impl VideoPlayer {
    fn update(&mut self, ctx: &Context, frame: Option<VideoFrame>, playing: bool) {
        let Some(frame) = frame else {
            self.stream = None;
            self.opening = None;
            self.session = None;
            self.static_frame = None;
            self.clip = None;
            self.texture = None;
            self.image = None;
            return;
        };
        self.clip = Some(frame.clip_id);
        if playing && !frame.still {
            if let Some((_, job)) = &self.seek {
                job.cancel();
                if matches!(job.rx.try_recv(), Err(TryRecvError::Empty)) {
                    return;
                }
            }
            self.seek = None;
            self.stream_playback(ctx, &frame);
        } else {
            self.stream = None;
            self.opening = None;
            self.session = None;
            self.seek_static(ctx, &frame.path, frame.key);
        }
    }
    /// Воспроизведение: один ffmpeg-поток на клип, кадры в текстуру в реальном
    /// времени. При скрабе/переключении клипа поток перезапускается (троттлинг).
    fn stream_playback(&mut self, ctx: &Context, frame: &VideoFrame) {
        let VideoFrame {
            clip_id,
            key,
            path,
            size,
            speed,
            source_t,
            ..
        } = frame;
        let (clip, start, speed) = (*clip_id, *source_t, speed.clamp(0.25, 4.0));
        let indexed = key.indexed.is_some();
        let fps = if indexed {
            f64::from(frame.timeline_fps)
        } else {
            frame.fps
        };
        let factors = if indexed { speed } else { 1.0 };
        let same_source = |s: StreamSession| {
            s.clip == clip
                && s.indexed == indexed
                && s.proxy == key.proxy
                && s.media_token == key.media_token
                && s.fps == fps
                && (s.speed - speed).abs() < 1e-6
                && s.filters == key.filters
        };
        if let Some((session, job)) = &self.opening {
            let valid = same_source(*session) && !job.cancelled();
            let session = *session;
            if !valid {
                job.cancel();
            }
            match job.rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(result) if valid => {
                    self.opening = None;
                    match result {
                        Ok(stream) => {
                            self.stream = Some(stream);
                            self.session = Some(session);
                        }
                        Err(error) => {
                            self.error =
                                Some(format!("Не удалось запустить цветное превью: {error}"));
                        }
                    }
                }
                _ => {
                    self.opening = None;
                }
            }
        }
        let same = self.session.is_some_and(same_source);
        let alive = same
            && self
                .stream
                .as_ref()
                .zip(self.session)
                .is_some_and(|(decoder, s)| {
                    let expected = s.start + decoder.frames_decoded() as f64 * factors / fps;
                    (start - expected).abs() <= 0.65 * speed.max(1.)
                        || (indexed
                            && decoder.finished()
                            && decoder.frames_decoded() > 0
                            && expected <= start)
                });
        let throttled = self
            .last_restart
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(300));
        if !alive && (!same || !throttled) {
            if !key.filters.grade.is_neutral() && throttled && self.stream.is_none() {
                return;
            }
            self.last_restart = Some(Instant::now());
            self.stream = None;
            self.session = None;
            self.display = false;
            let session = StreamSession {
                clip,
                start,
                fps,
                speed,
                indexed,
                filters: key.filters,
                proxy: key.proxy,
                media_token: key.media_token,
            };
            if !key.filters.grade.is_neutral() {
                let (path, key, size, phase, output_fps) = (
                    path.clone(),
                    *key,
                    *size,
                    frame.index_phase,
                    frame.timeline_fps,
                );
                match crate::timing_ui::Job::start(ctx, "flowcut_graded_stream", move |cancel| {
                    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        return Err("Отменено".into());
                    }
                    let opened = match key.indexed {
                        Some(p) => freecut_media::decoder::FrameStream::start_indexed(
                            &path,
                            p,
                            phase,
                            size,
                            output_fps,
                            speed,
                            key.filters,
                        ),
                        None => freecut_media::decoder::FrameStream::start_filtered(
                            &path,
                            key.time,
                            size,
                            fps,
                            speed,
                            key.filters,
                        ),
                    };
                    opened.map_err(|e| e.to_string())
                }) {
                    Ok(job) => self.opening = Some((session, job)),
                    Err(e) => self.error = Some(e.to_string()),
                }
                return;
            }
            let opened = match key.indexed {
                Some(p) => freecut_media::decoder::FrameStream::start_indexed(
                    path,
                    p,
                    frame.index_phase,
                    *size,
                    frame.timeline_fps,
                    speed,
                    key.filters,
                ),
                None => freecut_media::decoder::FrameStream::start_filtered(
                    path,
                    key.time,
                    *size,
                    fps,
                    speed,
                    key.filters,
                ),
            };
            match opened {
                Ok(stream) => {
                    self.stream = Some(stream);
                    self.session = Some(session);
                }
                Err(error) => tracing::warn!(%error,"не удалось запустить видеопоток"),
            }
        }

        if let Some((stream, session)) = self.stream.as_ref().zip(self.session) {
            let max = if session.indexed {
                (((start - session.start) / session.speed) * session.fps + 1e-8)
                    .floor()
                    .max(0.0) as u64
            } else {
                u64::MAX
            };
            if let Some(frame) = stream.take_frame_through(max) {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [stream.width as usize, stream.height as usize],
                    &frame.rgba,
                );
                self.set_preview_image(ctx, std::sync::Arc::new(image));
                self.display = true;
                self.static_frame = None;
            }
        }
    }

    /// Пауза: показать точный кадр момента `t` через фоновый ffmpeg seek
    /// (один процесс одновременно, результат подхватывается в следующих кадрах).
    fn seek_static(&mut self, ctx: &Context, path: &std::path::Path, key: FrameKey) {
        self.display = self.static_frame == Some(key) && self.image.is_some();
        if let Some((requested, job)) = &self.seek {
            let requested = *requested;
            let is_current = requested == key && !job.cancelled();
            if !is_current {
                job.cancel();
            }
            match job.rx.try_recv() {
                Err(TryRecvError::Empty) if is_current => return,
                Err(TryRecvError::Empty) => {}
                settled => {
                    self.seek = None;
                    if is_current {
                        self.static_frame = Some(key);
                        match settled {
                            Ok(Ok(image)) => {
                                let image = std::sync::Arc::new(image);
                                self.recent.push_front((key, image.clone()));
                                self.recent.truncate(6);
                                self.set_preview_image(ctx, image);
                                self.display = true;
                            }
                            Ok(Err(error)) => {
                                self.display = false;
                                self.image = None;
                                self.error = Some(format!("Кадр недоступен: {error}"));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if self.static_frame == Some(key) {
            return;
        }
        if let Some(p) = self.recent.iter().position(|(k, _)| *k == key)
            && let Some((_, image)) = self.recent.remove(p)
        {
            self.recent.push_front((key, image.clone()));
            self.set_preview_image(ctx, image);
            self.static_frame = Some(key);
            self.display = true;
            return;
        }
        if self.seek.is_some() {
            return;
        }
        let path = path.to_owned();
        match crate::timing_ui::Job::start(ctx, "flowcut_seek", move |cancel| {
            let png = match key.indexed {
                Some(picture) => freecut_media::snapshot::snapshot_exact_filtered(
                    &path,
                    picture,
                    key.filters,
                    cancel,
                ),
                None => freecut_media::snapshot::snapshot_cancelable(
                    &path,
                    key.time,
                    key.filters,
                    cancel,
                ),
            }
            .map_err(|e| e.to_string())?;
            decode_png(&png).ok_or_else(|| "Не удалось декодировать PNG".into())
        }) {
            Ok(job) => self.seek = Some((key, job)),
            Err(error) => self.error = Some(error.to_string()),
        }
    }
    /// Обновить/создать текстуру превью.
    fn set_preview_image(&mut self, ctx: &Context, image: std::sync::Arc<egui::ColorImage>) {
        let size = image.size;
        self.image = Some(image.clone());
        self.generation = self.generation.wrapping_add(1);
        if let Some(tex) = &mut self.texture
            && tex.size() == size
        {
            tex.set(image, egui::TextureOptions::default());
            return;
        }
        self.texture =
            Some(ctx.load_texture("preview_frame", image, egui::TextureOptions::default()));
    }
}

impl FlowCutApp {
    fn reset_media_paths(&mut self, ctx: &Context) {
        self.st.playing = false;
        self.player = Player::default();
        self.st.preview_layers.clear();
        self.st.thumbs.clear();
        self.st.waves.clear();
        self.reload_thumbnails(ctx);
        ctx.request_repaint();
    }

    fn reset_media(&mut self, ctx: &Context) {
        self.st.playing = false;
        self.st.importing = false;
        self.st.preview_layers.clear();
        self.player = Player::default();
        self.st.text = crate::text_ui::State::default();
        self.st.color = crate::color_ui::State::default();
        self.st.mix = crate::mix_ui::State::default();
        self.st.linked_sound_dirty = true;
        self.st.refresh_video_sound();
        self.imports = None;
        self.reload_thumbnails(ctx);
        ctx.request_repaint();
    }
}

pub(crate) fn import_asset(path: PathBuf) -> ImportResult {
    let error = |message: &str| format!("{}: {message}", path.display());
    let info = freecut_media::probe::probe(&path).map_err(|err| error(&err.to_string()))?;
    let kind = if info.has_video {
        match freecut_media::probe::guess_kind(&path) {
            AssetKind::Image => AssetKind::Image,
            _ => AssetKind::Video,
        }
    } else {
        AssetKind::Audio
    };
    let duration = if kind == AssetKind::Image {
        IMAGE_DEFAULT_DURATION
    } else if info.duration > 0.0 {
        info.duration
    } else {
        return Err(error("не удалось определить длительность"));
    };
    let mut asset = Asset::new(kind, path);
    asset.width = info.width;
    asset.height = info.height;
    asset.fps = info.fps;
    asset.has_audio = info.has_audio;
    asset.transfer = info.transfer;
    asset.duration = duration;
    let thumbnail = if info.has_video {
        let png = freecut_media::artwork::thumbnail(&asset)
            .map_err(|err| format!("{}: {err}", asset.path.display()))?;
        Some(
            decode_png(&png)
                .ok_or_else(|| format!("{}: кадр не декодируется как PNG", asset.path.display()))?,
        )
    } else {
        None
    };
    Ok((asset, thumbnail))
}

fn asset_thumbnail(asset: &Asset) -> Option<egui::ColorImage> {
    if asset.kind == AssetKind::Audio {
        return None;
    }
    let png = freecut_media::artwork::thumbnail(asset).ok()?;
    decode_png(&png)
}
fn asset_waveform(asset: &Asset) -> Option<egui::ColorImage> {
    decode_png(&freecut_media::artwork::waveform(asset).ok()?)
}

fn artwork_texture(ctx: &Context, id: Id, kind: &str, image: egui::ColorImage) -> TextureHandle {
    ctx.load_texture(
        format!("{kind}_{}", id.simple()),
        image,
        egui::TextureOptions::default(),
    )
}
/// Декодировать PNG-байты (ffprobe кадр) в текстуру egui.
fn decode_png(png: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(png).ok()?;
    let rgba = img.to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // тесты вправе паниковать
    use freecut_core::new_id;

    use super::*;

    #[derive(Debug)]
    struct Dropped(PathBuf);

    #[test]
    fn seek_does_not_apply_delayed_response_for_same_asset_or_cancelled_scrub() {
        let ctx = egui::Context::default();
        let mut video = VideoPlayer::default();
        let key = FrameKey {
            asset: new_id(),
            time: 0.125,
            filters: Default::default(),
            indexed: None,
            proxy: false,
            media_token: None,
        };
        let future = FrameKey { time: 0.75, ..key };
        // Hold back the response to exercise cancellation both before and after
        // a worker may finish decoding. The asset is the same, only time changed.
        let (release, wait) = std::sync::mpsc::channel();
        let (finished, done) = std::sync::mpsc::channel();
        let answer = crate::timing_ui::Job::start(&ctx, "r5-stale-qa", move |_| {
            let _ = wait.recv();
            let _ = finished.send(());
            Ok(egui::ColorImage::filled([2, 2], egui::Color32::RED))
        })
        .unwrap();
        video.seek = Some((key, answer));
        let path = std::path::Path::new("r5-nonexistent-synthetic-fixture.mp4");
        video.seek_static(&ctx, path, future);
        assert!(video.seek.as_ref().is_some_and(|(_, j)| j.cancelled()));
        release.send(()).unwrap();
        done.recv_timeout(std::time::Duration::from_secs(2))
            .unwrap();
        let until = Instant::now() + std::time::Duration::from_secs(2);
        while video.seek.as_ref().is_some_and(|(k, _)| *k == key) {
            video.seek_static(&ctx, path, future);
            assert!(Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(!video.display);
        assert!(video.image.is_none());
        assert!(video.recent.is_empty());
    }

    impl egui::DroppedFile for Dropped {
        fn path(&self) -> &std::path::Path {
            &self.0
        }

        fn bytes(&self) -> Result<Vec<u8>, String> {
            std::fs::read(&self.0).map_err(|error| error.to_string())
        }
    }

    #[test]
    fn editor_imports_local_media_previews_it_and_runs_edit_shortcuts() {
        let Some(ffmpeg) = freecut_media::probe::find_tool("ffmpeg") else {
            return;
        };
        if freecut_media::probe::find_tool("ffprobe").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("flowcut-ui-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Исходник.mp4");
        let result = std::process::Command::new(ffmpeg)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=320x180:r=30",
                "-t",
                "2",
                "-c:v",
                "mpeg4",
            ])
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let ctx = Context::default();
        theme::install(&ctx);
        let mut app = FlowCutApp {
            st: UiState::new(),
            player: Player::default(),
            imports: None,
            thumbnails: None,
            last_tick: Instant::now(),
        };
        let frame = |app: &mut FlowCutApp, mut input: egui::RawInput| {
            input.screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 720.0),
            ));
            ctx.run_ui(input, |ui| app.editor_ui(ui))
                .textures_delta
                .clear();
        };
        let wait_until = |app: &mut FlowCutApp, ready: fn(&FlowCutApp) -> bool| {
            let start = Instant::now();
            while !ready(app) && start.elapsed().as_secs_f64() < 5.0 {
                frame(app, Default::default());
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(ready(app), "{:?}", app.st.notice);
        };
        frame(
            &mut app,
            egui::RawInput {
                dropped_files: vec![
                    std::sync::Arc::new(Dropped(dir.join("missing.mp4"))),
                    std::sync::Arc::new(Dropped(file.clone())),
                ],
                ..Default::default()
            },
        );
        wait_until(&mut app, |app| !app.st.importing);
        assert_eq!(app.st.doc.assets.len(), 1);
        assert_eq!(app.st.duration(), 0.0);
        assert!(
            app.st
                .notice
                .as_ref()
                .is_some_and(|notice| notice.contains("missing.mp4"))
        );
        let id = app.st.doc.assets[0].id;
        assert!(app.st.thumbs.contains_key(&id));
        let _ = app.st.add_asset_to_timeline(id);
        wait_until(&mut app, |app| !app.st.preview_layers.is_empty());
        app.st.seek(0.75);
        let key = |app: &mut FlowCutApp, key, modifiers| {
            frame(
                app,
                egui::RawInput {
                    events: vec![
                        egui::Event::ModifiersChanged(modifiers),
                        egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: true,
                            repeat: false,
                            modifiers,
                        },
                    ],
                    ..Default::default()
                },
            );
        };
        key(&mut app, egui::Key::S, egui::Modifiers::NONE);
        assert_eq!(app.st.doc.timeline.tracks[0].clips.len(), 2);
        key(&mut app, egui::Key::Delete, egui::Modifiers::NONE);
        assert_eq!(app.st.duration(), 0.75);
        key(&mut app, egui::Key::Z, egui::Modifiers::CTRL);
        assert_eq!(app.st.duration(), 2.0);
        key(&mut app, egui::Key::Y, egui::Modifiers::CTRL);
        assert_eq!(app.st.duration(), 0.75);
        key(&mut app, egui::Key::Space, egui::Modifiers::NONE);
        assert!(app.st.playing);
        assert_eq!(app.st.playhead, 0.0);
        wait_until(&mut app, |app| {
            app.player.videos.values().any(|v| {
                v.stream
                    .as_ref()
                    .is_some_and(|stream| stream.frames_decoded() > 0)
            })
        });
        key(&mut app, egui::Key::K, egui::Modifiers::NONE);
        assert!(!app.st.playing);

        // Drop two native files directly onto the video lane at a later time.
        frame(
            &mut app,
            egui::RawInput {
                events: vec![egui::Event::PointerMoved(egui::pos2(450.0, 550.0))],
                dropped_files: vec![
                    std::sync::Arc::new(Dropped(file.clone())),
                    std::sync::Arc::new(Dropped(file.clone())),
                ],
                ..Default::default()
            },
        );
        wait_until(&mut app, |app| !app.st.importing);
        let clips = &app.st.doc.timeline.tracks[0].clips;
        assert_eq!(clips.len(), 3, "{:?}", app.st.notice);
        assert!((3.0..4.5).contains(&clips[1].track_start));
        assert!((clips[2].track_start - clips[1].end()).abs() < 1e-6);
        // Real source, multilayer preview and an overflowing timeline. The
        // fifth active source is omitted only in preview; a hidden top row
        // must never spend a decoder slot.
        for _ in 0..5 {
            app.st.add_track(TrackKind::Video);
            let lane = app.st.doc.timeline.tracks[0].id;
            assert!(app.st.insert_clip(id, lane, 1.0).is_some());
        }
        let hidden = app.st.doc.timeline.tracks[0].clips[0].id;
        let hidden_row = app.st.doc.timeline.tracks[0].id;
        app.st.toggle_track_visibility(hidden_row);
        app.st.seek(0.25);
        wait_until(&mut app, |app| app.st.preview_layers.len() == 4);
        assert!(app.st.tracks_scroll_max > 0.0);
        assert_eq!(app.player.videos.len(), 4);
        assert!(!app.player.videos.contains_key(&hidden));
        assert_eq!(app.st.preview_budget, Some((4, 5)));
        drop(app);
        // Seek worker may still be releasing the input file.
        for _ in 0..50 {
            if std::fs::remove_file(&file).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        std::fs::remove_dir(dir).unwrap();
    }

    fn clip(start: f64, dur: f64) -> Clip {
        let mut c = Clip::new(new_id());
        c.track_start = start;
        c.source_duration = dur;
        c
    }

    #[test]
    fn undo_redo_and_project_roundtrip_include_framing() {
        let mut st = UiState::new();
        st.doc = Document::new_empty();
        let mut a = Asset::new(AssetKind::Video, PathBuf::from("fixture.mp4"));
        a.duration = 2.;
        let id = a.id;
        st.doc.assets.push(a);
        let c = st.doc.make_clip(id).unwrap();
        let cid = c.id;
        st.doc.timeline.tracks[0].clips.push(c);
        st.set_canvas(freecut_core::Canvas::Square);
        let f = freecut_core::Framing {
            fill: true,
            x: 48,
            y: -10,
        };
        st.edit_framing(cid, freecut_core::Framing { x: 10, ..f }, true);
        st.edit_framing(cid, freecut_core::Framing { x: 30, ..f }, true);
        st.edit_framing(cid, f, true);
        st.end_framing_drag();
        st.undo();
        assert_eq!(
            st.doc.timeline.find_clip(cid).unwrap().framing,
            Default::default()
        );
        st.undo();
        assert_eq!(st.doc.timeline.canvas, freecut_core::Canvas::Wide);
        st.redo();
        st.redo();
        assert_eq!(st.doc.timeline.canvas, freecut_core::Canvas::Square);
        let file = std::env::temp_dir().join(format!("fc-frame-{}.flowcut", new_id()));
        freecut_core::project::write_json(&file, &st.doc).unwrap();
        let doc = freecut_core::project::open(&file).unwrap();
        assert_eq!(doc.timeline.canvas, freecut_core::Canvas::Square);
        assert_eq!(doc.timeline.find_clip(cid).unwrap().framing, f);
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn plan_appends_magnetically_to_last_clip() {
        let clips = vec![clip(0.0, 5.0), clip(5.0, 4.0)];
        let (start, idx) = plan_clips(&clips, 3.0, 100.0, true);
        assert!(
            (start - 9.0).abs() < 1e-9,
            "виток к концу, получено {start}"
        );
        assert_eq!(idx, 2);
    }

    #[test]
    fn plan_midpoint_insert_before_next() {
        let clips = vec![clip(0.0, 5.0), clip(5.0, 4.0)];
        // t=4 — внутри первого клипа, но правее его «полу»:
        // вставка встык после первого (idx = 1), второй сдвигается на 2с.
        let (start, idx) = plan_clips(&clips, 2.0, 4.0, true);
        assert_eq!(idx, 1);
        assert!((start - 5.0).abs() < 1e-9, "start = {start}");
    }

    #[test]
    fn plan_drops_before_first_clip_magnetically() {
        let clips = vec![clip(30.0, 5.0)];
        // t=10 — до «полу» первого клипа: встаём в его начало.
        let (start, idx) = plan_clips(&clips, 2.0, 10.0, true);
        assert_eq!(idx, 0);
        assert!(start.abs() < 1e-9, "start = {start}");
    }

    #[test]
    fn plan_empty_track_places_under_cursor_and_append_snaps_to_zero() {
        let (start, idx) = plan_clips(&[], 2.0, 10.0, false);
        assert_eq!(idx, 0);
        assert!((start - 9.0).abs() < 1e-9, "центр под курсором = {start}");

        // append (t = INFINITY) на пустой дорожке — в начало.
        let (start, _) = plan_clips(&[], 2.0, f64::INFINITY, true);
        assert!((start - 0.0).abs() < 1e-9, "start = {start}");
    }

    #[test]
    fn insert_clip_shifts_later_clips() {
        let mut st = UiState::new();
        st.doc.timeline.magnetic = true;
        let mut asset = Asset::new(AssetKind::Video, "a.mp4".into());
        asset.duration = 3.0;
        st.doc.assets.push(asset);
        let asset_id = st.doc.assets[0].id;
        let track_id = st.doc.timeline.tracks[0].id;
        st.doc.timeline.tracks[0].clips.push(clip(0.0, 5.0));
        st.doc.timeline.tracks[0].clips.push(clip(5.0, 4.0));

        // Вставка t=4 → между клипами: новый [5..8], второй сдвигается на 8.
        let clip_id = st.insert_clip(asset_id, track_id, 4.0).unwrap();
        let clips = &st.doc.timeline.tracks[0].clips;
        assert_eq!(clips.len(), 3);
        let new_one = clips.iter().find(|c| c.id == clip_id).unwrap();
        assert!((new_one.track_start - 5.0).abs() < 1e-9);
        assert!(
            (clips[2].track_start - 8.0).abs() < 1e-9,
            "сдвиг = {}",
            clips[2].track_start
        );
    }

    #[test]
    fn track_lock_guards_clip_operations_and_structural_undo() {
        let mut st = UiState::new();
        let base = st.doc.timeline.tracks[0].id;
        st.add_track(TrackKind::Video);
        let id = st.doc.timeline.tracks[0].id;
        assert_ne!(base, id);
        let mut piece = Clip::new(freecut_core::new_id());
        piece.source_duration = 5.0;
        let cid = piece.id;
        st.doc.timeline.tracks[0].clips.push(piece);
        st.rename_track(id, "B-roll");
        st.toggle_track_visibility(id);
        st.toggle_track_lock(id);
        st.select_only(cid);
        st.seek(2.0);
        st.update_clip(cid, |clip| clip.volume = 0.0);
        st.edit_framing(
            cid,
            freecut_core::Framing {
                fill: true,
                x: 0,
                y: 0,
            },
            false,
        );
        st.move_clip(cid, 6.0);
        st.split_at_playhead();
        st.delete_selected(true);
        assert_eq!(st.doc.timeline.tracks[0].clips.len(), 1);
        assert_eq!(st.doc.timeline.tracks[0].clips[0].track_start, 0.0);
        assert_eq!(st.doc.timeline.tracks[0].clips[0].volume, 1.0);
        assert!(!st.doc.timeline.tracks[0].clips[0].framing.fill);
        assert!(st.doc.timeline.tracks[0].locked);
        st.undo();
        assert!(!st.doc.timeline.tracks[0].locked);
        assert!(st.doc.timeline.tracks[0].hidden);
        st.undo();
        assert!(!st.doc.timeline.tracks[0].hidden);
        assert_eq!(st.doc.timeline.tracks[0].name, "B-roll");
        st.redo();
        assert!(st.doc.timeline.tracks[0].hidden);
        st.remove_track(id, false);
        assert_eq!(st.pending_track_remove, Some((id, 1, 0)));
        assert_eq!(st.doc.timeline.tracks[0].id, id);
        st.remove_track(id, true);
        assert_eq!(st.doc.timeline.tracks[0].id, base);
        st.undo();
        assert_eq!(st.doc.timeline.tracks[0].clips[0].id, cid);
    }

    #[test]
    fn transfer_undo_and_legacy_manual_audio_are_atomic() {
        let mut st = UiState::new();
        let base = st.doc.timeline.tracks[0].id;
        st.add_track(TrackKind::Video);
        let above = st.doc.timeline.tracks[0].id;
        let mut source = Asset::new(AssetKind::Video, "legacy.mp4".into());
        source.duration = 4.0;
        source.has_audio = true;
        let id = source.id;
        st.doc.assets.push(source);
        let Some(cid) = st.insert_clip(id, base, 0.0) else {
            panic!("import fixture")
        };
        let Some(mut manual) = st.doc.timeline.find_clip(cid).cloned() else {
            panic!("find fixture")
        };
        let custom = st.doc.timeline.audio_tracks().next().map(|t| t.id);
        let Some(row) = custom.and_then(|id| st.doc.timeline.track_index(id)) else {
            panic!("audio row")
        };
        manual.id = freecut_core::new_id();
        manual.audio_parent = Some(cid);
        st.doc.timeline.tracks[row].clips.push(manual);
        st.sync_video_sound();
        assert_eq!(
            1,
            st.doc
                .timeline
                .tracks
                .iter()
                .flat_map(|t| &t.clips)
                .filter(|c| c.audio_parent == Some(cid))
                .count()
        );
        st.doc.timeline.tracks[row].locked = true;
        st.move_clip_to(cid, above);
        assert!(st.doc.timeline.tracks[1].clips.iter().any(|c| c.id == cid));
        st.doc.timeline.tracks[row].locked = false;
        st.move_clip_to(cid, above);
        assert!(st.doc.timeline.tracks[0].clips.iter().any(|c| c.id == cid));
        st.undo();
        st.sync_video_sound();
        assert!(st.doc.timeline.tracks[1].clips.iter().any(|c| c.id == cid));
        assert_eq!(
            1,
            st.doc
                .timeline
                .tracks
                .iter()
                .flat_map(|t| &t.clips)
                .filter(|c| c.audio_parent == Some(cid))
                .count()
        );
    }

    #[test]
    fn studio_r7_mix_history_lock_and_reattach_keep_the_constant_gain() {
        use freecut_core::audio::GainDb;
        let mut st = UiState::new();
        let mut asset = Asset::new(AssetKind::Video, "r7-synthetic-fixture.mp4".into());
        asset.duration = 1.5;
        asset.has_audio = true;
        let id = asset.id;
        st.doc.assets.push(asset);
        let video = st.doc.timeline.tracks[0].id;
        let clip = st.insert_clip(id, video, 0.).unwrap();
        st.sync_video_sound();
        let row = st
            .doc
            .timeline
            .tracks
            .iter()
            .find(|t| t.video_sound)
            .unwrap()
            .id;
        let child = st
            .doc
            .timeline
            .tracks
            .iter()
            .find(|t| t.id == row)
            .unwrap()
            .clips[0]
            .id;
        let old_gain = GainDb::from_centidb(125);
        st.update_clip(clip, |c| c.normalize_gain = old_gain);
        st.sync_video_sound();
        assert_eq!(
            st.doc.timeline.find_clip(child).unwrap().normalize_gain,
            old_gain
        );
        st.detach_audio(child);
        let fresh = GainDb::from_centidb(325);
        st.update_clip(child, |c| c.normalize_gain = fresh);
        st.reattach_audio(child);
        assert_eq!(
            st.doc.timeline.find_clip(clip).unwrap().normalize_gain,
            fresh
        );
        st.undo();
        st.sync_video_sound();
        assert_eq!(
            st.doc.timeline.find_clip(child).unwrap().detached_parent,
            Some(clip)
        );
        assert_eq!(
            st.doc.timeline.find_clip(child).unwrap().normalize_gain,
            fresh
        );
        st.redo();
        st.sync_video_sound();
        assert_eq!(
            st.doc.timeline.find_clip(clip).unwrap().normalize_gain,
            fresh
        );
        let gain = GainDb::from_centidb(-600);
        st.set_mix_gain(Some(row), gain);
        st.set_mix_gain(None, gain);
        assert_eq!(st.doc.timeline.master_gain, gain);
        st.undo();
        assert_eq!(st.doc.timeline.master_gain, GainDb::default());
        st.undo();
        assert_eq!(
            st.doc
                .timeline
                .tracks
                .iter()
                .find(|t| t.id == row)
                .unwrap()
                .audio_gain,
            GainDb::default()
        );
        st.toggle_track_lock(row);
        st.set_mix_gain(Some(row), gain);
        assert_eq!(
            st.doc
                .timeline
                .tracks
                .iter()
                .find(|t| t.id == row)
                .unwrap()
                .audio_gain,
            GainDb::default()
        );
    }

    #[test]
    fn r4_key_drag_undo_lock_and_audio_reattach() {
        use freecut_core::animation::Property;
        let mut st = UiState::new();
        let mut source = Asset::new(AssetKind::Video, "r4-test.mp4".into());
        source.duration = 4.0;
        source.has_audio = true;
        let source_id = source.id;
        st.doc.assets.push(source);
        let lane = st.doc.timeline.tracks[0].id;
        let cid = st.insert_clip(source_id, lane, 0.0).unwrap();
        st.seek(0.4);
        st.edit_key_value(cid, Property::Volume, [0.4, 0.0], false, true);
        st.sync_video_sound();
        let child = st
            .doc
            .timeline
            .audio_tracks()
            .flat_map(|r| &r.clips)
            .find(|c| c.audio_parent == Some(cid))
            .unwrap()
            .id;
        let get = |st: &UiState, id| {
            st.doc
                .timeline
                .find_clip(id)
                .unwrap()
                .animation
                .volume
                .keys()
                .to_vec()
        };
        assert_eq!(get(&st, cid), get(&st, child));
        st.detach_audio(child);
        st.sync_video_sound();
        st.seek(1.0);
        for v in [0.6, 0.7, 0.8] {
            st.edit_key_value(cid, Property::Volume, [v, 0.0], true, false);
        }
        st.end_key_drag(cid, Property::Volume);
        assert_eq!(get(&st, cid).len(), 2);
        assert_eq!(get(&st, child).len(), 1);
        st.undo();
        assert_eq!(get(&st, cid).len(), 1);
        st.redo();
        assert_eq!(get(&st, cid).len(), 2);
        st.reattach_audio(child);
        assert_eq!(get(&st, child), get(&st, cid));
        assert_eq!(
            st.doc
                .timeline
                .audio_tracks()
                .flat_map(|r| &r.clips)
                .filter(|c| c.asset_id == source_id)
                .count(),
            1
        );
        st.toggle_track_lock(lane);
        st.edit_key_value(cid, Property::Volume, [0.3, 0.0], false, true);
        assert_eq!(get(&st, cid).last().map(|k| k.value[0]), Some(0.8));
    }

    #[test]
    fn video_sound_follows_move_until_detached_even_with_magnet() {
        let mut st = UiState::new();
        let mut asset = Asset::new(AssetKind::Video, "with-sound.mp4".into());
        asset.duration = 4.0;
        asset.has_audio = true;
        let asset_id = asset.id;
        st.doc.assets.push(asset);
        let video_id = st.add_asset_to_timeline(asset_id).unwrap();
        st.sync_video_sound();
        let audio = st
            .doc
            .timeline
            .tracks
            .iter()
            .find(|row| row.video_sound)
            .unwrap();
        let audio_id = audio.clips[0].id;
        assert!(st.doc.timeline.find_clip(video_id).unwrap().separate_audio);
        assert_eq!(audio.clips[0].audio_parent, Some(video_id));
        st.toggle_magnet();
        st.move_clip(video_id, 8.0);
        st.sync_video_sound();
        assert_eq!(
            st.doc.timeline.find_clip(video_id).unwrap().track_start,
            6.0
        );
        assert_eq!(
            st.doc.timeline.find_clip(audio_id).unwrap().track_start,
            6.0
        );
        st.detach_audio(audio_id);
        st.move_clip(video_id, 11.0);
        st.sync_video_sound();
        assert_eq!(
            st.doc.timeline.find_clip(video_id).unwrap().track_start,
            9.0
        );
        assert_eq!(
            st.doc.timeline.find_clip(audio_id).unwrap().track_start,
            6.0
        );
        assert_eq!(
            st.doc.timeline.find_clip(audio_id).unwrap().audio_parent,
            None
        );
    }
}
