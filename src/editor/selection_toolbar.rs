//! External line-level and inline-selection formatting chrome driven by
//! paint geometry.
//!
//! Only the measured bars and the line trigger are interactive. Build the bars
//! in deferred prepaint, after EditorElement publishes the current geometry,
//! and clip them explicitly because deferred draws lose ancestor masks.
//! Neither bar subtree may itself contain a deferred element: GPUI disallows
//! enqueueing deferred draws while processing the deferred prepaint queue.

pub(crate) use crate::ui::self_drawn::{InlineFormatToolbarGeometry, LineFormatToolbarGeometry};

use gpui::{
    AnyElement, App, AvailableSpace, Bounds, ContentMask, Element, ElementId, Entity,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, MouseMoveEvent, Pixels, Point,
    Position, Size, Style, Window, point, px, relative, size,
};

use crate::markdown::BlockType;

use super::{EditorView, PaneId};

fn clamp_toolbar_origin(
    origin: Point<Pixels>,
    viewport: Bounds<Pixels>,
    measured: Size<Pixels>,
    margin: Pixels,
) -> Option<Point<Pixels>> {
    if !f32::from(measured.width).is_finite()
        || !f32::from(measured.height).is_finite()
        || measured.width <= px(0.0)
        || measured.height <= px(0.0)
        || measured.width + margin * 2.0 > viewport.size.width
        || measured.height + margin * 2.0 > viewport.size.height
    {
        return None;
    }
    let left = viewport.left() + margin;
    let right = viewport.right() - margin - measured.width;
    let top = viewport.top() + margin;
    let bottom = viewport.bottom() - margin - measured.height;
    Some(point(
        origin.x.clamp(left, right),
        origin.y.clamp(top, bottom),
    ))
}

#[cfg(test)]
pub(super) const FORMAT_TRIGGER_HOVER_OPACITY: f32 = 0.9;

impl EditorView {
    pub(super) fn sync_line_control_style_metrics(&mut self) {
        self.format_trigger_animation_epoch = self.format_trigger_animation_epoch.wrapping_add(1);
        self.line_format_toolbar_animation_epoch =
            self.line_format_toolbar_animation_epoch.wrapping_add(1);
        self.format_trigger_animation_task = None;
        self.line_format_toolbar_animation_task = None;
        self.format_trigger_opacity = self.desired_format_trigger_opacity();
        self.format_trigger_opacity_target = self.format_trigger_opacity;
        self.line_format_toolbar_opacity = self.desired_line_format_toolbar_opacity();
        self.line_format_toolbar_opacity_target = self.line_format_toolbar_opacity;
    }

    fn desired_format_trigger_opacity(&self) -> f32 {
        if self.hovering_format_trigger_line.is_some()
            || self.line_format_toolbar_hovered
            || self.format_toolbar_owns_hover_menu()
        {
            self.styles.self_drawn.format_trigger_hover_opacity
        } else if self.hovering_format_line.is_some() {
            self.styles.self_drawn.format_trigger_line_opacity
        } else {
            0.0
        }
    }

