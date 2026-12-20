//! ASCII decimal editing with transient native marked-text composition.
use std::ops::Range;

const MAX_FRACTIONAL_DIGITS: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Composition {
    display: String,
    marked: Range<usize>,
    selected: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumericEdit {
    pub path: String,
    pub text: String,
    pub cursor: usize,
    anchor: usize,
    selecting: bool,
    composition: Option<Composition>,
}
impl NumericEdit {
    pub fn new(path: String, text: String) -> Self {
        assert!(
            valid_decimal(&text),
            "numeric drafts must be ASCII decimals"
        );
        Self {
            path,
            cursor: text.len(),
            anchor: text.len(),
            selecting: false,
            composition: None,
            text,
        }
    }
    pub fn selection_range(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
    pub fn selected_text(&self) -> Option<&str> {
        let range = self.selection_range();
        (!range.is_empty()).then(|| &self.text[range])
    }
    pub fn begin_selection(&mut self, index: usize, extend: bool) {
        self.cancel_composition();
        self.cursor = floor_char_boundary(&self.text, index.min(self.text.len()));
        if !extend {
            self.anchor = self.cursor;
        }
        self.selecting = true;
    }
    pub fn drag_selection(&mut self, index: usize) {
        if self.selecting {
            self.cursor = floor_char_boundary(&self.text, index.min(self.text.len()));
        }
    }
    pub fn end_selection(&mut self) {
        self.selecting = false;
    }
    pub fn is_selecting(&self) -> bool {
        self.selecting
    }
    pub fn select_all(&mut self) {
        self.cancel_composition();
        self.end_selection();
        self.anchor = 0;
        self.cursor = self.text.len();
    }
    pub fn insert(&mut self, value: &str) {
        self.cancel_composition();
        self.replace_validated(self.selection_range(), value);
    }
    pub fn cut(&mut self) -> Option<String> {
        self.cancel_composition();
        let text = self.selected_text()?.to_owned();
        self.delete_selection();
        Some(text)
    }
    fn delete_selection(&mut self) -> bool {
        let range = self.selection_range();
        if range.is_empty() {
            return false;
        }
        self.text.replace_range(range.clone(), "");
        self.cursor = range.start;
        self.anchor = self.cursor;
        true
    }
    pub fn backspace(&mut self) {
        self.cancel_composition();
        if !self.delete_selection() && self.cursor > 0 {
            self.cursor -= 1;
            self.text.remove(self.cursor);
            self.anchor = self.cursor;
        }
    }
    pub fn delete(&mut self) {
        self.cancel_composition();
        if !self.delete_selection() && self.cursor < self.text.len() {
            self.text.remove(self.cursor);
        }
    }
    pub fn key_down(&mut self, key: &str, _key_char: Option<&str>, shift: bool) {
        self.end_selection();
        match key {
            "backspace" => self.backspace(),
            "delete" => self.delete(),
            "left" | "right" | "home" | "end" => self.move_cursor(key, shift),
            _ => {}
        }
    }
    pub fn move_cursor(&mut self, key: &str, extend: bool) {
        self.cancel_composition();
        self.end_selection();
        let range = self.selection_range();
        self.cursor = match key {
            "home" => 0,
            "end" => self.text.len(),
            "left" => {
                if !extend && !range.is_empty() {
                    range.start
                } else {
                    self.cursor.saturating_sub(1)
                }
            }
            "right" => {
                if !extend && !range.is_empty() {
                    range.end
                } else {
                    (self.cursor + 1).min(self.text.len())
                }
            }
            _ => return,
        };
        if !extend {
            self.anchor = self.cursor;
        }
    }

    pub fn display_text(&self) -> String {
        self.composition.as_ref().map_or_else(
            || self.text.clone(),
            |composition| composition.display.clone(),
        )
    }

    pub fn display_selection_range(&self) -> Range<usize> {
        self.composition.as_ref().map_or_else(
            || self.selection_range(),
            |composition| composition.selected.clone(),
        )
    }

    pub fn selection_reversed(&self) -> bool {
        self.composition.is_none() && self.cursor < self.anchor
    }

    pub fn marked_display_range(&self) -> Option<Range<usize>> {
        self.composition
            .as_ref()
            .map(|composition| composition.marked.clone())
    }

    pub fn display_caret(&self) -> Option<usize> {
        let range = self.display_selection_range();
        range.is_empty().then_some(range.end)
    }

    pub fn is_composing(&self) -> bool {
        self.composition.is_some()
    }

    pub fn selected_display_utf16_range(&self) -> Range<usize> {
        let display = self.display_text();
        byte_range_to_utf16(&display, &self.display_selection_range())
    }

    pub fn marked_display_utf16_range(&self) -> Option<Range<usize>> {
        let display = self.display_text();
        self.marked_display_range()
            .map(|range| byte_range_to_utf16(&display, &range))
    }

    pub fn text_for_utf16_range(&self, range: Range<usize>) -> (String, Range<usize>) {
        let display = self.display_text();
        let bytes = utf16_range_to_bytes(&display, &range);
        let adjusted = byte_range_to_utf16(&display, &bytes);
        (display[bytes].to_owned(), adjusted)
    }

    pub fn utf16_offset_for_display_byte(&self, offset: usize) -> usize {
        let display = self.display_text();
        byte_offset_to_utf16(
            &display,
            floor_char_boundary(&display, offset.min(display.len())),
        )
    }

    pub fn display_byte_for_utf16_offset(&self, offset: usize, round_up: bool) -> usize {
        utf16_offset_to_byte(&self.display_text(), offset, round_up)
    }

    pub fn committed_index_for_display_byte(&self, offset: usize) -> usize {
        let display = self.display_text();
        let offset = floor_char_boundary(&display, offset);
        let prefix = self
            .text
            .bytes()
            .zip(display.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        if offset <= prefix {
            return offset;
        }
        let suffix = self.text[prefix..]
            .bytes()
            .rev()
            .zip(display[prefix..].bytes().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let display_suffix = display.len() - suffix;
        if offset >= display_suffix {
            self.text.len() - suffix + offset - display_suffix
        } else {
            prefix
        }
    }

    pub fn replace_native_text(&mut self, range_utf16: Option<Range<usize>>, value: &str) -> bool {
        if self.composition.is_some() && range_utf16.is_none() && value.is_empty() {
            return self.cancel_composition();
        }
        let mut display = self.display_text();
        let range = self.native_replacement_range(&display, range_utf16);
        display.replace_range(range.clone(), value);
        self.composition = None;
        self.accept_decimal(display, range.start + value.len())
    }

    pub fn replace_and_mark_native_text(
        &mut self,
        range_utf16: Option<Range<usize>>,
        value: &str,
        selected_utf16: Option<Range<usize>>,
    ) {
        if value.is_empty() {
            self.cancel_composition();
            return;
        }
        // Single-line fields cannot display embedded newlines or control characters.
        if value.chars().any(char::is_control) {
            return;
        }
        let mut display = self.display_text();
        let range = self.native_replacement_range(&display, range_utf16);
        display.replace_range(range.clone(), value);
        let local = selected_utf16
            .map(|selection| utf16_range_to_bytes(value, &selection))
            .unwrap_or(value.len()..value.len());
        self.end_selection();
        self.composition = Some(Composition {
            display,
            marked: range.start..range.start + value.len(),
            selected: range.start + local.start..range.start + local.end,
        });
    }

    pub fn cancel_composition(&mut self) -> bool {
        self.composition.take().is_some()
    }

    pub fn commit_composition(&mut self) -> bool {
        let Some(composition) = self.composition.take() else {
            return false;
        };
        self.accept_decimal(composition.display, composition.selected.end)
    }

    fn native_replacement_range(
        &self,
        display: &str,
        range_utf16: Option<Range<usize>>,
    ) -> Range<usize> {
        range_utf16
            .map(|range| utf16_range_to_bytes(display, &range))
            .or_else(|| self.marked_display_range())
            .unwrap_or_else(|| self.selection_range())
    }

    fn replace_validated(&mut self, range: Range<usize>, value: &str) -> bool {
        let mut candidate = self.text.clone();
        candidate.replace_range(range.clone(), value);
        self.accept_decimal(candidate, range.start + value.len())
    }

    fn accept_decimal(&mut self, candidate: String, cursor: usize) -> bool {
        if !valid_decimal(&candidate) {
            return false;
        }
        self.text = candidate;
        self.cursor = cursor;
        self.anchor = self.cursor;
        self.selecting = false;
        true
    }
}

fn valid_decimal(candidate: &str) -> bool {
    let unsigned = candidate.strip_prefix('-').unwrap_or(candidate);
    unsigned.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
        && unsigned.bytes().filter(|ch| *ch == b'.').count() <= 1
        && unsigned
            .split_once('.')
            .is_none_or(|(_, fraction)| fraction.len() <= MAX_FRACTIONAL_DIGITS)
}

fn floor_char_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn utf16_offset_to_byte(text: &str, offset: usize, round_up: bool) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if offset == units {
            return byte;
        }
        let next = units + ch.len_utf16();
        if offset < next {
            return if round_up { byte + ch.len_utf8() } else { byte };
        }
        units = next;
    }
    text.len()
}

fn utf16_range_to_bytes(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = range.start.min(range.end);
    let end = range.end.max(range.start);
    if start == end {
        let byte = utf16_offset_to_byte(text, start, false);
        return byte..byte;
    }
    let byte_start = utf16_offset_to_byte(text, start, false);
    let byte_end = utf16_offset_to_byte(text, end, true);
    byte_start..byte_end.max(byte_start)
}

fn byte_offset_to_utf16(text: &str, offset: usize) -> usize {
    text.get(..offset)
        .unwrap_or_else(|| &text[..floor_char_boundary(text, offset)])
        .encode_utf16()
        .count()
}

fn byte_range_to_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    byte_offset_to_utf16(text, range.start)..byte_offset_to_utf16(text, range.end)
}

#[cfg(test)]
mod tests {
    use super::NumericEdit;

    fn edit(text: &str) -> NumericEdit {
        NumericEdit::new("gain".into(), text.into())
    }

    fn select_from_to(edit: &mut NumericEdit, anchor: usize, cursor: usize) {
        edit.move_cursor("home", false);
        for _ in 0..anchor {
            edit.move_cursor("right", false);
        }
        let key = if cursor < anchor { "left" } else { "right" };
        for _ in 0..anchor.abs_diff(cursor) {
            edit.move_cursor(key, true);
        }
    }

    #[test]
    fn partial_negative_decimal_remains_editable() {
        let mut edit = edit("");
        for ch in ["-", ".", "5"] {
            edit.insert(ch);
        }
        assert_eq!(edit.text, "-.5");
        edit.insert(".");
        edit.insert("NaN");
        edit.insert("e9");
        assert_eq!(edit.text, "-.5");
    }

    #[test]
    fn selection_replacement_and_cursor_edits_preserve_a_decimal() {
        let mut edit = edit("0.85");
        edit.select_all();
        edit.insert("-12.5");
        edit.move_cursor("home", false);
        edit.move_cursor("right", false);
        edit.delete();
        edit.insert("3");
        assert_eq!(edit.text, "-32.5");
        edit.move_cursor("end", false);
        edit.backspace();
        assert_eq!(edit.text, "-32.");
    }

    #[test]
    fn invalid_paste_keeps_the_original_selection() {
        let mut edit = edit("120");
        edit.select_all();
        let before = edit.clone();
        edit.insert("7-2");
        assert_eq!(edit, before);
        edit.insert("350");
        assert_eq!(edit.text, "350");
        assert_eq!(edit.selection_range(), 3..3);
        assert_eq!(edit.cursor, 3);
    }

    #[test]
    fn shift_navigation_preserves_anchor_when_crossing_it() {
        let mut edit = edit("-12.5");
        select_from_to(&mut edit, 2, 0);
        assert_eq!(edit.selected_text(), Some("-1"));
        assert_eq!(edit.cursor, 0);
        edit.move_cursor("right", true);
        edit.move_cursor("right", true);
        assert_eq!(edit.selected_text(), None);
        edit.move_cursor("right", true);
        assert_eq!(edit.selection_range(), 2..3);
        assert_eq!(edit.selected_text(), Some("2"));
        assert_eq!(edit.cursor, 3);
        edit.move_cursor("home", true);
        assert_eq!(edit.selection_range(), 0..2);
        assert_eq!(edit.cursor, 0);
        edit.move_cursor("end", true);
        assert_eq!(edit.selection_range(), 2..5);
        assert_eq!(edit.cursor, 5);
    }

    #[test]
    fn ordinary_arrows_collapse_both_selection_directions_before_moving() {
        for (anchor, cursor) in [(1, 4), (4, 1)] {
            let mut edit = edit("12345");
            select_from_to(&mut edit, anchor, cursor);
            let mut right = edit.clone();
            edit.move_cursor("left", false);
            assert_eq!(edit.selection_range(), 1..1);
            edit.move_cursor("left", false);
            assert_eq!(edit.selection_range(), 0..0);
            right.move_cursor("right", false);
            assert_eq!(right.selection_range(), 4..4);
            right.move_cursor("right", false);
            assert_eq!(right.selection_range(), 5..5);
        }
    }

    #[test]
    fn home_and_end_without_shift_clear_the_selection_anchor() {
        let mut edit = edit("12345");
        select_from_to(&mut edit, 1, 4);
        edit.move_cursor("home", false);
        edit.move_cursor("right", true);
        assert_eq!(edit.selected_text(), Some("1"));
        edit.move_cursor("end", false);
        edit.move_cursor("left", true);
        assert_eq!(edit.selected_text(), Some("5"));
        assert_eq!(edit.cursor, 4);
    }

    #[test]
    fn inserting_into_a_partial_selection_preserves_surrounding_digits() {
        for (anchor, cursor) in [(1, 4), (4, 1)] {
            let mut edit = edit("-123.45");
            select_from_to(&mut edit, anchor, cursor);
            edit.insert("9");
            assert_eq!(edit.text, "-9.45");
            assert_eq!(edit.selection_range(), 2..2);
            edit.insert("8");
            assert_eq!(edit.text, "-98.45");
        }
    }

    #[test]
    fn deleting_a_partial_selection_removes_exactly_that_range() {
        for (anchor, cursor) in [(1, 4), (4, 1)] {
            for backspace in [false, true] {
                let mut edit = edit("-123.45");
                select_from_to(&mut edit, anchor, cursor);
                if backspace {
                    edit.backspace();
                } else {
                    edit.delete();
                }
                assert_eq!(edit.text, "-.45");
                assert_eq!(edit.selection_range(), 1..1);
                edit.insert("2");
                assert_eq!(edit.text, "-2.45");
            }
        }
    }

    #[test]
    fn copy_keeps_selection_and_cut_returns_only_the_selected_text() {
        let mut edit = edit("123.45");
        select_from_to(&mut edit, 3, 1);
        let before = edit.clone();
        assert_eq!(edit.selected_text(), Some("23"));
        assert_eq!(edit, before);
        assert_eq!(edit.cut().as_deref(), Some("23"));
        assert_eq!(edit.text, "1.45");
        assert_eq!(edit.selection_range(), 1..1);
        let after_cut = edit.clone();
        assert_eq!(edit.cut(), None);
        assert_eq!(edit, after_cut);
    }

    #[test]
    fn select_all_can_be_shrunk_replaced_or_cut() {
        let mut edit = edit("-12.5");
        edit.select_all();
        assert_eq!(edit.selected_text(), Some("-12.5"));
        edit.move_cursor("left", true);
        assert_eq!(edit.selected_text(), Some("-12."));
        edit.insert("3.");
        assert_eq!(edit.text, "3.5");
        edit.select_all();
        assert_eq!(edit.cut().as_deref(), Some("3.5"));
        assert_eq!(edit.text, "");
        assert_eq!(edit.selection_range(), 0..0);
    }

    #[test]
    fn rejected_partial_pastes_preserve_text_selection_and_direction() {
        for (anchor, cursor) in [(1, 3), (3, 1)] {
            for invalid in [".", "--", "7-2", "NaN", "1e3", "1\n", "３", "é", "\0"] {
                let mut edit = edit("123.45");
                select_from_to(&mut edit, anchor, cursor);
                let before = edit.clone();
                edit.insert(invalid);
                assert_eq!(edit, before, "invalid paste {invalid:?}");
                edit.insert("8");
                assert_eq!(edit.text, "18.45");
            }
        }
    }

    #[test]
    fn replacing_selected_punctuation_validates_the_resulting_decimal() {
        let mut edit = edit("-1.25");
        select_from_to(&mut edit, 2, 3);
        edit.insert(".");
        assert_eq!(edit.text, "-1.25");
        select_from_to(&mut edit, 0, 1);
        edit.insert("");
        assert_eq!(edit.text, "1.25");
        edit.insert("-");
        assert_eq!(edit.text, "-1.25");
    }

    #[test]
    fn navigation_and_deletion_at_empty_or_text_boundaries_are_safe() {
        for value in ["", "-", ".", "-.", "12.5"] {
            let mut edit = edit(value);
            edit.move_cursor("end", false);
            edit.delete();
            edit.move_cursor("right", true);
            assert_eq!(edit.text, value);
            assert_eq!(edit.selection_range(), value.len()..value.len());
            edit.move_cursor("home", false);
            edit.backspace();
            edit.move_cursor("left", true);
            assert_eq!(edit.text, value);
            assert_eq!(edit.selection_range(), 0..0);
        }
    }

    #[test]
    fn key_events_extend_and_replace_a_selection() {
        let mut edit = edit("123.45");
        edit.key_down("home", None, false);
        edit.key_down("right", None, false);
        edit.key_down("right", None, true);
        edit.key_down("right", None, true);
        assert_eq!(edit.selected_text(), Some("23"));
        edit.key_down("8", Some("8"), false);
        edit.replace_native_text(None, "8");
        assert_eq!(edit.text, "18.45");
        edit.key_down("left", None, true);
        edit.key_down("backspace", None, false);
        assert_eq!(edit.text, "1.45");
        edit.key_down("delete", None, false);
        assert_eq!(edit.text, "145");
    }

    #[test]
    fn typed_characters_are_inserted_only_by_native_text_input() {
        let mut edit = edit("");
        edit.key_down("minus", None, false);
        edit.key_down("1", Some("1"), false);
        assert_eq!(edit.text, "");
        assert!(edit.replace_native_text(None, "-"));
        assert!(edit.replace_native_text(None, "1"));
        edit.key_down("period", None, false);
        edit.key_down("5", Some("5"), false);
        assert_eq!(edit.text, "-1");
        assert!(edit.replace_native_text(None, ".5"));
        assert_eq!(edit.text, "-1.5");
    }

    #[test]
    fn mouse_click_places_the_caret_and_preserves_uncommitted_text() {
        let mut edit = edit("-12.5");
        edit.select_all();
        edit.insert("-30.75");
        edit.begin_selection(2, false);
        assert_eq!(edit.text, "-30.75");
        assert_eq!(edit.selection_range(), 2..2);
        assert!(edit.is_selecting());
        edit.end_selection();
        edit.insert("1");
        assert_eq!(edit.text, "-310.75");
    }

    #[test]
    fn mouse_drag_crosses_the_anchor_in_both_directions() {
        let mut edit = edit("-123.45");
        edit.begin_selection(3, false);
        edit.drag_selection(0);
        assert_eq!(edit.selected_text(), Some("-12"));
        assert_eq!(edit.cursor, 0);
        edit.drag_selection(3);
        assert_eq!(edit.selected_text(), None);
        edit.drag_selection(6);
        assert_eq!(edit.selected_text(), Some("3.4"));
        assert_eq!(edit.cursor, 6);
        edit.drag_selection(1);
        assert_eq!(edit.selected_text(), Some("12"));
    }

    #[test]
    fn shift_click_preserves_the_directional_anchor() {
        let mut edit = edit("123.45");
        select_from_to(&mut edit, 4, 1);
        edit.begin_selection(6, true);
        assert_eq!(edit.selection_range(), 4..6);
        edit.drag_selection(2);
        assert_eq!(edit.selection_range(), 2..4);
        edit.end_selection();
        edit.begin_selection(0, true);
        assert_eq!(edit.selection_range(), 0..4);
        edit.begin_selection(1, false);
        assert_eq!(edit.selection_range(), 1..1);
    }

    #[test]
    fn mouse_positions_are_clamped_for_empty_and_nonempty_values() {
        for value in ["", "-", "12.5"] {
            let mut edit = edit(value);
            edit.begin_selection(usize::MAX, false);
            assert_eq!(edit.selection_range(), value.len()..value.len());
            edit.drag_selection(0);
            assert_eq!(edit.selection_range(), 0..value.len());
            edit.drag_selection(usize::MAX);
            assert_eq!(edit.selection_range(), value.len()..value.len());
        }
    }

    #[test]
    fn released_mouse_selection_cannot_be_changed_by_later_moves() {
        let mut edit = edit("123.45");
        edit.begin_selection(4, false);
        edit.drag_selection(1);
        edit.end_selection();
        let released = edit.clone();
        edit.drag_selection(6);
        assert_eq!(edit, released);
        assert_eq!(edit.selected_text(), Some("23."));
    }

    #[test]
    fn keyboard_navigation_stops_a_mouse_drag_and_uses_its_selection() {
        let mut edit = edit("123.45");
        edit.begin_selection(1, false);
        edit.drag_selection(4);
        edit.key_down("left", None, false);
        assert!(!edit.is_selecting());
        assert_eq!(edit.selection_range(), 1..1);
        edit.drag_selection(6);
        assert_eq!(edit.selection_range(), 1..1);
        edit.key_down("right", None, true);
        assert_eq!(edit.selected_text(), Some("2"));
    }

    #[test]
    fn mouse_selection_supports_cut_and_rejects_invalid_replacement() {
        let mut edit = edit("-123.45");
        edit.begin_selection(4, false);
        edit.drag_selection(1);
        edit.end_selection();
        let before = edit.clone();
        edit.insert("bad paste");
        assert_eq!(edit, before);
        assert_eq!(edit.cut().as_deref(), Some("123"));
        assert_eq!(edit.text, "-.45");
        assert_eq!(edit.selection_range(), 1..1);
    }

    #[test]
    fn native_composition_keeps_unicode_transient_and_maps_utf16_selection() {
        let mut edit = edit("12.3");
        select_from_to(&mut edit, 1, 3);
        edit.replace_and_mark_native_text(None, "漢🙂", Some(1..3));
        assert_eq!(edit.text, "12.3");
        assert_eq!(edit.display_text(), "1漢🙂3");
        assert_eq!(edit.marked_display_range(), Some(1..8));
        assert_eq!(edit.display_selection_range(), 4..8);
        assert_eq!(edit.selected_display_utf16_range(), 2..4);
        assert_eq!(edit.marked_display_utf16_range(), Some(1..4));
    }

    #[test]
    fn native_composition_updates_replace_the_original_selection() {
        let mut edit = edit("12.3");
        select_from_to(&mut edit, 1, 3);
        edit.replace_and_mark_native_text(None, "漢", Some(0..1));
        edit.replace_and_mark_native_text(None, "34", Some(1..1));
        assert_eq!(edit.display_text(), "1343");
        assert!(edit.commit_composition());
        assert_eq!(edit.text, "1343");
        assert_eq!(edit.selection_range(), 2..2);
        assert!(!edit.is_composing());
    }

    #[test]
    fn invalid_native_commit_restores_the_original_directional_selection() {
        let mut edit = edit("12.3");
        select_from_to(&mut edit, 3, 1);
        let selection = edit.selection_range();
        let cursor = edit.cursor;
        edit.replace_and_mark_native_text(None, "x", Some(1..1));
        assert!(!edit.commit_composition());
        assert_eq!(edit.text, "12.3");
        assert_eq!(edit.selection_range(), selection);
        assert_eq!(edit.cursor, cursor);
        assert!(!edit.is_composing());
    }

    #[test]
    fn cancelled_native_composition_restores_original_text_and_selection() {
        let mut edit = edit("12.3");
        select_from_to(&mut edit, 1, 3);
        let before = edit.clone();
        edit.replace_and_mark_native_text(None, "🙂", Some(2..2));
        assert_eq!(edit.display_text(), "1🙂3");
        assert!(edit.replace_native_text(None, ""));
        assert_eq!(edit, before);
    }

    #[test]
    fn explicit_native_utf16_replacement_uses_scalar_safe_document_ranges() {
        let mut first = edit("12.3");
        first.replace_and_mark_native_text(Some(1..1), "🙂", None);
        assert!(first.replace_native_text(Some(1..3), "4"));
        assert_eq!(first.text, "142.3");
        let mut edit = edit("12.3");
        edit.replace_and_mark_native_text(Some(1..3), "🙂", Some(0..0));
        assert_eq!(edit.display_text(), "1🙂3");
        assert!(edit.replace_native_text(None, "2"));
        assert_eq!(edit.text, "123");
    }

    #[test]
    fn explicit_replacement_after_marked_text_maps_to_the_committed_suffix() {
        let mut edit = edit("123.4");
        edit.replace_and_mark_native_text(Some(1..2), "8", Some(1..1));
        assert_eq!(edit.display_text(), "183.4");
        assert!(edit.replace_native_text(Some(2..3), "9"));
        assert_eq!(edit.text, "189.4");
    }

    #[test]
    fn utf16_text_queries_adjust_surrogate_interior_ranges_safely() {
        let mut edit = edit("12");
        edit.replace_and_mark_native_text(Some(1..1), "🙂x", Some(0..0));
        assert_eq!(edit.display_text(), "1🙂x2");
        let (text, actual) = edit.text_for_utf16_range(2..3);
        assert_eq!(text, "🙂");
        assert_eq!(actual, 1..3);
        let (text, actual) = edit.text_for_utf16_range(2..2);
        assert_eq!(text, "");
        assert_eq!(actual, 1..1);
    }

    #[test]
    fn native_input_does_not_duplicate_keydown_and_rejects_non_decimal_commit() {
        let mut edit = edit("7");
        edit.select_all();
        edit.key_down("8", Some("8"), false);
        assert_eq!(edit.text, "7");
        assert!(edit.replace_native_text(None, "8"));
        assert_eq!(edit.text, "8");
        let before = edit.clone();
        assert!(!edit.replace_native_text(None, "漢"));
        assert_eq!(edit, before);
    }

    #[test]
    fn native_replacement_at_empty_composition_caret_does_not_delete_original_range() {
        let mut edit = edit("123");
        edit.replace_and_mark_native_text(Some(1..2), "8", Some(1..1));
        assert!(edit.replace_native_text(Some(2..2), "4"));
        assert_eq!(edit.text, "1843");
    }

    #[test]
    fn mouse_position_inside_composition_maps_back_to_replaced_committed_range() {
        let mut edit = edit("123.4");
        edit.replace_and_mark_native_text(Some(1..2), "漢🙂", Some(0..0));
        let display = edit.display_text();
        assert_eq!(edit.committed_index_for_display_byte(0), 0);
        assert_eq!(edit.committed_index_for_display_byte(4), 1);
        assert_eq!(edit.committed_index_for_display_byte(display.len()), 5);
        assert!(edit.cancel_composition());
        assert_eq!(edit.text, "123.4");
    }

    #[test]
    fn unmark_commit_and_native_cancel_are_separate_transitions() {
        let mut edit = edit("12");
        edit.replace_and_mark_native_text(Some(1..2), "3", None);
        assert!(edit.commit_composition());
        assert_eq!(edit.text, "13");
        edit.replace_and_mark_native_text(Some(1..2), "漢", None);
        assert!(!edit.commit_composition());
        assert_eq!(edit.text, "13");
    }

    #[test]
    fn replacement_inside_marked_text_keeps_unaffected_characters() {
        let mut edit = edit("123");
        edit.replace_and_mark_native_text(Some(1..2), "漢8", None);
        edit.replace_and_mark_native_text(Some(1..2), "9", Some(1..1));
        assert_eq!(edit.display_text(), "1983");
        assert_eq!(edit.marked_display_range(), Some(1..2));
        assert!(edit.replace_native_text(None, "7"));
        assert_eq!(edit.text, "1783");
    }

    #[test]
    fn selected_composition_range_is_relative_to_new_text_only() {
        let mut edit = edit("1234.5");
        edit.replace_and_mark_native_text(Some(2..5), "🙂漢", Some(2..3));
        assert_eq!(edit.display_text(), "12🙂漢5");
        assert_eq!(edit.selected_display_utf16_range(), 4..5);
        assert_eq!(edit.display_selection_range(), 6..9);
    }

    #[test]
    fn utf16_ranges_are_clamped_and_surrogate_carets_stay_collapsed() {
        let mut edit = edit("12");
        edit.replace_and_mark_native_text(Some(1..1), "🙂", Some(1..1));
        assert_eq!(edit.display_selection_range(), 1..1);
        assert_eq!(edit.selected_display_utf16_range(), 1..1);
        let (text, range) = edit.text_for_utf16_range(usize::MAX..usize::MAX);
        assert!(text.is_empty());
        assert_eq!(range, 4..4);
        edit.replace_and_mark_native_text(None, "🙂", Some(usize::MAX..usize::MAX));
        assert_eq!(edit.selected_display_utf16_range(), 3..3);
    }

    #[test]
    fn empty_marked_update_restores_both_selection_directions() {
        for (anchor, cursor) in [(1, 3), (3, 1)] {
            let mut edit = edit("123.4");
            select_from_to(&mut edit, anchor, cursor);
            let before = edit.clone();
            edit.replace_and_mark_native_text(None, "漢", None);
            edit.replace_and_mark_native_text(None, "", None);
            assert_eq!(edit, before);
        }
    }

    #[test]
    fn navigation_and_clipboard_edits_cancel_marked_text_before_using_ascii_indices() {
        let mut base = edit("123.4");
        select_from_to(&mut base, 3, 1);
        for operation in ["left", "right", "backspace", "delete", "cut", "paste"] {
            let mut edit = base.clone();
            edit.replace_and_mark_native_text(None, "🙂漢", None);
            match operation {
                "cut" => {
                    edit.cut();
                }
                "paste" => edit.insert("8"),
                _ => edit.key_down(operation, None, false),
            }
            assert!(!edit.is_composing());
            assert!(edit.text.is_ascii());
            assert!(edit.cursor <= edit.text.len());
        }
    }

    #[test]
    fn unicode_range_matrix_never_splits_a_scalar_or_commits_non_decimal_text() {
        for marked in ["漢", "🙂", "a\u{301}", "🙂漢8", "8"] {
            for start in 0..8 {
                for end in start..8 {
                    let mut edit = edit("123");
                    edit.replace_and_mark_native_text(Some(1..2), marked, Some(start..end));
                    let display = edit.display_text();
                    let selected = edit.display_selection_range();
                    assert!(display.is_char_boundary(selected.start));
                    assert!(display.is_char_boundary(selected.end));
                    let (_, actual) = edit.text_for_utf16_range(start..end);
                    assert!(actual.start <= actual.end);
                    edit.replace_native_text(Some(start..end), "4");
                    assert!(edit.text.is_ascii());
                    assert!(super::valid_decimal(&edit.text));
                    assert!(!edit.is_composing());
                }
            }
        }
    }

    #[test]
    fn unknown_navigation_keeps_the_current_selection() {
        let mut edit = edit("123.45");
        select_from_to(&mut edit, 4, 1);
        let before = edit.clone();
        edit.move_cursor("up", false);
        assert_eq!(edit, before);
    }
}
