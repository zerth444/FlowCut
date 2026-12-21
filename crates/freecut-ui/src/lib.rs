//! FlowCut UI: egui-интерфейс приложения.

pub mod app;
mod color_ui;
mod composite;
pub mod icons;
mod key_ui;
mod mix_ui;
mod project_ui;
#[cfg(test)]
mod r9_tests;
mod recovery_ui;
mod relink_ui;
mod text_ui;
pub mod theme;
mod timing_ui;
pub mod util;
pub mod widgets;

pub use app::FlowCutApp;
