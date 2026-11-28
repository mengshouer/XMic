//! Modal, read-only notice input never reaches the numeric editor.
use super::*;

impl Workspace {
    pub(super) fn notice_body_focus(&self, cx: &Context<Self>) -> FocusHandle {
        self.focuses
            .borrow_mut()
            .entry("notice-body".into())
            .or_insert_with(|| cx.focus_handle())
            .clone()
            .tab_stop(true)
    }

    pub(super) fn notice_can_select(&self, window: &Window) -> bool {
        self.notice.is_some()
            && !self.notice_error
            && window.is_window_active()
            && self
                .focuses
                .borrow()
                .get(&SharedString::from("notice-body"))
                .is_some_and(|focus| focus.is_focused(window))
    }

    pub(super) fn begin_notice_selection(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.notice_error || !window.is_window_active() {
            return;
        }
        self.notice_reveal = None;
        let index = self
            .notice_layouts
            .borrow()
            .index_for_position(event.position, &self.notice_list.logical_scroll_top());
        self.notice_body_focus(cx).focus(window);
        if let (Some((_, text)), Some(index)) = (&self.notice, index) {
            self.notice_selection
                .begin(text, index, event.modifiers.shift);
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn drag_notice_selection(
        &mut self,
        position: Point<Pixels>,
        window: &Window,
    ) -> bool {
        if !self.notice_selection.is_dragging() {
            return false;
        }
        if !self.notice_can_select(window) {
            return self.notice_selection.stop();
        }
        let scroll = self.notice_list.logical_scroll_top();
        let cache = self.notice_layouts.borrow();
        let index = cache.index_for_position(position, &scroll);
        let edge_scroll = cache.edge_scroll(position, &scroll, self.notice_rows.len()) != px(0.);
        if let (Some((_, text)), Some(index)) = (&self.notice, index) {
            self.notice_selection.drag(text, index) || edge_scroll
        } else {
            false
        }
    }

    pub(super) fn notice_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.notice.is_none() {
            return false;
        }
        self.notice_selection.stop();
        self.notice_reveal = None;
        let key = event.keystroke.key.as_str();
        if matches!(key, "tab" | "escape") || !self.notice_can_select(window) {
            return false;
        }
        let modifiers = event.keystroke.modifiers;
        if !modifiers.alt && !modifiers.platform && !modifiers.function {
            if modifiers.control && key == "a" {
                if let Some((_, text)) = &self.notice {
                    self.notice_selection.select_all(text);
                }
            } else if modifiers.control && key == "c" {
                let selected = self
                    .notice
                    .as_ref()
                    .and_then(|(_, text)| self.notice_selection.selected_text(text))
                    .map(str::to_owned);
                if let Some(text) = selected {
                    self.write_clipboard(text, cx);
                }
            } else if let Some((_, text)) = &self.notice {
                if self
                    .notice_selection
                    .key_down(text, key, modifiers.shift, modifiers.control)
                {
                    let index = self
                        .notice_rows
                        .partition_point(|row| row.end <= self.notice_selection.cursor());
                    if !self.notice_rows.is_empty() {
                        let row = index.min(self.notice_rows.len() - 1);
                        if self
                            .notice_layouts
                            .borrow()
                            .prepare_reveal(&self.notice_list, row)
                        {
                            self.notice_layouts.borrow_mut().invalidate();
                        }
                        self.notice_reveal = Some(self.notice_selection.cursor());
                    }
                } else if !modifiers.control {
                    let page = self.notice_layouts.borrow().page_height() * 0.85;
                    let delta = match key {
                        "up" => -px(17.),
                        "down" => px(17.),
                        "pageup" => -page,
                        "pagedown" => page,
                        _ => px(0.),
                    };
                    if delta != px(0.) {
                        self.notice_list.scroll_by(delta);
                        self.notice_layouts.borrow_mut().invalidate();
                    }
                }
            }
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        true
    }
}
