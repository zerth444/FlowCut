//! FreeCut core: проект, таймлайн, эффекты, команды undo/redo.
//!
//! Крейт не зависит от GUI. Всё, что связано с моделью данных,
//! живёт здесь, чтобы её можно было покрыть unit-тестами и переиспользовать
//! в утилитах (CLI-экспорт и т.п.) без подтягивания egui.

pub mod animation;
pub mod audio;
pub mod captions;
pub mod color;
pub mod error;
pub mod framing;
pub mod srt;
pub use framing::{Canvas, CompositePlacement, Framing, Placement, Transform};
#[cfg(test)]
mod draft_tests;
pub mod drafts;
pub mod model;
pub mod project;
pub mod tracks;
pub use tracks::{TrackIssue, VisualAt};

pub use error::{Error, Result};
pub use model::*;