    fn sync_format_trigger_opacity(&mut self, cx: &mut gpui::Context<Self>) {
        let target = self.desired_format_trigger_opacity();
        if !self.animations_enabled() {
            if self.format_trigger_opacity != target {
                cx.notify();
            }
            self.sync_line_control_style_metrics();
            if target <= 0.0 {
                self.format_trigger_line = None;
            }
            return;
        }
        if (self.format_trigger_opacity_target - target).abs() <= 0.001 {
            return;
        }
        self.format_trigger_opacity_target = target;
        self.format_trigger_animation_epoch = self.format_trigger_animation_epoch.wrapping_add(1);
        let epoch = self.format_trigger_animation_epoch;
        let pane_id = self.current_pane_id();
        let frame_ms = self.styles.self_drawn.format_trigger_animation_frame_ms;
        self.format_trigger_animation_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        this.with_pane_if_alive(pane_id, |this| {
                            if this.format_trigger_animation_epoch != epoch {
                                return true;
                            }
                            let difference =
                                this.format_trigger_opacity_target - this.format_trigger_opacity;
                            if difference.abs() <= 0.01 {
                                this.format_trigger_opacity = this.format_trigger_opacity_target;
                                this.format_trigger_animation_task = None;
                                if this.format_trigger_opacity <= 0.0 {
                                    this.format_trigger_line = None;
                                }
                                cx.notify();
                                return true;
                            }
                            this.format_trigger_opacity +=
                                difference * this.styles.self_drawn.format_trigger_animation_step;
                            cx.notify();
                            false
                        })
                        .unwrap_or(true)
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(frame_ms))
                    .await;
            }
        }));
    }

    fn desired_line_format_toolbar_opacity(&self) -> f32 {
        if self.line_format_toolbar_line.is_some()
            && (self.hovering_format_trigger_line.is_some()
                || self.line_format_toolbar_hovered
                || self.format_toolbar_owns_hover_menu())
        {
            1.0
        } else {
            0.0
        }
    }

    fn sync_line_format_toolbar_opacity(&mut self, cx: &mut gpui::Context<Self>) {
        let target = self.desired_line_format_toolbar_opacity();
        if !self.animations_enabled() {
            if self.line_format_toolbar_opacity != target {
                cx.notify();
            }
            self.sync_line_control_style_metrics();
            if target <= 0.0 {
                self.line_format_toolbar_line = None;
                self.line_format_toolbar_pinned_origin = None;
            }
            return;
        }
        if (self.line_format_toolbar_opacity_target - target).abs() <= 0.001 {
            return;
        }
        self.line_format_toolbar_opacity_target = target;
        self.line_format_toolbar_animation_epoch =
            self.line_format_toolbar_animation_epoch.wrapping_add(1);
        let epoch = self.line_format_toolbar_animation_epoch;
        let pane_id = self.current_pane_id();
        let frame_ms = self.styles.self_drawn.format_trigger_animation_frame_ms;
        self.line_format_toolbar_animation_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let done = this
                    .update(cx, |this, cx| {
                        this.with_pane_if_alive(pane_id, |this| {
                            if this.line_format_toolbar_animation_epoch != epoch {
                                return true;
                            }
                            let difference = this.line_format_toolbar_opacity_target
                                - this.line_format_toolbar_opacity;
                            if difference.abs() <= 0.01 {
                                this.line_format_toolbar_opacity =
                                    this.line_format_toolbar_opacity_target;
                                this.line_format_toolbar_animation_task = None;
                                if this.line_format_toolbar_opacity <= 0.0 {
                                    this.line_format_toolbar_line = None;
                                    this.line_format_toolbar_bounds = None;
                                    this.line_format_toolbar_pinned_origin = None;
                                }
                                cx.notify();
                                return true;
                            }
                            this.line_format_toolbar_opacity +=
                                difference * this.styles.self_drawn.format_trigger_animation_step;
                            cx.notify();
                            false
                        })
                        .unwrap_or(true)
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(frame_ms))
                    .await;
            }
        }));
    }

    pub(crate) fn update_line_format_hover(
        &mut self,
        line: Option<usize>,
        trigger_line: Option<usize>,
        cx: &mut gpui::Context<Self>,
    ) {
        if let (Some(active_line), Some(next_line)) = (self.line_format_toolbar_line, trigger_line)
            && active_line != next_line
        {
            return;
        }
        let changed =
            self.hovering_format_line != line || self.hovering_format_trigger_line != trigger_line;
        self.hovering_format_line = line;
        self.hovering_format_trigger_line = trigger_line;
        if let Some(line) = line {
            self.format_trigger_line = Some(line);
        }
        self.sync_format_trigger_opacity(cx);
        self.sync_line_format_toolbar_opacity(cx);
        if changed {
            cx.notify();
        }
    }

    pub(crate) fn toggle_line_format_toolbar(&mut self, line: usize, cx: &mut gpui::Context<Self>) {
        if self.line_format_toolbar_line == Some(line) {
            self.dismiss_line_format_toolbar(cx);
            return;
        }
        self.hovering_format_line = Some(line);
        self.hovering_format_trigger_line = Some(line);
        self.format_trigger_line = Some(line);
        self.line_format_toolbar_line = Some(line);
        self.line_format_toolbar_pinned_origin = None;
        self.line_format_toolbar_hovered = false;
        self.sync_format_trigger_opacity(cx);
        self.sync_line_format_toolbar_opacity(cx);
        cx.notify();
    }

    pub(crate) fn set_line_format_toolbar_hovered(
        &mut self,
        hovered: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        self.line_format_toolbar_hovered = hovered;
        if hovered {
            self.hovering_format_trigger_line = None;
        }
        self.sync_format_trigger_opacity(cx);
        self.sync_line_format_toolbar_opacity(cx);
    }

    pub(crate) fn clear_line_format_hover(&mut self, cx: &mut gpui::Context<Self>) {
        self.update_line_format_hover(None, None, cx);
    }

    pub(crate) fn dismiss_line_format_toolbar(&mut self, cx: &mut gpui::Context<Self>) {
        self.hovering_format_line = None;
        self.hovering_format_trigger_line = None;
        self.format_trigger_line = None;
        self.line_format_toolbar_line = None;
        self.line_format_toolbar_bounds = None;
        self.line_format_toolbar_pinned_origin = None;
        self.line_format_toolbar_hovered = false;
        self.line_format_toolbar_opacity = 0.0;
        self.line_format_toolbar_opacity_target = 0.0;
        self.line_format_toolbar_animation_epoch =
            self.line_format_toolbar_animation_epoch.wrapping_add(1);
        self.line_format_toolbar_animation_task = None;
        self.sync_format_trigger_opacity(cx);
        cx.notify();
    }

    pub(crate) fn hide_line_format_toolbar_for_scroll(&mut self, cx: &mut gpui::Context<Self>) {
        if self.embedded_editor || !self.active_tab_is_markdown() {
            return;
        }
        self.dismiss_line_format_toolbar(cx);
    }

    pub(crate) fn selection_allows_inline_format_toolbar(&self) -> bool {
        let range = self.cursor.selection_range();
        if range.start >= range.end {
            return false;
        }
        let start_line = self.buffer.offset_to_line_col(range.start).0;
        let end_offset = range.end.saturating_sub(1).max(range.start);
        let end_line = self.buffer.offset_to_line_col(end_offset).0;
        for line in [start_line, end_line] {
            if let Some(decoration) = self.decorations.get(line) {
                if matches!(
                    decoration.block_type,
                    BlockType::CodeBlock | BlockType::CodeBlockFence
                ) {
                    return false;
                }
                if decoration
                    .table_info
                    .as_ref()
                    .is_some_and(|info| info.is_front_matter)
                {
                    return false;
                }
            }
        }
        true
    }

    pub(crate) fn should_show_inline_format_toolbar(&self, pane_id: PaneId) -> bool {
        self.focused_pane_id == pane_id
            && !self.embedded_editor
            && self.active_tab_is_markdown()
            && !self.active_tab_is_read_only()
            && self.cursor.has_selection()
            && !self.is_selecting
            && self.line_format_toolbar_line.is_none()
            && self.line_drag.is_none()
            && self.line_diff_selection.is_none()
            && self.slash_menu_start.is_none()
            && self.marked_ranges().next().is_none()
            && self.inline_format_toolbar_dismissed_selection
                != Some((self.cursor.anchor, self.cursor.offset))
            && self.selection_allows_inline_format_toolbar()
            && (self.context_menu.is_none() || self.inline_format_toolbar_owns_menu())
    }

    pub(crate) fn dismiss_inline_format_toolbar(&mut self, cx: &mut gpui::Context<Self>) -> bool {
        if self.inline_format_toolbar_bounds.is_some() {
            self.inline_format_toolbar_dismissed_selection =
                Some((self.cursor.anchor, self.cursor.offset));
            self.inline_format_toolbar_bounds = None;
            self.inline_format_toolbar_pinned_origin = None;
            self.inline_format_toolbar_menu_open = false;
            cx.notify();
            true
        } else {
            false
        }
    }
}

