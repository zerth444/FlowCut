//! FreeCut audio: микширование треков и воспроизведение единой звуковой
//! дорожки в превью (cpal).

pub mod error;
pub mod mixer;
pub mod player;

pub use error::{Error, Result};
pub mod transport;
pub use player::AudioPlayer;
pub use transport::{Consumer, SourceRequest, State, Transport};

#[cfg(test)]
mod integration_tests;
