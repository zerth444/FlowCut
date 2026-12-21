//! Панели приложения.

pub mod inspector;
pub mod library;
pub mod preview;
pub mod timeline;
pub mod top_bar;

use egui::{CornerRadius, Ui};

use crate::theme::Palette;

/// Панель-«карточка» с фоном и скруглением.
pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new()
        .fill(Palette::PANEL_UPPER)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(8, 5))
        .outer_margin(egui::Margin {
            left: 0,
            right: 0,
            top: 0,
            bottom: 2,
        })
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui);
        });
}

/// Shared title baseline: real heading and contextual metadata, not a clickable tab.
pub(super) fn zone_title(ui: &mut Ui, title: &str, detail: &str) {
    let (r, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 22.), egui::Sense::hover());
    let p = ui.painter_at(r);
    p.text(
        r.left_center(),
        egui::Align2::LEFT_CENTER,
        title,
        crate::theme::semibold(16.),
        Palette::TEXT,
    );
    if r.width() > 166. && !detail.is_empty() {
        p.text(
            r.right_center(),
            egui::Align2::RIGHT_CENTER,
            detail,
            crate::theme::numbers(11.),
            Palette::TEXT_DIM,
        );
    }
}
