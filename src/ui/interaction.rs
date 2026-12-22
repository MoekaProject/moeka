use gpui::{
    App, FocusHandle, InteractiveElement, ParentElement, StatefulInteractiveElement, Styled,
    WeakFocusHandle, Window, div, px,
};

#[derive(Clone, Copy)]
pub(crate) enum MenuMove {
    Previous,
    Next,
    First,
    Last,
}

#[derive(Clone, Copy)]
pub(crate) enum MenuKey {
    Move(MenuMove),
    Activate,
    OpenSubmenu,
    CloseSubmenu,
    Tab,
    Escape,
    Modified,
    Other,
}

pub(crate) fn menu_key(event: &gpui::KeyDownEvent) -> MenuKey {
    let key = event.keystroke.key.as_str();
    let modifiers = event.keystroke.modifiers;
    if modifiers.modified()
        && !(key == "tab"
            && modifiers
                == gpui::Modifiers {
                    shift: true,
                    ..Default::default()
                })
    {
        return MenuKey::Modified;
    }
    match key {
        "up" => MenuKey::Move(MenuMove::Previous),
        "down" => MenuKey::Move(MenuMove::Next),
        "home" => MenuKey::Move(MenuMove::First),
        "end" => MenuKey::Move(MenuMove::Last),
        "enter" | "space" => MenuKey::Activate,
        "right" => MenuKey::OpenSubmenu,
        "left" => MenuKey::CloseSubmenu,
        "tab" => MenuKey::Tab,
        "escape" => MenuKey::Escape,
        _ => MenuKey::Other,
    }
}

pub(crate) fn menu_selection(
    indices: &[usize],
    current: Option<usize>,
    direction: MenuMove,
) -> Option<usize> {
    let first = *indices.first()?;
    let last = *indices.last()?;
    Some(match direction {
        MenuMove::First => first,
        MenuMove::Last => last,
        MenuMove::Next => current
            .and_then(|current| indices.iter().copied().find(|index| *index > current))
            .unwrap_or(first),
        MenuMove::Previous => current
            .and_then(|current| indices.iter().copied().rfind(|index| *index < current))
            .unwrap_or(last),
    })
}

