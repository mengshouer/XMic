//! A single-line native URL editor with UTF-16 input, selection and horizontal caret reveal.
use super::{ControlBounds, design::Palette};
use gpui::{prelude::*, *};
use std::ops::Range;

#[cfg(test)]
#[path = "url_input_native_tests.rs"]
mod native_tests;

#[derive(Clone, Default)]
struct UrlEdit {
    text: String,
    anchor: usize,
    cursor: usize,
    marked: Option<Range<usize>>,
    composition: Option<(String, usize, usize)>,
}
impl UrlEdit {
    fn selection(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
    fn byte_at(text: &str, utf16: usize, ceil: bool) -> usize {
        let mut units = 0;
        for (byte, ch) in text.char_indices() {
            if utf16 <= units {
                return byte;
            }
            if utf16 < units + ch.len_utf16() {
                return byte + if ceil { ch.len_utf8() } else { 0 };
            }
            units += ch.len_utf16();
        }
        text.len()
    }
    fn utf16_at(&self, byte: usize) -> usize {
        self.text[..byte].encode_utf16().count()
    }
    fn range(&self, range: Range<usize>) -> Range<usize> {
        let start = Self::byte_at(&self.text, range.start.min(range.end), false);
        let end = if range.is_empty() {
            start
        } else {
            Self::byte_at(&self.text, range.start.max(range.end), true)
        };
        start..end
    }
    fn native_selection(&self) -> Range<usize> {
        let range = self.selection();
        self.utf16_at(range.start)..self.utf16_at(range.end)
    }
    fn move_to(&mut self, index: usize, extend: bool) {
        self.cursor = index;
        if !extend {
            self.anchor = index;
        }
    }
    fn key(&mut self, key: &str, extend: bool) {
        let range = self.selection();
        let previous = self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(byte, _)| byte);
        let next = self.cursor
            + self.text[self.cursor..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        let target = match key {
            "home" => 0,
            "end" => self.text.len(),
            "left" if !extend && !range.is_empty() => range.start,
            "right" if !extend && !range.is_empty() => range.end,
            "left" => previous,
            "right" => next,
            "backspace" | "delete" => {
                if range.is_empty() {
                    self.anchor = if key == "backspace" { previous } else { next };
                }
                self.replace(None, "", false, None);
                return;
            }
            _ => return,
        };
        self.move_to(target, extend);
    }
    fn replace(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        marked: bool,
        selected: Option<Range<usize>>,
    ) -> bool {
        let range = range
            .map(|range| self.range(range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection());
        if text.chars().any(char::is_control) || self.text.len() - range.len() + text.len() > 8192 {
            return false;
        }
        if marked && self.composition.is_none() {
            self.composition = Some((self.text.clone(), self.anchor, self.cursor));
        }
        self.text.replace_range(range.clone(), text);
        self.marked = (marked && !text.is_empty()).then_some(range.start..range.start + text.len());
        let selection = selected
            .map(|selected| {
                let start = Self::byte_at(text, selected.start.min(selected.end), false);
                let end = if selected.is_empty() {
                    start
                } else {
                    Self::byte_at(text, selected.start.max(selected.end), true)
                };
                range.start + start..range.start + end
            })
            .unwrap_or(range.start + text.len()..range.start + text.len());
        self.anchor = selection.start;
        self.cursor = selection.end;
        if !marked {
            self.composition = None;
        }
        true
    }
    fn cancel_composition(&mut self) {
        if let Some((text, anchor, cursor)) = self.composition.take() {
            self.text = text;
            self.anchor = anchor;
            self.cursor = cursor;
        }
        self.marked = None;
    }
}

pub(super) struct UrlInput {
    id: &'static str,
    placeholder: &'static str,
    edit: UrlEdit,
    pub(super) focus: FocusHandle,
    layout: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    origin: Point<Pixels>,
    offset: Pixels,
    selecting: bool,
    pub(super) disabled: bool,
    palette: Palette,
    controls: ControlBounds,
}
impl UrlInput {
    pub(super) fn new(
        id: &'static str,
        placeholder: &'static str,
        controls: ControlBounds,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            id,
            placeholder,
            edit: UrlEdit::default(),
            focus: cx.focus_handle(),
            layout: None,
            bounds: None,
            origin: Point::default(),
            offset: px(0.),
            selecting: false,
            disabled: false,
            palette: Palette::new(true),
            controls,
        }
    }
    pub(super) fn value(&self) -> String {
        self.edit.text.clone()
    }
    pub(super) fn set_saved(&mut self, value: Option<&str>, cx: &mut Context<Self>) {
        self.edit = UrlEdit {
            text: value.unwrap_or_default().into(),
            ..Default::default()
        };
        self.layout = None;
        self.offset = px(0.);
        cx.notify();
    }
    pub(super) fn set_palette(&mut self, palette: Palette, cx: &mut Context<Self>) {
        if self.palette.dark != palette.dark {
            self.palette = palette;
            cx.notify();
        }
    }
    fn index(&self, position: Point<Pixels>) -> usize {
        self.layout
            .as_ref()
            .filter(|line| line.text.as_ref() == self.edit.text)
            .map_or(0, |line| {
                line.closest_index_for_x(position.x - self.origin.x)
                    .min(self.edit.text.len())
            })
    }
    fn focused(&self, window: &Window) -> bool {
        !self.disabled && self.focus.is_focused(window) && window.is_window_active()
    }
}
impl EntityInputHandler for UrlInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if !self.focused(window) {
            return None;
        }
        let range = self.edit.range(range);
        *adjusted = Some(self.edit.utf16_at(range.start)..self.edit.utf16_at(range.end));
        Some(self.edit.text[range].into())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.focused(window).then(|| UTF16Selection {
            range: self.edit.native_selection(),
            reversed: self.edit.cursor < self.edit.anchor,
        })
    }
    fn marked_text_range(
        &self,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if !self.focused(window) {
            return None;
        }
        self.edit
            .marked
            .as_ref()
            .map(|range| self.edit.utf16_at(range.start)..self.edit.utf16_at(range.end))
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.edit.marked = None;
        self.edit.composition = None;
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focused(window) && self.edit.replace(range, text, false, None) {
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
        if self.focused(window) && self.edit.replace(range, text, true, selected) {
            cx.notify();
        }
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if !self.focused(window) {
            return None;
        }
        let range = self.edit.range(range);
        let line = self
            .layout
            .as_ref()
            .filter(|line| line.text.as_ref() == self.edit.text)?;
        let bounds = self.bounds?;
        let start =
            (self.origin.x + line.x_for_index(range.start)).clamp(bounds.left(), bounds.right());
        let end =
            (self.origin.x + line.x_for_index(range.end)).clamp(bounds.left(), bounds.right());
        Some(Bounds::new(
            point(start, bounds.top()),
            size((end - start).max(px(1.)), bounds.size.height),
        ))
    }
    fn character_index_for_point(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.focused(window)
            .then(|| self.edit.utf16_at(self.index(position)))
    }
}