pub(crate) struct InlineFormatToolbarElement {
    pub(crate) editor: Entity<EditorView>,
    pub(crate) pane_id: PaneId,
}

pub(crate) struct InlineFormatToolbarPrepaintState {
    toolbar: AnyElement,
    viewport: Bounds<Pixels>,
    toolbar_hitbox: gpui::Hitbox,
}

impl IntoElement for InlineFormatToolbarElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for InlineFormatToolbarElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<InlineFormatToolbarPrepaintState>;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(
            format!("inline-format-toolbar-{}", self.pane_id).into(),
        ))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        style.inset.left = px(0.0).into();
        style.inset.top = px(0.0).into();
        style.size = size(relative(1.0).into(), relative(1.0).into());
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (mut toolbar, geometry, margin, gap, pinned, scroll_offset) =
            self.editor.update(cx, |editor, cx| {
                editor.inline_format_toolbar_bounds = None;
                if !editor.should_show_inline_format_toolbar(self.pane_id) {
                    editor.inline_format_toolbar_pinned_origin = None;
                    return None;
                }
                let geometry = editor.inline_format_toolbar_geometry.clone()?;
                let margin =
                    px(editor.scaled(editor.styles.self_drawn.line_toolbar_viewport_margin_px));
                let gap = px(editor.scaled(editor.styles.self_drawn.line_toolbar_trigger_gap_px));
                let available_width = geometry.viewport.size.width - margin * 2.0;
                if available_width <= px(0.0) {
                    return None;
                }
                let toolbar =
                    editor.render_inline_format_toolbar(f32::from(available_width), true, cx);
                Some((
                    toolbar,
                    geometry,
                    margin,
                    gap,
                    editor.inline_format_toolbar_pinned_origin,
                    editor.scroll_offset,
                ))
            })?;
        let measured = toolbar.layout_as_root(
            size(
                AvailableSpace::Definite(geometry.viewport.size.width - margin * 2.0),
                AvailableSpace::MinContent,
            ),
            window,
            cx,
        );
        let origin = if let Some((pinned_origin, pinned_scroll)) = pinned {
            let shifted = point(
                pinned_origin.x,
                pinned_origin.y + px(pinned_scroll - scroll_offset),
            );
            clamp_toolbar_origin(shifted, geometry.viewport, measured, margin)?
        } else {
            geometry.toolbar_origin(measured, margin, gap)?
        };
        let toolbar_bounds = Bounds::new(origin, measured);
        let toolbar_hitbox =
            window.insert_hitbox(toolbar_bounds, gpui::HitboxBehavior::BlockMouseExceptScroll);
        window.with_content_mask(
            Some(ContentMask {
                bounds: geometry.viewport,
            }),
            |window| {
                toolbar.prepaint_at(origin, window, cx);
            },
        );
        self.editor.update(cx, |editor, _| {
            editor.inline_format_toolbar_bounds = Some(toolbar_bounds);
            if editor.inline_format_toolbar_pinned_origin.is_none() {
                editor.inline_format_toolbar_pinned_origin = Some((origin, scroll_offset));
            }
        });
        Some(InlineFormatToolbarPrepaintState {
            toolbar,
            viewport: geometry.viewport,
            toolbar_hitbox,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(state) = prepaint {
            window.set_cursor_style(gpui::CursorStyle::Arrow, &state.toolbar_hitbox);
            window.with_content_mask(
                Some(ContentMask {
                    bounds: state.viewport,
                }),
                |window| {
                    state.toolbar.paint(window, cx);
                },
            );
        }
    }
}

