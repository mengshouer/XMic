//! Source-byte selection for read-only, virtualized license text.
use gpui::SharedString;
use std::ops::Range;

#[derive(Clone, Debug)]
pub(super) struct NoticeRow {
    pub text: SharedString,
    pub content: Range<usize>,
    pub end: usize,
}

pub(super) fn notice_rows(source: &str) -> Vec<NoticeRow> {
    let mut start = 0;
    let mut rows = Vec::new();
    for line in source.split_inclusive('\n') {
        let content = line
            .strip_suffix('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .unwrap_or(line);
        rows.push(NoticeRow {
            text: content.to_owned().into(),
            content: start..start + content.len(),
            end: start + line.len(),
        });
        start += line.len();
    }
    rows
}

pub(super) fn char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[derive(Default, Debug)]
pub(super) struct NoticeSelection {
    anchor: usize,
    cursor: usize,
    dragging: bool,
}

impl NoticeSelection {
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    pub fn begin(&mut self, text: &str, index: usize, extend: bool) {
        self.cursor = char_boundary(text, index);
        self.anchor = if extend {
            char_boundary(text, self.anchor)
        } else {
            self.cursor
        };
        self.dragging = true;
    }

    pub fn drag(&mut self, text: &str, index: usize) -> bool {
        if !self.dragging {
            return false;
        }
        let cursor = char_boundary(text, index);
        let changed = self.cursor != cursor;
        self.cursor = cursor;
        changed
    }

    pub fn stop(&mut self) -> bool {
        std::mem::take(&mut self.dragging)
    }

    pub fn select_all(&mut self, text: &str) {
        self.anchor = 0;
        self.cursor = text.len();
        self.dragging = false;
    }

    pub fn selected_text<'a>(&self, text: &'a str) -> Option<&'a str> {
        let range = self.range();
        (!range.is_empty()).then(|| text.get(range)).flatten()
    }

    pub fn key_down(&mut self, text: &str, key: &str, shift: bool, control: bool) -> bool {
        let range = self.range();
        let cursor = char_boundary(text, self.cursor);
        let next = match key {
            "left" if !control => {
                if !shift && !range.is_empty() {
                    range.start
                } else {
                    text[..cursor]
                        .char_indices()
                        .next_back()
                        .map_or(0, |(index, _)| index)
                }
            }
            "right" if !control => {
                if !shift && !range.is_empty() {
                    range.end
                } else {
                    cursor + text[cursor..].chars().next().map_or(0, char::len_utf8)
                }
            }
            "home" if control => 0,
            "end" if control => text.len(),
            "home" => text[..cursor].rfind('\n').map_or(0, |index| index + 1),
            "end" => {
                let end = text[cursor..]
                    .find('\n')
                    .map_or(text.len(), |index| cursor + index);
                if end > cursor && text.as_bytes()[end - 1] == b'\r' {
                    end - 1
                } else {
                    end
                }
            }
            _ => return false,
        };
        self.cursor = char_boundary(text, next);
        if !shift {
            self.anchor = self.cursor;
        }
        self.dragging = false;
        true
    }
}