struct UrlText(Entity<UrlInput>);
struct PaintedUrl {
    line: ShapedLine,
    origin: Point<Pixels>,
}
impl IntoElement for UrlText {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}
impl Element for UrlText {
    type RequestLayoutState = ();
    type PrepaintState = PaintedUrl;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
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
        style.size.width = relative(1.).into();
        style.size.height = px(20.).into();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PaintedUrl {
        let input = self.0.read(cx);
        let placeholder = input.edit.text.is_empty();
        let text: SharedString = if placeholder {
            input.placeholder.into()
        } else {
            input.edit.text.clone().into()
        };
        let style = window.text_style();
        let run = TextRun {
            color: rgb(if placeholder {
                input.palette.muted
            } else {
                input.palette.text
            })
            .into(),
            ..style.to_run(text.len())
        };
        let line = window.text_system().shape_line(text, px(12.), &[run], None);
        let offset = if input.focused(window) {
            let caret = line.x_for_index(input.edit.cursor);
            input
                .offset
                .min(caret)
                .max(caret - (bounds.size.width - px(3.)).max(px(1.)))
                .max(px(0.))
        } else {
            px(0.)
        };
        PaintedUrl {
            line,
            origin: bounds.origin - point(offset, px(0.)),
        }
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        painted: &mut PaintedUrl,
        window: &mut Window,
        cx: &mut App,
    ) {
        let input = self.0.read(cx);
        let focused = input.focused(window);
        let selection = input.edit.selection();
        let p = input.palette;
        let marked = input.edit.marked.clone();
        let cursor = input.edit.cursor;
        let focus = input.focus.clone();
        let disabled = input.disabled;
        let x = |byte| painted.origin.x + painted.line.x_for_index(byte);
        if focused && !selection.is_empty() {
            window.paint_quad(fill(
                Bounds::new(
                    point(x(selection.start), bounds.top()),
                    size(x(selection.end) - x(selection.start), bounds.size.height),
                ),
                rgba(if p.dark { 0x38bdf847 } else { 0x0284c733 }),
            ));
        }
        painted.line.paint(painted.origin, px(20.), window, cx).ok();
        if focused {
            if let Some(marked) = &marked {
                window.paint_quad(fill(
                    Bounds::new(
                        point(x(marked.start), bounds.bottom() - px(1.)),
                        size(x(marked.end) - x(marked.start), px(1.)),
                    ),
                    rgb(p.text),
                ));
            }
            window.paint_quad(fill(
                Bounds::new(
                    point(x(cursor), bounds.top() + px(2.)),
                    size(px(1.), px(16.)),
                ),
                rgb(p.accent),
            ));
        }
        if !disabled {
            window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        }
        self.0.update(cx, |input, _| {
            input.layout = Some(painted.line.clone());
            input.bounds = Some(bounds);
            input.origin = painted.origin;
            input.offset = bounds.left() - painted.origin.x;
            input.controls.borrow_mut().insert(input.id.into(), bounds);
        });
    }
}
impl Render for UrlInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.focused(window) {
            self.selecting = false;
            self.edit.cancel_composition();
        }
        let p = self.palette;
        div()
            .id(self.id)
            .w_full()
            .min_w_0()
            .h(px(34.))
            .flex_none()
            .px(px(9.))
            .py(px(6.))
            .overflow_hidden()
            .border_1()
            .border_color(rgb(if self.focused(window) {
                p.accent
            } else {
                p.line_strong
            }))
            .rounded(px(6.))
            .bg(rgb(p.raised))
            .font_family(super::MONO_FONT)
            .text_size(px(12.))
            .line_height(px(20.))
            .cursor(CursorStyle::IBeam)
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|input, event: &MouseDownEvent, window, cx| {
                    if input.disabled {
                        return;
                    }
                    input.focus.focus(window);
                    let index = input.index(event.position);
                    input.edit.move_to(index, event.modifiers.shift);
                    input.selecting = true;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|input, event: &MouseMoveEvent, _, cx| {
                if input.selecting && event.dragging() {
                    input.edit.move_to(input.index(event.position), true);
                    cx.notify();
                }
                if !event.dragging() {
                    input.selecting = false;
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|input, _, _, _| input.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|input, _, _, _| input.selecting = false),
            )
            .on_key_down(cx.listener(|input, event: &KeyDownEvent, window, cx| {
                if input.disabled {
                    return;
                }
                let key = event.keystroke.key.as_str();
                if key == "tab" {
                    input.edit.cancel_composition();
                    return;
                }
                if input.edit.marked.is_some() && key != "escape" {
                    return;
                }
                let modifiers = event.keystroke.modifiers;
                if modifiers.control || modifiers.platform {
                    match key {
                        "a" => {
                            input.edit.anchor = 0;
                            input.edit.cursor = input.edit.text.len();
                        }
                        "c" | "x" => {
                            let selection = input.edit.selection();
                            if !selection.is_empty() {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    input.edit.text[selection].into(),
                                ));
                                if key == "x" {
                                    input.edit.replace(None, "", false, None);
                                }
                            }
                        }
                        "v" => {
                            if let Some(text) =
                                cx.read_from_clipboard().and_then(|item| item.text())
                            {
                                input.edit.replace(None, &text, false, None);
                            }
                        }
                        _ => {}
                    }
                } else if key == "escape" {
                    input.edit.cancel_composition();
                } else if matches!(
                    key,
                    "left" | "right" | "home" | "end" | "backspace" | "delete"
                ) {
                    input.edit.key(key, modifiers.shift);
                }
                // Windows translates unhandled keydowns into native character input.
                if matches!(
                    key,
                    "enter" | "escape" | "backspace" | "delete" | "left" | "right" | "home" | "end"
                ) || ((modifiers.control || modifiers.platform)
                    && matches!(key, "a" | "c" | "x" | "v"))
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(UrlText(cx.entity()))
    }
}

