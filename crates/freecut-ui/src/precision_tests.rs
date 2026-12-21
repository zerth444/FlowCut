//! Deterministic baseline native egui vs the production FlowCut paint wrapper.
#![allow(clippy::unwrap_used)]

use super::{Palette, install, precision_slider};
use egui::{
    Context, Event, Id, Key, Modifiers, Pos2, Rect, Slider,
    accesskit::{Action, ActionData, ActionRequest, Node, NodeId, Role, TreeId},
};

#[derive(Debug, PartialEq)]
struct Snapshot {
    value: u64,
    id: Id,
    rect: Rect,
    next_rect: Rect,
    focus: Option<Id>,
    hovered: bool,
    moving: bool,
    changed: bool,
    enabled: bool,
    rail: NodeId,
    node: Node,
}

struct SliderRun {
    ctx: Context,
    value: f64,
    skinned: bool,
    is_zoom: bool,
    tree: std::collections::HashMap<NodeId, Node>,
}

impl SliderRun {
    fn new(skinned: bool, is_zoom: bool) -> Self {
        let ctx = Context::default();
        ctx.enable_accesskit();
        install(&ctx);
        Self {
            ctx,
            value: if is_zoom { 90. } else { 0. },
            skinned,
            is_zoom,
            tree: Default::default(),
        }
    }

    fn frame(&mut self, mut events: Vec<Event>, enabled: bool, modifiers: Modifiers) -> Snapshot {
        events.insert(0, Event::ModifiersChanged(modifiers));
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(540., 220.))),
            focused: true,
            events,
            ..Default::default()
        };
        let mut response = None;
        let mut next_rect = Rect::NOTHING;
        let mut out = self.ctx.run_ui(input, |ui| {
            let moving = if self.is_zoom {
                Slider::new(&mut self.value, 2.0..=2400.0)
                    .logarithmic(true)
                    .show_value(false)
            } else {
                Slider::new(&mut self.value, -100.0..=100.0)
                    .step_by(1.0)
                    .text("X")
            };
            let previous = (
                ui.spacing().slider_rail_height,
                ui.visuals().widgets.clone(),
            );
            response = Some(if self.skinned {
                ui.add_enabled(enabled, precision_slider(moving))
            } else {
                ui.add_enabled(enabled, moving)
            });
            assert_eq!(
                previous,
                (
                    ui.spacing().slider_rail_height,
                    ui.visuals().widgets.clone()
                )
            );
            next_rect = ui.button("Следующий контрол").rect;
        });
        out.textures_delta.clear(); // CPU semantics; WGPU pixels are covered by the app QA.
        if let Some(update) = out.platform_output.accesskit_update {
            self.tree.extend(update.nodes);
        }
        let (rail, node) = self
            .tree
            .iter()
            .find(|(_, n)| n.role() == Role::Slider)
            .unwrap();
        let r = response.unwrap();
        Snapshot {
            value: self.value.to_bits(),
            id: r.id,
            rect: r.rect,
            next_rect,
            focus: self.ctx.memory(|m| m.focused()),
            hovered: r.hovered(),
            moving: r.is_pointer_button_down_on(),
            changed: r.changed(),
            enabled: r.enabled(),
            rail: *rail,
            node: node.clone(),
        }
    }
}

fn key(key: Key, modifiers: Modifiers, pressed: bool) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    }
}