pub(crate) fn focusable_control<E: StatefulInteractiveElement>(
    element: E,
    enabled: bool,
    ring: Vec<gpui::BoxShadow>,
) -> E {
    element
        .tab_index(0)
        .tab_stop(enabled)
        .focus(move |style| style.shadow(ring))
        .capture_key_down(|event, window, cx| {
            if is_activation_key(&event.keystroke.key, event.keystroke.modifiers.modified()) {
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            if event.keystroke.key != "tab" {
                return;
            }
            match event.keystroke.modifiers {
                modifiers if modifiers == gpui::Modifiers::none() => window.focus_next(),
                gpui::Modifiers {
                    shift: true,
                    control: false,
                    alt: false,
                    platform: false,
                    function: false,
                } => window.focus_prev(),
                _ => return,
            }
            window.prevent_default();
            cx.stop_propagation();
        })
}

pub(crate) fn navigate_focus(handles: &[&FocusHandle], forward: bool, window: &mut Window) {
    if handles.is_empty() {
        return;
    }
    let current = handles.iter().position(|handle| handle.is_focused(window));
    let next = match (current, forward) {
        (Some(index), true) => (index + 1) % handles.len(),
        (Some(index), false) => (index + handles.len() - 1) % handles.len(),
        (None, true) => 0,
        (None, false) => handles.len() - 1,
    };
    window.focus(handles[next]);
}

pub(crate) struct FocusScope {
    handles: Vec<FocusHandle>,
    previous: Option<WeakFocusHandle>,
    active: bool,
}

impl FocusScope {
    pub(crate) fn new(handles: Vec<FocusHandle>) -> Self {
        Self {
            handles,
            previous: None,
            active: false,
        }
    }

    pub(crate) fn handle(&self, index: usize) -> &FocusHandle {
        &self.handles[index]
    }

    pub(crate) fn enter(
        &mut self,
        visible: &[usize],
        initial: usize,
        window: &mut Window,
        cx: &App,
    ) {
        if !self.active {
            self.previous = window.focused(cx).map(|focus| focus.downgrade());
            self.active = true;
            window.focus(self.handle(initial));
        } else if self
            .focused(window)
            .is_none_or(|focused| !visible.contains(&focused))
        {
            window.focus(self.handle(initial));
        }
    }

    pub(crate) fn focused(&self, window: &Window) -> Option<usize> {
        self.handles
            .iter()
            .position(|handle| handle.is_focused(window))
    }

    pub(crate) fn navigate(&self, visible: &[usize], forward: bool, window: &mut Window) {
        let handles: Vec<_> = visible.iter().map(|index| self.handle(*index)).collect();
        navigate_focus(&handles, forward, window);
    }

    pub(crate) fn leave(&mut self, window: &mut Window) {
        if self.active && self.focused(window).is_some() {
            if let Some(previous) = self.previous.as_ref().and_then(WeakFocusHandle::upgrade) {
                window.focus(&previous);
            } else {
                window.blur();
            }
        }
        self.previous = None;
        self.active = false;
    }
}

fn is_activation_key(key: &str, modified: bool) -> bool {
    !modified && matches!(key, "enter" | "space")
}

/// Preserve the owner's IDs/focus and navigation keys while making an action
/// inert. The child consumes mouse-up in bubble phase, after GPUI has cleared
/// any pending press in capture phase but before the parent's click callback.
/// Capturing mouse-up here would leave a stale press when disabled mid-gesture.
pub(crate) fn inert_activation<E: InteractiveElement + ParentElement + Styled>(element: E) -> E {
    let mut release_barrier = div().absolute().left(px(0.0)).top(px(0.0)).size_full();
    release_barrier
        .interactivity()
        .on_any_mouse_up(|_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        });
    element
        .capture_any_mouse_down(|_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .capture_key_down(|event, window, cx| {
            if is_activation_key(&event.keystroke.key, event.keystroke.modifiers.modified()) {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .capture_key_up(|event, window, cx| {
            if is_activation_key(&event.keystroke.key, event.keystroke.modifiers.modified()) {
                window.prevent_default();
                cx.stop_propagation();
            }
        })
        .relative()
        .child(release_barrier)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn tab_navigation_reveals_controls_in_a_scrollable_region(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, Render, ScrollHandle};

        struct ScrollHarness(ScrollHandle);
        impl Render for ScrollHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
                div()
                    .tab_group()
                    .id("focus-scroll")
                    .debug_selector(|| "focus-scroll".into())
                    .w(px(200.0))
                    .h(px(100.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.0)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(focusable_control(
                                div()
                                    .id("first")
                                    .debug_selector(|| "first-focus-control".into())
                                    .h(px(30.0))
                                    .flex_none(),
                                true,
                                Vec::new(),
                            ))
                            .child(div().h(px(250.0)).flex_none())
                            .child(focusable_control(
                                div()
                                    .id("middle")
                                    .debug_selector(|| "middle-focus-control".into())
                                    .h(px(30.0))
                                    .flex_none(),
                                true,
                                Vec::new(),
                            ))
                            .child(div().h(px(250.0)).flex_none())
                            .child(focusable_control(
                                div()
                                    .id("last")
                                    .debug_selector(|| "last-focus-control".into())
                                    .h(px(30.0))
                                    .flex_none(),
                                true,
                                Vec::new(),
                            )),
                    )
            }
        }

        let (_, cx) = cx.add_window_view(|_, _| ScrollHarness(ScrollHandle::new()));
        cx.run_until_parked();
        cx.update(|window, _| window.focus_next());
        cx.run_until_parked();
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let viewport = cx.debug_bounds("focus-scroll").unwrap();
        let middle = cx.debug_bounds("middle-focus-control").unwrap();
        assert!(middle.top() >= viewport.top() && middle.bottom() <= viewport.bottom());
        cx.simulate_keystrokes("shift-tab");
        cx.run_until_parked();
        let first = cx.debug_bounds("first-focus-control").unwrap();
        assert!(first.top() >= viewport.top() && first.bottom() <= viewport.bottom());
        cx.update(|window, _| {
            window.focus_next();
            window.focus_next();
        });
        cx.run_until_parked();
        let last = cx.debug_bounds("last-focus-control").unwrap();
        assert!(last.top() >= viewport.top() && last.bottom() <= viewport.bottom());
        cx.simulate_keystrokes("shift-tab shift-tab");
        cx.run_until_parked();
        let first = cx.debug_bounds("first-focus-control").unwrap();
        assert!(first.top() >= viewport.top() && first.bottom() <= viewport.bottom());
    }

    #[cfg(feature = "gpui-test-support")]
    #[gpui::test]
    fn tab_navigation_reveals_controls_in_nested_scroll_regions(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, Render, ScrollHandle};

        struct ScrollHarness {
            outer: ScrollHandle,
            inner: ScrollHandle,
        }
        impl Render for ScrollHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
                div()
                    .tab_group()
                    .id("outer")
                    .debug_selector(|| "outer-scroll".into())
                    .w(px(150.0))
                    .h(px(100.0))
                    .overflow_y_scroll()
                    .track_scroll(&self.outer)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(focusable_control(
                                div().id("first").h(px(30.0)).flex_none(),
                                true,
                                Vec::new(),
                            ))
                            .child(div().h(px(200.0)).flex_none())
                            .child(
                                div()
                                    .id("inner")
                                    .debug_selector(|| "inner-scroll".into())
                                    .w(px(100.0))
                                    .h(px(40.0))
                                    .flex_none()
                                    .overflow_x_scroll()
                                    .track_scroll(&self.inner)
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .w(px(230.0))
                                            .flex_none()
                                            .child(div().w(px(200.0)).flex_none())
                                            .child(focusable_control(
                                                div()
                                                    .id("last")
                                                    .debug_selector(|| {
                                                        "nested-focus-control".into()
                                                    })
                                                    .w(px(30.0))
                                                    .h(px(30.0))
                                                    .flex_none(),
                                                true,
                                                Vec::new(),
                                            )),
                                    ),
                            ),
                    )
            }
        }

        let (_, cx) = cx.add_window_view(|_, _| ScrollHarness {
            outer: ScrollHandle::new(),
            inner: ScrollHandle::new(),
        });
        cx.run_until_parked();
        cx.update(|window, _| window.focus_next());
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let outer = cx.debug_bounds("outer-scroll").unwrap();
        let inner = cx.debug_bounds("inner-scroll").unwrap();
        let target = cx.debug_bounds("nested-focus-control").unwrap();
        assert!(
            target.top() >= outer.top() && target.bottom() <= outer.bottom(),
            "target={target:?} outer={outer:?}"
        );
        assert!(
            target.left() >= inner.left() && target.right() <= inner.right(),
            "target={target:?} inner={inner:?}"
        );
    }

    #[test]
    fn inert_actions_keep_owner_navigation_and_modified_shortcuts() {
        for key in ["enter", "space"] {
            assert!(is_activation_key(key, false));
            assert!(!is_activation_key(key, true));
        }
        for key in ["tab", "escape", "up", "down", "left", "right", "a"] {
            assert!(!is_activation_key(key, false));
            assert!(!is_activation_key(key, true));
        }
    }
}
