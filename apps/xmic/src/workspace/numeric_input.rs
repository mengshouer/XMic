//! Native text callbacks for the currently focused and editable number field.
use super::{Action, NumericEdit, Workspace};
use gpui::*;
use std::ops::Range;

impl Workspace {
    pub(super) fn native_numeric_path(&self, window: &Window) -> Option<String> {
        if self.notice.is_some() || !window.is_window_active() {
            return None;
        }
        let path = self.focuses.borrow().iter().find_map(|(id, focus)| {
            focus
                .is_focused(window)
                .then(|| id.strip_prefix("number").map(str::to_owned))
                .flatten()
        })?;
        (self
            .numbers
            .iter()
            .any(|spec| spec.path == path && !spec.slider)
            && !self.action_disabled(&Action::Edit(path.clone()))
            && self.numeric_layouts.borrow().contains_key(&path))
        .then_some(path)
    }

    fn prepare_native_numeric_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<&mut NumericEdit> {
        let path = self.native_numeric_path(window)?;
        if self.editing.as_ref().is_none_or(|edit| edit.path != path) {
            self.act(Action::Edit(path.clone()), window, cx);
        }
        self.editing.as_mut().filter(|edit| edit.path == path)
    }
}

impl EntityInputHandler for Workspace {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        *adjusted_range = None;
        let edit = self.prepare_native_numeric_edit(window, cx)?;
        let (text, adjusted) = edit.text_for_utf16_range(range);
        *adjusted_range = Some(adjusted);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let edit = self.prepare_native_numeric_edit(window, cx)?;
        Some(UTF16Selection {
            range: edit.selected_display_utf16_range(),
            reversed: edit.selection_reversed(),
        })
    }

    fn marked_text_range(
        &self,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let path = self.native_numeric_path(window)?;
        self.editing
            .as_ref()
            .filter(|edit| edit.path == path)?
            .marked_display_utf16_range()
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = self.prepare_native_numeric_edit(window, cx) {
            edit.commit_composition();
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(edit) = self.prepare_native_numeric_edit(window, cx) {
            edit.replace_native_text(range, text);
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(edit) = self.prepare_native_numeric_edit(window, cx) {
            edit.replace_and_mark_native_text(range, text, selected);
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let edit = self.prepare_native_numeric_edit(window, cx)?;
        let text = edit.display_text();
        let start = edit.display_byte_for_utf16_offset(range.start.min(range.end), false);
        let end = if range.is_empty() {
            start
        } else {
            edit.display_byte_for_utf16_offset(range.start.max(range.end), true)
        };
        let path = edit.path.clone();
        // GPUI's Windows platform applies the window scale factor to these logical coordinates.
        self.numeric_layouts
            .borrow()
            .get(&path)?
            .bounds_for_bytes(&text, start..end)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        let edit = self.prepare_native_numeric_edit(window, cx)?;
        let text = edit.display_text();
        let path = edit.path.clone();
        let index = self
            .numeric_layouts
            .borrow()
            .get(&path)?
            .index_for_position(&text, point)?;
        self.editing
            .as_ref()
            .map(|edit| edit.utf16_offset_for_display_byte(index))
    }
}