#[test]
fn paint_slider_keeps_native_geometry_pointer_tab_arrows_and_accesskit() {
    for is_zoom in [true, false] {
        let mut baseline = SliderRun::new(false, is_zoom);
        let mut candidate = SliderRun::new(true, is_zoom);
        let mut check = |events: Vec<Event>, enabled: bool, modifiers: Modifiers| {
            let a = baseline.frame(events.clone(), enabled, modifiers);
            let b = candidate.frame(events, enabled, modifiers);
            assert_eq!(a, b, "zoom={is_zoom}");
            b
        };
        let first = check(vec![], true, Modifiers::NONE);
        let bounds = first.node.bounds().unwrap();
        let px = |fraction: f32| {
            Pos2::new(
                egui::lerp(bounds.x0 as f32..=bounds.x1 as f32, fraction),
                (0.5 * (bounds.y0 + bounds.y1)) as f32,
            )
        };
        let low = if is_zoom { 2.0_f64 } else { -100.0 };
        let high = if is_zoom { 2400.0_f64 } else { 100.0 };
        assert_eq!(first.node.min_numeric_value(), Some(low));
        assert_eq!(first.node.max_numeric_value(), Some(high));
        assert!(first.node.supports_action(Action::SetValue));
        assert!(first.node.supports_action(Action::Increment));
        assert!(first.node.supports_action(Action::Decrement));
        let pointer = |spot, pressed| Event::PointerButton {
            pos: spot,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        check(vec![Event::PointerMoved(px(0.5))], true, Modifiers::NONE);
        // Actual click points; holding and moving outside tests both endpoint clamps.
        for (fraction, expected) in [(0.02, Some(low)), (0.5, None), (0.98, Some(high))] {
            let spot = px(fraction);
            check(vec![Event::PointerMoved(spot)], true, Modifiers::NONE);
            check(vec![pointer(spot, true)], true, Modifiers::NONE);
            let at = check(vec![pointer(spot, false)], true, Modifiers::NONE);
            if let Some(expected) = expected {
                assert_eq!(at.value, expected.to_bits());
            } else {
                assert!((low..high).contains(&f64::from_bits(at.value)));
            }
        }
        check(
            vec![Event::PointerMoved(px(0.5)), pointer(px(0.5), true)],
            true,
            Modifiers::NONE,
        );
        for (fraction, expected) in [(-0.4, low), (1.4, high)] {
            let at = check(
                vec![Event::PointerMoved(px(fraction))],
                true,
                Modifiers::NONE,
            );
            assert!(at.moving);
            assert_eq!(at.value, expected.to_bits());
        }
        check(
            vec![pointer(px(1.4), false), Event::PointerGone],
            true,
            Modifiers::NONE,
        );
        let set = if is_zoom { 90.0_f64 } else { -21.0 };
        let event = Event::AccessKitActionRequest(ActionRequest {
            action: Action::SetValue,
            target_tree: TreeId::ROOT,
            target_node: first.rail,
            data: Some(ActionData::NumericValue(set)),
        });
        let api = check(vec![event], true, Modifiers::NONE);
        assert_eq!(api.value, set.to_bits());
        // Replay Tab and both coarse/fine arrows. The snapshots compare focus IDs
        // on each press/release, including the unchanged following widget.
        let tabs: Vec<_> = (0..4)
            .map(|_| {
                let at = check(
                    vec![key(Key::Tab, Modifiers::NONE, true)],
                    true,
                    Modifiers::NONE,
                );
                check(
                    vec![key(Key::Tab, Modifiers::NONE, false)],
                    true,
                    Modifiers::NONE,
                );
                at.focus
            })
            .collect();
        assert!(tabs.iter().any(Option::is_some));
        assert!(tabs.windows(2).any(|w| w[0] != w[1]));
        // Use native accessibility focus for the rail before the arrow checks.
        let target = Event::AccessKitActionRequest(ActionRequest {
            action: Action::Focus,
            target_tree: TreeId::ROOT,
            target_node: first.rail,
            data: None,
        });
        let focus = check(vec![target], true, Modifiers::NONE);
        assert!(focus.focus.is_some());
        let right = check(
            vec![key(Key::ArrowRight, Modifiers::NONE, true)],
            true,
            Modifiers::NONE,
        );
        assert!(f64::from_bits(right.value) > f64::from_bits(focus.value));
        check(
            vec![key(Key::ArrowRight, Modifiers::NONE, false)],
            true,
            Modifiers::NONE,
        );
        let shift = Modifiers::SHIFT;
        check(vec![key(Key::ArrowLeft, shift, true)], true, shift);
        check(vec![key(Key::ArrowLeft, shift, false)], true, shift);
        let ctrl = Modifiers::CTRL;
        check(vec![key(Key::ArrowRight, ctrl, true)], true, ctrl);
        check(vec![key(Key::ArrowRight, ctrl, false)], true, ctrl);
        if !is_zoom {
            // This is the native editable DragValue half of Slider, not SetValue.
            // Direct text entry must retain both its original box and commit.
            let tab = check(
                vec![key(Key::Tab, Modifiers::NONE, true)],
                true,
                Modifiers::NONE,
            );
            assert_eq!(tab.focus, Some(tab.id));
            assert_ne!(tab.id, first.id);
            check(
                vec![key(Key::Tab, Modifiers::NONE, false)],
                true,
                Modifiers::NONE,
            );
            let select_all = Modifiers {
                ctrl: true,
                command: true,
                ..Modifiers::NONE
            };
            check(vec![key(Key::A, select_all, true)], true, select_all);
            check(vec![key(Key::A, select_all, false)], true, select_all);
            check(vec![Event::Text("-37".to_owned())], true, Modifiers::NONE);
            let typed = check(
                vec![key(Key::Enter, Modifiers::NONE, true)],
                true,
                Modifiers::NONE,
            );
            assert_eq!(typed.value, (-37.0_f64).to_bits());
        }
        let disabled = check(vec![], false, Modifiers::NONE);
        assert!(!disabled.enabled && disabled.node.is_disabled());
        check(
            vec![Event::PointerMoved(px(0.25)), pointer(px(0.25), true)],
            false,
            Modifiers::NONE,
        );
        let disabled_after_click = check(vec![pointer(px(0.25), false)], false, Modifiers::NONE);
        assert_eq!(disabled_after_click.value, disabled.value);
    }
}

#[test]
fn painted_slider_tokens_meet_enabled_contrast_and_keep_native_geometry() {
    let mut original = egui::Style::default();
    super::apply_style(&mut original);
    let mut painted = original.clone();
    super::style_slider(&mut painted, true);
    assert_eq!(original.spacing.slider_width, painted.spacing.slider_width);
    assert_eq!(
        original.spacing.interact_size,
        painted.spacing.interact_size
    );
    assert_eq!(original.visuals.handle_shape, painted.visuals.handle_shape);
    assert_eq!(painted.spacing.slider_rail_height, 4.0);
    assert_eq!(original.text_styles, painted.text_styles);
    let w = &painted.visuals.widgets;
    let ratio = super::tests::ratio;
    for surface in [Palette::PANEL, Palette::PANEL_UPPER, Palette::SURFACE] {
        assert!(ratio(w.inactive.bg_fill, surface) >= 3.);
        assert!(ratio(Palette::TEXT, surface) >= 4.5);
    }
    for visual in [w.inactive, w.hovered, w.active] {
        assert!(ratio(visual.fg_stroke.color, w.inactive.bg_fill) >= 3.);
        assert!(ratio(visual.fg_stroke.color, visual.bg_fill) >= 3.);
    }
    assert!(w.active.fg_stroke.width > w.hovered.fg_stroke.width);
    let earlier = &original.visuals.widgets;
    assert_eq!(w.active.expansion, earlier.active.expansion);
    assert_eq!(w.hovered.expansion, earlier.hovered.expansion);
    assert_eq!(w.inactive.expansion, earlier.inactive.expansion);
}