#[cfg(test)]
mod tests {
    use super::UrlEdit;
    #[test]
    fn url_edits_keep_unicode_selection_and_surrogate_ranges_valid() {
        let mut edit = UrlEdit::default();
        assert!(edit.replace(None, "https://例子.test/🙂", false, None));
        edit.key("left", true);
        assert_eq!(&edit.text[edit.selection()], "🙂");
        let range = edit.native_selection();
        assert_eq!(range.len(), 2);
        let inside_surrogate = range.start + 1..range.end;
        assert!(edit.replace(Some(inside_surrogate), "feed", false, None));
        assert_eq!(edit.text, "https://例子.test/feed");
    }
    #[test]
    fn composition_selection_is_relative_to_the_inserted_text_and_cancel_restores() {
        let mut edit = UrlEdit::default();
        edit.replace(None, "https://host/", false, None);
        let original = edit.text.clone();
        edit.replace(None, "漢🙂", true, Some(1..3));
        assert_eq!(&edit.text[edit.selection()], "🙂");
        edit.cancel_composition();
        assert_eq!(edit.text, original);
        edit.replace(None, "字", true, None);
        edit.replace(None, "路径", false, None);
        assert_eq!(edit.text, "https://host/路径");
        assert!(edit.marked.is_none());
    }
    #[test]
    fn invalid_or_oversize_paste_preserves_text_and_selection() {
        let mut edit = UrlEdit::default();
        edit.replace(None, "https://host", false, None);
        edit.key("left", true);
        let text = edit.text.clone();
        let range = edit.selection();
        for invalid in [
            "line\nfeed".to_owned(),
            "embedded\0null".into(),
            "x".repeat(8193),
        ] {
            assert!(!edit.replace(None, &invalid, false, None));
            assert_eq!(edit.text, text);
            assert_eq!(edit.selection(), range);
        }
    }
    #[test]
    fn directional_navigation_and_partial_delete_use_selected_substrings() {
        let mut edit = UrlEdit::default();
        edit.replace(None, "https://host/feed", false, None);
        for _ in 0..4 {
            edit.key("left", true);
        }
        assert_eq!(&edit.text[edit.selection()], "feed");
        edit.key("delete", false);
        assert_eq!(edit.text, "https://host/");
        edit.key("home", false);
        edit.key("right", true);
        edit.key("backspace", false);
        assert_eq!(edit.text, "ttps://host/");
    }
}
