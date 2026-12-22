use gpui::{
    Bounds, Corners, Div, Hsla, SharedString, Stateful, canvas, div, fill, point, prelude::*, px,
    size,
};

use crate::style::{ControlState, SwitchStyles};

fn interpolate_hsla(from: Hsla, to: Hsla, progress: f32) -> Hsla {
    let progress = progress.clamp(0.0, 1.0);
    let hue_delta = (to.h - from.h + 0.5).rem_euclid(1.0) - 0.5;
    Hsla {
        h: (from.h + hue_delta * progress).rem_euclid(1.0),
        s: from.s + (to.s - from.s) * progress,
        l: from.l + (to.l - from.l) * progress,
        a: from.a + (to.a - from.a) * progress,
    }
}

pub(crate) struct Switch {
    id: SharedString,
    state: ControlState,
    description: SharedString,
    scale: f32,
    styles: SwitchStyles,
}

impl Switch {
    pub(crate) fn new(
        id: impl Into<SharedString>,
        state: ControlState,
        description: impl Into<SharedString>,
        scale: f32,
        styles: SwitchStyles,
    ) -> Self {
        Self {
            id: id.into(),
            state,
            description: description.into(),
            scale,
            styles: styles.for_size(crate::style::SwitchSize::Default),
        }
    }

    pub(crate) fn render(self) -> Stateful<Div> {
        let scale = self.scale;
        let scaled = move |value| px(value * scale);
        let styles = self.styles;
        let colors = styles.colors;
        let animation_duration = styles.animation_duration;
        let track_background = if self.state.checked {
            colors.checked_background
        } else {
            colors.unchecked_background
        };
        let interactive = !self.state.disabled && !self.state.loading && !self.state.read_only;
        let track_hover_background = if !interactive {
            track_background
        } else if self.state.checked {
            colors.checked_hover_background
        } else {
            colors.unchecked_hover_background
        };
        let track_border = if self.state.invalid {
            styles.ring.invalid_color
        } else if self.state.checked {
            colors.checked_background
        } else {
            colors.unchecked_border
        };
        let track = div()
            .flex_none()
            .w(scaled(styles.track_width_px))
            .h(scaled(styles.track_height_px))
            .p(scaled(styles.track_padding_px))
            .flex()
            .items_center()
            .rounded(scaled(styles.track_radius_px))
            .border(scaled(styles.border_width_px))
            .border_color(track_border)
            .bg(track_background)
            .group_hover("switch", move |style| style.bg(track_hover_background))
            .when(self.state.focus_visible, |track| {
                track.shadow(styles.ring.shadows(scale))
            });
        let invalid = self.state.invalid;
        let track = super::motion::transition(
            SharedString::from(format!("{}-track", self.id)),
            track,
            if self.state.checked { 1.0 } else { 0.0 },
            None,
            animation_duration,
            styles.easing,
            move |track, progress| {
                track
                    .bg(interpolate_hsla(
                        colors.unchecked_background,
                        colors.checked_background,
                        progress,
                    ))
                    .border_color(if invalid {
                        styles.ring.invalid_color
                    } else {
                        interpolate_hsla(
                            colors.unchecked_border,
                            colors.checked_background,
                            progress,
                        )
                    })
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let offset = styles.thumb_offset(false)
                                    + (styles.thumb_offset(true) - styles.thumb_offset(false))
                                        * progress;
                                let thumb = Bounds::new(
                                    point(
                                        bounds.left() + scaled(offset),
                                        bounds.top()
                                            + (bounds.size.height - scaled(styles.thumb_size_px))
                                                / 2.0,
                                    ),
                                    size(
                                        scaled(styles.thumb_size_px),
                                        scaled(styles.thumb_size_px),
                                    ),
                                );
                                window.paint_quad(
                                    fill(
                                        thumb,
                                        interpolate_hsla(
                                            colors.unchecked_thumb,
                                            colors.thumb,
                                            progress,
                                        ),
                                    )
                                    .corner_radii(Corners::all(scaled(styles.thumb_radius_px))),
                                );
                            },
                        )
                        .size_full(),
                    )
            },
        );

        let debug_id = self.id.clone();
        let control = div()
            .id(self.id)
            .debug_selector(move || debug_id.to_string())
            .group("switch")
            .w_full()
            .h(scaled(styles.row_height_px))
            .flex()
            .items_center()
            .gap(scaled(styles.label_gap_px))
            .cursor(styles.cursor)
            .opacity(if self.state.disabled {
                styles.disabled_opacity
            } else if self.state.loading {
                styles.loading_opacity
            } else {
                1.0
            })
            .when(!interactive, super::interaction::inert_activation)
            .child(track)
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(scaled(styles.label_font_size_px))
                    .text_color(colors.description)
                    .child(self.description),
            );
        super::interaction::focusable_control(control, interactive, styles.ring.shadows(scale))
    }
}

#[cfg(test)]
mod tests {
    use super::interpolate_hsla;
    use crate::{style::Styles, theme::ThemeKind};

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn disabled_switch_is_skipped_and_cannot_activate(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, Render, Window, div, prelude::*};
        use std::{cell::Cell, rc::Rc};