pub(crate) struct LineFormatToolbarElement {
    pub(crate) editor: Entity<EditorView>,
    pub(crate) pane_id: PaneId,
}

pub(crate) struct LineFormatToolbarPrepaintState {
    toolbar: AnyElement,
    viewport: Bounds<Pixels>,
    toolbar_hitbox: gpui::Hitbox,
    trigger_hitbox: gpui::Hitbox,
    interaction_bounds: Bounds<Pixels>,
}

impl IntoElement for LineFormatToolbarElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for LineFormatToolbarElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<LineFormatToolbarPrepaintState>;

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name(
            format!("line-format-toolbar-{}", self.pane_id).into(),
        ))
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.position = Position::Absolute;
        style.inset.left = px(0.0).into();
        style.inset.top = px(0.0).into();
        style.size = size(relative(1.0).into(), relative(1.0).into());
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (mut toolbar, line, geometry, margin, gap, pinned_origin) =
            self.editor.update(cx, |editor, cx| {
                editor.line_format_toolbar_bounds = None;
                if editor.focused_pane_id != self.pane_id
                    || (editor.cursor.has_selection() && editor.line_format_toolbar_line.is_none())
                    || !editor.active_tab_is_markdown()
                    || editor.active_tab_is_read_only()
                {
                    return None;
                }
                let line = editor.line_format_toolbar_line?;
                let geometry = editor
                    .line_format_toolbar_geometries
                    .iter()
                    .find(|geometry| geometry.line == line)
                    .cloned()?;
                let margin =
                    px(editor.scaled(editor.styles.self_drawn.line_toolbar_viewport_margin_px));
                let gap = px(editor.scaled(editor.styles.self_drawn.line_toolbar_trigger_gap_px));
                let available_width = geometry.viewport.size.width - margin * 2.0;
                if available_width <= px(0.0) {
                    return None;
                }
                let opacity = editor.line_format_toolbar_opacity.clamp(0.0, 1.0);
                let toolbar = editor.render_format_toolbar(
                    f32::from(available_width),
                    opacity,
                    true,
                    true,
                    Some(line),
                    cx,
                );
                let pinned_origin = editor
                    .line_format_toolbar_pinned_origin
                    .filter(|(pinned_line, _)| *pinned_line == line)
                    .map(|(_, origin)| origin);
                Some((toolbar, line, geometry, margin, gap, pinned_origin))
            })?;
        let measured = toolbar.layout_as_root(
            size(
                AvailableSpace::Definite(geometry.viewport.size.width - margin * 2.0),
                AvailableSpace::MinContent,
            ),
            window,
            cx,
        );
        let origin = if let Some(pinned_origin) = pinned_origin {
            clamp_toolbar_origin(pinned_origin, geometry.viewport, measured, margin)?
        } else {
            geometry.toolbar_origin(measured, margin, gap)?
        };
        let toolbar_bounds = Bounds::new(origin, measured);
        let interaction_bounds = toolbar_bounds.union(&geometry.trigger_bounds);
        let toolbar_hitbox =
            window.insert_hitbox(toolbar_bounds, gpui::HitboxBehavior::BlockMouseExceptScroll);
        let trigger_hitbox = window.insert_hitbox(
            geometry.trigger_bounds,
            gpui::HitboxBehavior::BlockMouseExceptScroll,
        );
        window.with_content_mask(
            Some(ContentMask {
                bounds: geometry.viewport,
            }),
            |window| {
                toolbar.prepaint_at(origin, window, cx);
            },
        );
        self.editor.update(cx, |editor, _| {
            editor.line_format_toolbar_bounds = Some(toolbar_bounds);
            if editor
                .line_format_toolbar_pinned_origin
                .is_none_or(|(pinned_line, _)| pinned_line != line)
            {
                editor.line_format_toolbar_pinned_origin = Some((line, origin));
            }
        });
        Some(LineFormatToolbarPrepaintState {
            toolbar,
            viewport: geometry.viewport,
            toolbar_hitbox,
            trigger_hitbox,
            interaction_bounds,
        })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(state) = prepaint {
            window.set_cursor_style(gpui::CursorStyle::Arrow, &state.toolbar_hitbox);
            window.set_cursor_style(gpui::CursorStyle::OpenHand, &state.trigger_hitbox);
            let trigger_hitbox = state.trigger_hitbox.clone();
            let editor = self.editor.clone();
            let pane_id = self.pane_id;
            window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, window, cx| {
                if !phase.capture()
                    || event.button != gpui::MouseButton::Left
                    || !trigger_hitbox.is_hovered(window)
                {
                    return;
                }
                editor.update(cx, |this, cx| {
                    this.focus_pane(pane_id, cx);
                    if let Some(line) = this.line_format_toolbar_line {
                        window.focus(&this.focus_handle);
                        this.begin_line_drag(line, event.position, cx);
                    }
                });
                window.prevent_default();
                cx.stop_propagation();
            });
            let interaction_bounds = state.interaction_bounds;
            let editor = self.editor.clone();
            let pane_id = self.pane_id;
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Capture {
                    return;
                }
                let hovered = interaction_bounds.contains(&window.mouse_position());
                editor.update(cx, |this, cx| {
                    this.with_pane(pane_id, |this| {
                        this.set_line_format_toolbar_hovered(hovered, cx);
                    });
                });
            });
            window.with_content_mask(
                Some(ContentMask {
                    bounds: state.viewport,
                }),
                |window| {
                    state.toolbar.paint(window, cx);
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::point;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[test]
    fn line_toolbar_aligns_with_content_and_prefers_above() {
        let geometry = LineFormatToolbarGeometry {
            line: 4,
            viewport: rect(100.0, 50.0, 500.0, 300.0),
            content_left: px(180.0),
            trigger_bounds: rect(180.0, 180.0, 18.0, 22.0),
        };
        assert_eq!(
            geometry.toolbar_origin(size(px(280.0), px(52.0)), px(6.0), px(4.0),),
            Some(point(px(180.0), px(124.0)))
        );

        let near_top = LineFormatToolbarGeometry {
            trigger_bounds: rect(180.0, 60.0, 18.0, 22.0),
            ..geometry
        };
        assert_eq!(
            near_top.toolbar_origin(size(px(280.0), px(52.0)), px(6.0), px(4.0),),
            Some(point(px(180.0), px(86.0)))
        );
    }

    #[test]
    fn line_toolbar_below_stays_attached_to_trigger_on_tall_lines() {
        let geometry = LineFormatToolbarGeometry {
            line: 4,
            viewport: rect(100.0, 50.0, 500.0, 300.0),
            content_left: px(180.0),
            trigger_bounds: rect(180.0, 60.0, 18.0, 22.0),
        };
        assert_eq!(
            geometry.toolbar_origin(size(px(280.0), px(52.0)), px(6.0), px(4.0)),
            Some(point(px(180.0), px(86.0)))
        );
    }

    #[test]
    fn line_toolbar_clamps_to_clipped_viewport_and_accepts_exact_fit() {
        let mut geometry = LineFormatToolbarGeometry {
            line: 4,
            viewport: rect(100.0, 50.0, 180.0, 300.0),
            content_left: px(120.0),
            trigger_bounds: rect(120.0, 50.0, 18.0, 22.0),
        };
        assert_eq!(
            geometry.toolbar_origin(size(px(156.0), px(48.0)), px(12.0), px(0.0)),
            Some(point(px(112.0), px(72.0)))
        );
        assert!(
            geometry
                .toolbar_origin(size(px(157.0), px(48.0)), px(12.0), px(0.0))
                .is_none()
        );
        geometry.content_left = px(50.0);
        assert_eq!(
            geometry.toolbar_origin(size(px(100.0), px(48.0)), px(12.0), px(0.0)),
            Some(point(px(112.0), px(72.0)))
        );
        geometry.content_left = px(270.0);
        assert_eq!(
            geometry.toolbar_origin(size(px(100.0), px(48.0)), px(12.0), px(0.0)),
            Some(point(px(168.0), px(72.0)))
        );
    }

    #[test]
    fn line_toolbar_hides_when_neither_side_fits_or_size_is_invalid() {
        let geometry = LineFormatToolbarGeometry {
            line: 4,
            viewport: rect(100.0, 50.0, 180.0, 100.0),
            content_left: px(120.0),
            trigger_bounds: rect(120.0, 90.0, 18.0, 22.0),
        };
        for measured in [
            size(px(156.0), px(48.0)),
            size(px(156.0), px(101.0)),
            size(px(0.0), px(20.0)),
            size(px(100.0), px(0.0)),
            size(px(-1.0), px(20.0)),
            size(px(f32::NAN), px(20.0)),
            size(px(100.0), px(f32::INFINITY)),
        ] {
            assert!(
                geometry
                    .toolbar_origin(measured, px(6.0), px(0.0))
                    .is_none()
            );
        }
    }

    #[test]
    fn inline_toolbar_centers_above_and_flips_below_near_top() {
        let geometry = InlineFormatToolbarGeometry {
            viewport: rect(100.0, 50.0, 500.0, 300.0),
            selection_bounds: rect(260.0, 180.0, 120.0, 22.0),
        };
        assert_eq!(
            geometry.toolbar_origin(size(px(200.0), px(30.0)), px(6.0), px(6.0)),
            Some(point(px(220.0), px(144.0)))
        );

        let near_top = InlineFormatToolbarGeometry {
            selection_bounds: rect(260.0, 60.0, 120.0, 22.0),
            ..geometry
        };
        assert_eq!(
            near_top.toolbar_origin(size(px(200.0), px(30.0)), px(6.0), px(6.0)),
            Some(point(px(220.0), px(88.0)))
        );
    }

    #[test]
    fn inline_toolbar_clamps_horizontally_and_falls_back_to_viewport_top() {
        let left_edge = InlineFormatToolbarGeometry {
            viewport: rect(100.0, 50.0, 300.0, 200.0),
            selection_bounds: rect(100.0, 120.0, 20.0, 20.0),
        };
        assert_eq!(
            left_edge.toolbar_origin(size(px(160.0), px(30.0)), px(6.0), px(4.0)),
            Some(point(px(106.0), px(86.0)))
        );

        let right_edge = InlineFormatToolbarGeometry {
            selection_bounds: rect(380.0, 120.0, 20.0, 20.0),
            ..left_edge
        };
        assert_eq!(
            right_edge.toolbar_origin(size(px(160.0), px(30.0)), px(6.0), px(4.0)),
            Some(point(px(234.0), px(86.0)))
        );

        let full_viewport = InlineFormatToolbarGeometry {
            selection_bounds: rect(120.0, 50.0, 200.0, 200.0),
            ..left_edge
        };
        assert_eq!(
            full_viewport.toolbar_origin(size(px(160.0), px(30.0)), px(6.0), px(4.0)),
            Some(point(px(140.0), px(56.0)))
        );
    }

    #[test]
    fn inline_toolbar_hides_on_invalid_or_too_narrow_viewport() {
        let geometry = InlineFormatToolbarGeometry {
            viewport: rect(100.0, 50.0, 120.0, 80.0),
            selection_bounds: rect(110.0, 70.0, 40.0, 20.0),
        };
        for measured in [
            size(px(109.0), px(30.0)),
            size(px(100.0), px(69.0)),
            size(px(0.0), px(30.0)),
            size(px(80.0), px(0.0)),
            size(px(-1.0), px(30.0)),
            size(px(f32::NAN), px(30.0)),
            size(px(80.0), px(f32::INFINITY)),
        ] {
            assert!(
                geometry
                    .toolbar_origin(measured, px(6.0), px(4.0))
                    .is_none()
            );
        }
    }

    #[test]
    fn clamp_toolbar_origin_keeps_pinned_origin_and_clamps_to_viewport() {
        let viewport = rect(100.0, 50.0, 400.0, 200.0);
        let measured = size(px(160.0), px(30.0));
        let margin = px(6.0);

        assert_eq!(
            clamp_toolbar_origin(point(px(210.0), px(120.0)), viewport, measured, margin),
            Some(point(px(210.0), px(120.0)))
        );
        assert_eq!(
            clamp_toolbar_origin(point(px(80.0), px(30.0)), viewport, measured, margin),
            Some(point(px(106.0), px(56.0)))
        );
        assert_eq!(
            clamp_toolbar_origin(point(px(450.0), px(240.0)), viewport, measured, margin),
            Some(point(px(334.0), px(214.0)))
        );
        assert!(
            clamp_toolbar_origin(
                point(px(120.0), px(60.0)),
                rect(0.0, 0.0, 100.0, 80.0),
                measured,
                margin
            )
            .is_none()
        );
    }
}
