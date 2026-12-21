//! FreeCut media: зондирование источников (ffprobe), декодирование превью,
//! генерация миниатюр и waveform, экспорт через ffmpeg.
//!
//! Связь с медиа-инструментами — через subprocess ffmpeg/ffprobe: это
//! изолирует падения декодеров от приложения и не привязывает сборку
//! к FFI-версиям libav.

mod animated_filter;
pub mod artwork;
pub mod audio;
mod bounded;
mod caption_input;
pub mod captions;
pub mod decoder;
pub mod error;
pub mod export;
mod grade;
pub mod probe;
pub mod proxy;
pub mod relink;
pub mod snapshot;
pub mod timing;

pub fn color_filter(filters: freecut_core::Filters) -> String {
    format!(
        "eq=brightness={}:contrast={}:saturation={}",
        filters.brightness, filters.contrast, filters.saturation
    )
}

pub use error::{Error, Result};