        struct SwitchHarness {
            styles: crate::style::SwitchStyles,
            disabled_clicks: Rc<Cell<usize>>,
        }
        impl Render for SwitchHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let disabled_clicks = self.disabled_clicks.clone();
                div()
                    .tab_group()
                    .flex()
                    .flex_col()
                    .child(
                        super::Switch::new(
                            "before",
                            Default::default(),
                            "Before",
                            1.0,
                            self.styles,
                        )
                        .render(),
                    )
                    .child(
                        super::Switch::new(
                            "disabled",
                            crate::style::ControlState {
                                disabled: true,
                                ..Default::default()
                            },
                            "Disabled",
                            1.0,
                            self.styles,
                        )
                        .render()
                        .on_click(move |_, _, _| disabled_clicks.set(disabled_clicks.get() + 1)),
                    )
                    .child(
                        super::Switch::new("after", Default::default(), "After", 1.0, self.styles)
                            .render(),
                    )
            }
        }
        let theme = ThemeKind::OneDark.build();
        let styles = Styles::from_theme(&theme, &theme).switch;
        let disabled_clicks = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|_, _| SwitchHarness {
            styles,
            disabled_clicks: disabled_clicks.clone(),
        });
        cx.run_until_parked();
        let before = cx.debug_bounds("before").unwrap().center();
        cx.simulate_click(before, Default::default());
        cx.run_until_parked();
        let first = cx.update(|window, cx| window.focused(cx).unwrap());
        let disabled = cx.debug_bounds("disabled").unwrap().center();
        cx.simulate_click(disabled, Default::default());
        cx.update(|window, cx| assert_eq!(window.focused(cx), Some(first.clone())));
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let last = cx.update(|window, cx| window.focused(cx).unwrap());
        assert_ne!(first, last);
        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        cx.update(|window, cx| assert_eq!(window.focused(cx), Some(first)));
        assert_eq!(disabled_clicks.get(), 0);
    }

    #[test]
    fn switch_disabled_and_loading_states_reach_native_control() {
        use gpui::Styled;
        let theme = ThemeKind::OneDark.build();
        let styles = Styles::from_theme(&theme, &theme);
        for (state, opacity) in [
            (
                crate::style::ControlState {
                    disabled: true,
                    checked: true,
                    ..Default::default()
                },
                styles.switch.disabled_opacity,
            ),
            (
                crate::style::ControlState {
                    loading: true,
                    ..Default::default()
                },
                styles.switch.loading_opacity,
            ),
            (
                crate::style::ControlState {
                    read_only: true,
                    ..Default::default()
                },
                1.0,
            ),
        ] {
            let mut control =
                super::Switch::new("stateful-switch", state, "Label", 1.0, styles.switch).render();
            assert_eq!(control.style().opacity, Some(opacity));
        }
    }

    #[test]
    fn default_switch_preserves_settings_colors_and_geometry() {
        for kind in ThemeKind::light_themes()
            .iter()
            .chain(ThemeKind::dark_themes())
        {
            let theme = kind.build();
            for sidebar_always_dark in [false, true] {
                let styles = Styles::from_theme_with_options(&theme, &theme, sidebar_always_dark);
                let switch = styles.switch;
                assert_eq!(switch.colors.checked_background, theme.text_primary);
                assert_eq!(switch.colors.checked_hover_background, theme.text_bright);
                assert_eq!(switch.colors.thumb, theme.bg_primary);
                assert_eq!(
                    switch.colors.unchecked_background,
                    styles.settings_panel.settings_option_button_bg
                );
                assert_eq!(
                    switch.colors.unchecked_hover_background,
                    styles.settings_panel.settings_option_button_hover_bg
                );
                assert_eq!(
                    switch.colors.unchecked_border,
                    styles.settings_panel.settings_contrast_border_color
                );
                assert_eq!(
                    switch.colors.description,
                    styles.settings_panel.settings_theme_option_text_color
                );
                assert_eq!(switch.row_height_px, 30.0);
                assert_eq!(switch.track_width_px, 36.0);
                assert_eq!(switch.track_height_px, 21.0);
                assert_eq!(switch.border_width_px, 1.5);
                assert_eq!(switch.thumb_offset(false), 0.0);
                assert_eq!(switch.thumb_offset(true), 15.0);
                assert_eq!(switch.animation_duration.as_millis(), 160);
            }
        }
    }

    #[test]
    fn switch_motion_consumes_configured_travel_without_changing_document_checkbox() {
        let theme = ThemeKind::OneDark.build();
        let mut styles = Styles::from_theme(&theme, &theme);
        let document_border = styles.checkbox.checkbox_border_width_px;
        styles.switch.thumb_travel_px = 22.0;
        styles.switch.border_width_px = 2.0;
        assert_eq!(styles.switch.thumb_offset(true), 22.0);
        assert_eq!(styles.switch.thumb_offset(false), 0.0);
        assert_eq!(styles.checkbox.checkbox_border_width_px, document_border);
    }

    #[test]
    fn color_interpolation_preserves_animation_endpoints() {
        let from = crate::hex_hsla!("#11223344");
        let to = crate::hex_hsla!("#AABBCCDD");
        assert_eq!(interpolate_hsla(from, to, 0.0), from);
        assert_eq!(interpolate_hsla(from, to, 1.0), to);
    }
}