pub(super) fn row_selection(
    selection: &Range<usize>,
    content: &Range<usize>,
) -> Option<Range<usize>> {
    let start = selection.start.max(content.start);
    let end = selection.end.min(content.end);
    (start < end).then(|| start - content.start..end - content.start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_spans_preserve_mixed_original_newlines_and_trailing_bytes() {
        let text = "alpha\r\n\n中🙂\nlast\r";
        let rows = notice_rows(text);
        assert_eq!(
            rows.iter().map(|r| r.text.as_ref()).collect::<Vec<_>>(),
            ["alpha", "", "中🙂", "last\r"]
        );
        assert_eq!(
            rows.iter().map(|r| r.content.clone()).collect::<Vec<_>>(),
            [0..5, 7..7, 8..15, 16..21]
        );
        assert_eq!(
            rows.iter().map(|r| r.end).collect::<Vec<_>>(),
            [7, 8, 16, 21]
        );
        for row in rows {
            assert_eq!(&text[row.content], row.text.as_ref());
        }
    }

    #[test]
    fn empty_and_newline_only_documents_have_no_phantom_trailing_row() {
        assert!(notice_rows("").is_empty());
        for text in ["\n", "\r\n", "a\n", "a\r\n"] {
            let rows = notice_rows(text);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].end, text.len());
        }
    }

    #[test]
    fn cross_row_selection_copies_crlf_and_final_newline_exactly() {
        let text = "abc\r\ndef\r\n";
        let mut selection = NoticeSelection::default();
        selection.begin(text, 1, false);
        selection.drag(text, text.len());
        assert_eq!(selection.selected_text(text), Some("bc\r\ndef\r\n"));
    }

    #[test]
    fn reverse_drag_preserves_anchor_and_copy_order() {
        let text = "ab\ncd\nef";
        let mut selection = NoticeSelection::default();
        selection.begin(text, 7, false);
        selection.drag(text, 1);
        assert_eq!(selection.range(), 1..7);
        assert_eq!(selection.cursor(), 1);
        assert_eq!(selection.selected_text(text), Some("b\ncd\ne"));
        selection.drag(text, 8);
        assert_eq!(selection.range(), 7..8);
    }

    #[test]
    fn shift_click_extends_the_directional_anchor() {
        let text = "abcdefgh";
        let mut selection = NoticeSelection::default();
        selection.begin(text, 5, false);
        selection.drag(text, 2);
        selection.stop();
        selection.begin(text, 7, true);
        assert_eq!(selection.range(), 5..7);
        selection.begin(text, 1, true);
        assert_eq!(selection.range(), 1..5);
    }

    #[test]
    fn plain_click_collapses_a_previous_selection() {
        let mut selection = NoticeSelection::default();
        selection.select_all("abc");
        selection.begin("abc", 1, false);
        assert_eq!(selection.range(), 1..1);
        assert_eq!(selection.selected_text("abc"), None);
    }

    #[test]
    fn stopped_drag_cannot_change_the_selection() {
        let mut selection = NoticeSelection::default();
        selection.begin("abc", 1, false);
        assert!(selection.stop());
        assert!(!selection.stop());
        assert!(!selection.drag("abc", 3));
        assert_eq!(selection.range(), 1..1);
    }

    #[test]
    fn pointer_indices_clamp_to_unicode_scalar_boundaries() {
        let text = "a中🙂b";
        let mut selection = NoticeSelection::default();
        selection.begin(text, 3, false);
        selection.drag(text, 7);
        assert_eq!(selection.range(), 1..4);
        assert_eq!(selection.selected_text(text), Some("中"));
        selection.drag(text, usize::MAX);
        assert_eq!(selection.selected_text(text), Some("中🙂b"));
    }

    #[test]
    fn all_and_reset_handle_empty_text_and_clear_drag_state() {
        let mut selection = NoticeSelection::default();
        selection.begin("abc", 1, false);
        selection.select_all("abc");
        assert!(!selection.is_dragging());
        assert_eq!(selection.selected_text("abc"), Some("abc"));
        selection = NoticeSelection::default();
        assert_eq!(selection.range(), 0..0);
        selection.select_all("");
        assert_eq!(selection.selected_text(""), None);
    }

    #[test]
    fn visible_row_highlights_intersect_the_original_source_selection() {
        let rows = notice_rows("abc\r\n中文\nxyz");
        let selected = 1..14;
        assert_eq!(row_selection(&selected, &rows[0].content), Some(1..3));
        assert_eq!(row_selection(&selected, &rows[1].content), Some(0..6));
        assert_eq!(row_selection(&selected, &rows[2].content), Some(0..2));
        assert_eq!(row_selection(&(3..5), &rows[0].content), None);
        assert_eq!(row_selection(&(3..5), &rows[1].content), None);
    }

    #[test]
    fn shift_navigation_and_plain_arrows_preserve_unicode_and_direction() {
        let text = "a中🙂b";
        let mut selection = NoticeSelection::default();
        selection.begin(text, 4, false);
        assert!(selection.key_down(text, "right", true, false));
        assert_eq!(selection.selected_text(text), Some("🙂"));
        assert!(selection.key_down(text, "left", false, false));
        assert_eq!(selection.range(), 4..4);
        selection.key_down(text, "left", true, false);
        assert_eq!(selection.selected_text(text), Some("中"));
        selection.key_down(text, "right", false, false);
        assert_eq!(selection.range(), 4..4);
    }

    #[test]
    fn home_end_use_source_lines_and_control_uses_the_document() {
        let text = "abc\r\n中文\nxyz\n";
        let mut selection = NoticeSelection::default();
        selection.begin(text, 8, false);
        selection.key_down(text, "home", false, false);
        assert_eq!(selection.range(), 5..5);
        selection.key_down(text, "end", true, false);
        assert_eq!(selection.selected_text(text), Some("中文"));
        selection.begin(text, 1, false);
        selection.key_down(text, "end", true, false);
        assert_eq!(selection.selected_text(text), Some("bc"));
        selection.key_down(text, "home", false, true);
        selection.key_down(text, "end", true, true);
        assert_eq!(selection.selected_text(text), Some(text));
    }

    #[test]
    fn unsupported_editing_commands_leave_read_only_selection_unchanged() {
        let mut selection = NoticeSelection::default();
        selection.select_all("abc");
        for key in ["backspace", "delete", "v", "x", "a", "up", "down"] {
            assert!(!selection.key_down("abc", key, false, false));
            assert_eq!(selection.selected_text("abc"), Some("abc"));
        }
        assert!(!selection.key_down("abc", "left", false, true));
    }

    #[test]
    fn selection_storage_does_not_depend_on_visible_row_count() {
        let text = "large notice\r\n".repeat(100_000);
        let mut selection = NoticeSelection::default();
        selection.begin(&text, text.len(), false);
        selection.drag(&text, 1);
        assert_eq!(selection.range(), 1..text.len());
        assert_eq!(selection.selected_text(&text).unwrap(), &text[1..]);
        assert!(std::mem::size_of::<NoticeSelection>() <= 3 * std::mem::size_of::<usize>());
    }
}
