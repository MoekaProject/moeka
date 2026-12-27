use crate::style::{StatusBarStyle, TabSurfaceStyle};
use gpui::{Div, div, prelude::*, px};

pub(crate) fn status_bar(style: StatusBarStyle, scale: f32, padding_left_px: f32) -> Div {
    div()
        .h(px(style.height_px * scale))
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .pl(px((padding_left_px
            + if style.floating_items {
                0.0
            } else {
                style.edge_padding_x_px
            })
            * scale))
        .pr(px(style.edge_padding_x_px * scale))
        .when(style.bottom_padding_px > 0.0, |this| {
            this.pb(px(style.bottom_padding_px * scale))
        })
        .when(style.floating_items, |this| {
            this.gap(px(style.item_gap_px * scale))
        })
        .when(style.show_top_border, |this| {
            this.border_t(px(style.border_width_px))
                .border_color(style.border)
        })
        .bg(style.background)
        .text_size(px(style.font_size_px * scale))
}

pub(crate) fn specular_top_highlight(color: gpui::Hsla, radius_px: f32, scale: f32) -> Div {
    let inset = if radius_px > 0.0 {
        (radius_px * 0.65 * scale).max(2.0)
    } else {
        0.0
    };
    div()
        .absolute()
        .top_0()
        .left(px(inset))
        .right(px(inset))
        .h(px(1.0))
        .bg(color)
}

pub(crate) fn tab_surface(style: TabSurfaceStyle, scale: f32, height: f32, active: bool) -> Div {
    let pill_height = if style.floating {
        (height - style.vertical_inset_px * 2.0 * scale).max(1.0)
    } else {
        height
    };
    let active_shadow = if style.floating && active {
        style.active_shadow_layers(scale)
    } else {
        Vec::new()
    };
    div()
        .relative()
        .h(px(pill_height))
        .pl(px(style.padding_left_px * scale))
        .pr(px(style.padding_right_px * scale))
        .flex()
        .items_center()
        .gap(px(style.gap_px * scale))
        .bg(if active {
            style.active_background
        } else {
            style.background
        })
        .when(style.floating, |this| {
            this.rounded(px(style.radius_px * scale))
                .border(px(style.border_width_px))
                .border_color(if active {
                    style.border_color
                } else {
                    gpui::transparent_black()
                })
        })
        .when(!active_shadow.is_empty(), |this| this.shadow(active_shadow))
        .when(
            style.floating && active && style.specular_highlight.a > 0.0,
            |this| {
                this.child(specular_top_highlight(
                    style.specular_highlight,
                    style.radius_px,
                    scale,
                ))
            },
        )
        .when(!style.floating, |this| {
            this.border_r(px(style.border_width_px))
                .border_color(style.border_color)
        })
        .when(!active, |this| {
            this.hover(move |s| s.bg(style.hover_background))
        })
}

/// Fullscreen/CSD corner policy stays with the platform-aware window owner.
pub(crate) fn window_frame(style: crate::style::WindowFrameStyle, radius: f32, scale: f32) -> Div {
    div()
        .relative()
        .size_full()
        .flex()
        .flex_row()
        .overflow_hidden()
        .font_family(gpui::SharedString::from(style.font_family))
        .when_some(style.font_fallbacks, |mut this, families| {
            this.text_style()
                .get_or_insert_with(Default::default)
                .font_fallbacks = Some(gpui::FontFallbacks::from_fonts(
                families.iter().map(|family| (*family).to_owned()).collect(),
            ));
            this
        })
        .text_size(px(style.font_size_px * scale))
        .bg(style.background)
        .border(px(style.border_width_px))
        .border_color(style.border)
        .rounded(px(radius))
}

pub(crate) fn navigation_header(
    style: crate::style::NavigationHeaderStyle,
    scale: f32,
) -> gpui::Div {
    gpui::div()
        .w_full()
        .h(px(style.height_px * scale))
        .flex_none()
        .pl(px(style.left_px * scale))
        .pr(px(style.right_px * scale))
        .flex()
        .items_center()
        .gap(px(style.gap_px * scale))
        .bg(style.background)
        .border_b(px(style.border_width_px))
        .border_color(style.border)
        .hover(move |s| s.bg(style.hover))
}
