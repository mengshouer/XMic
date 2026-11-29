//! Numeric text and native input share the same painted layout.
use super::{Workspace, design::Palette, fixture_evidence, numeric_edit::NumericEdit};
use gpui::*;
use std::{cell::RefCell, collections::HashMap, rc::Rc};

pub(super) type NumericLayouts = Rc<RefCell<HashMap<String, NumericLayout>>>;

pub(super) struct NumericLayout {
    text: String,
    bounds: Bounds<Pixels>,
    carets: Vec<(usize, Pixels)>,
}
impl NumericLayout {
    pub(super) fn index_for_position(&self, text: &str, position: Point<Pixels>) -> Option<usize> {
        if text != self.text {
            return None;
        }
        if position.y < self.bounds.top() {
            return Some(0);
        }
        if position.y > self.bounds.bottom() {
            return Some(self.text.len());
        }
        let x = position.x - self.bounds.left();
        let first = *self.carets.first()?;
        if x <= first.1 {
            return Some(first.0);
        }
        Some(
            self.carets
                .windows(2)
                .find(|pair| x <= (pair[0].1 + pair[1].1) / 2.)
                .map_or_else(|| self.carets.last().unwrap().0, |pair| pair[0].0),
        )
    }

    pub(super) fn bounds_for_bytes(
        &self,
        text: &str,
        range: std::ops::Range<usize>,
    ) -> Option<Bounds<Pixels>> {
        if text != self.text {
            return None;
        }
        let start = self.x_for_byte(range.start);
        let end = self.x_for_byte(range.end);
        Some(Bounds::new(
            point(self.bounds.left() + start.min(end), self.bounds.top()),
            size((end - start).abs().max(px(1.)), self.bounds.size.height),
        ))
    }

    fn x_for_byte(&self, index: usize) -> Pixels {
        let index = floor_char_boundary(&self.text, index.min(self.text.len()));
        self.carets
            .iter()
            .find_map(|(byte, x)| (*byte == index).then_some(*x))
            .unwrap_or_else(|| self.carets.last().map_or(px(0.), |(_, x)| *x))
    }
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

pub(super) struct NumericText {
    text: fixture_evidence::Text,
    path: String,
    layouts: NumericLayouts,
    input: Option<(Entity<Workspace>, FocusHandle)>,
    marked: Option<std::ops::Range<usize>>,
    caret: Option<usize>,
    caret_color: Hsla,
}
impl NumericText {
    pub(super) fn new(
        path: String,
        text: String,
        edit: Option<&NumericEdit>,
        layouts: NumericLayouts,
        input: Option<(Entity<Workspace>, FocusHandle)>,
        p: Palette,
    ) -> Self {
        let display = edit.map(NumericEdit::display_text).unwrap_or(text);
        let selection = edit.map(NumericEdit::display_selection_range);
        let caret = edit.and_then(NumericEdit::display_caret);
        let marked = edit.and_then(NumericEdit::marked_display_range);
        let highlights = selection.filter(|range| !range.is_empty()).map(|range| {
            (
                range,
                HighlightStyle {
                    color: Some(rgb(p.accent_ink).into()),
                    background_color: Some(rgb(p.accent).into()),
                    ..Default::default()
                },
            )
        });
        Self {
            text: fixture_evidence::text(display).with_highlights(highlights),
            path,
            layouts,
            input,
            marked,
            caret,
            caret_color: rgb(p.text).into(),
        }
    }
}
impl IntoElement for NumericText {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}
impl Element for NumericText {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.text.source_location()
    }
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.text.request_layout(id, inspector, window, cx)
    }
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text.prepaint(id, inspector, bounds, state, window, cx)
    }
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.text
            .paint(id, inspector, bounds, state, prepaint, window, cx);
        let layout = self.text.layout();
        let text = layout.text();
        if let Some(line) = layout.line_layout_for_index(0) {
            self.layouts.borrow_mut().insert(
                self.path.clone(),
                NumericLayout {
                    carets: text
                        .char_indices()
                        .map(|(index, _)| index)
                        .chain(std::iter::once(text.len()))
                        .map(|index| (index, line.unwrapped_layout.x_for_index(index)))
                        .collect(),
                    text,
                    bounds: layout.bounds(),
                },
            );
        }
        if let Some((view, focus)) = &self.input {
            window.handle_input(focus, ElementInputHandler::new(bounds, view.clone()), cx);
        }
        if let Some(range) = &self.marked
            && let (Some(start), Some(end)) = (
                layout.position_for_index(range.start),
                layout.position_for_index(range.end),
            )
        {
            window.paint_quad(fill(
                Bounds::new(
                    point(start.x.min(end.x), layout.bounds().bottom() - px(1.)),
                    size((end.x - start.x).abs().max(px(1.)), px(1.)),
                ),
                self.caret_color,
            ));
        }
        if self
            .input
            .as_ref()
            .is_some_and(|(_, focus)| focus.is_focused(window))
            && let Some(caret) = self
                .caret
                .and_then(|index| layout.position_for_index(index))
        {
            window.paint_quad(fill(
                Bounds::new(caret + point(px(0.), px(1.)), size(px(1.), px(16.))),
                self.caret_color,
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NumericLayout;
    use gpui::{Bounds, point, px, size};

    fn layout() -> NumericLayout {
        NumericLayout {
            text: "-1.2".into(),
            bounds: Bounds::new(point(px(100.), px(20.)), size(px(27.), px(18.))),
            carets: [0., 6., 15., 18., 27.]
                .into_iter()
                .enumerate()
                .map(|(index, x)| (index, px(x)))
                .collect(),
        }
    }

    #[test]
    fn mouse_hit_testing_uses_uneven_painted_caret_positions() {
        let layout = layout();
        for (x, index) in [
            (90., 0),
            (103., 0),
            (103.1, 1),
            (110., 1),
            (111., 2),
            (116., 2),
            (117., 3),
            (122., 3),
            (123., 4),
            (200., 4),
        ] {
            assert_eq!(
                layout.index_for_position("-1.2", point(px(x), px(25.))),
                Some(index)
            );
        }
    }

    #[test]
    fn moved_layout_uses_its_current_window_origin() {
        let mut layout = layout();
        layout.bounds.origin = point(px(245.), px(60.));
        assert_eq!(
            layout.index_for_position("-1.2", point(px(260.), px(65.))),
            Some(2)
        );
        assert_eq!(
            layout.index_for_position("-1.2", point(px(100.), px(65.))),
            Some(0)
        );
        assert_eq!(
            layout.index_for_position("-1.2", point(px(260.), px(25.))),
            Some(0)
        );
    }

    #[test]
    fn layout_for_previous_text_cannot_position_current_edit() {
        let layout = layout();
        for y in [10., 25., 50.] {
            assert_eq!(
                layout.index_for_position("-9.2", point(px(115.), px(y))),
                None
            );
            assert_eq!(layout.index_for_position("", point(px(100.), px(y))), None);
        }
    }

    #[test]
    fn empty_numeric_text_has_one_caret_position() {
        let layout = NumericLayout {
            text: String::new(),
            bounds: Bounds::new(point(px(50.), px(20.)), size(px(0.), px(18.))),
            carets: vec![(0, px(0.))],
        };
        for x in [-100., 50., 1000.] {
            for y in [10., 25., 50.] {
                assert_eq!(layout.index_for_position("", point(px(x), px(y))), Some(0));
            }
        }
    }

    #[test]
    fn final_glyph_uses_its_midpoint_before_selecting_the_end() {
        let layout = NumericLayout {
            text: "12".into(),
            bounds: Bounds::new(point(px(0.), px(20.)), size(px(20.), px(18.))),
            carets: [0., 10., 20.]
                .into_iter()
                .enumerate()
                .map(|(index, x)| (index, px(x)))
                .collect(),
        };
        assert_eq!(
            layout.index_for_position("12", point(px(11.), px(25.))),
            Some(1)
        );
        assert_eq!(
            layout.index_for_position("12", point(px(15.), px(25.))),
            Some(1)
        );
        assert_eq!(
            layout.index_for_position("12", point(px(15.1), px(25.))),
            Some(2)
        );
    }

    #[test]
    fn vertical_outside_positions_clamp_before_horizontal_hit_testing() {
        let layout = layout();
        for x in [0., 115., 1000.] {
            assert_eq!(
                layout.index_for_position("-1.2", point(px(x), px(19.))),
                Some(0)
            );
            assert_eq!(
                layout.index_for_position("-1.2", point(px(x), px(39.))),
                Some(4)
            );
        }
    }

    #[test]
    fn top_and_bottom_edges_keep_the_horizontal_caret_position() {
        let layout = layout();
        for y in [20., 38.] {
            assert_eq!(
                layout.index_for_position("-1.2", point(px(115.), px(y))),
                Some(2)
            );
        }
    }

    #[test]
    fn unicode_layout_returns_utf8_scalar_boundaries_and_exact_caret_bounds() {
        let layout = NumericLayout {
            text: "1🙂漢2".into(),
            bounds: Bounds::new(point(px(100.), px(20.)), size(px(45.), px(18.))),
            carets: vec![
                (0, px(0.)),
                (1, px(8.)),
                (5, px(25.)),
                (8, px(37.)),
                (9, px(45.)),
            ],
        };
        for (x, expected) in [(100., 0), (109., 1), (125., 5), (138., 8), (150., 9)] {
            assert_eq!(
                layout.index_for_position("1🙂漢2", point(px(x), px(25.))),
                Some(expected)
            );
        }
        assert_eq!(
            layout.bounds_for_bytes("1🙂漢2", 5..5),
            Some(Bounds::new(point(px(125.), px(20.)), size(px(1.), px(18.))))
        );
        assert_eq!(
            layout.bounds_for_bytes("1🙂漢2", 1..5),
            Some(Bounds::new(
                point(px(108.), px(20.)),
                size(px(17.), px(18.))
            ))
        );
        assert_eq!(layout.bounds_for_bytes("changed", 0..0), None);
    }

    #[test]
    fn unicode_empty_and_moved_geometry_stays_in_logical_window_coordinates() {
        let mut layout = layout();
        layout.bounds.origin = point(px(300.), px(90.));
        assert_eq!(
            layout.bounds_for_bytes("-1.2", 1..3),
            Some(Bounds::new(
                point(px(306.), px(90.)),
                size(px(12.), px(18.))
            ))
        );
        let empty = NumericLayout {
            text: String::new(),
            bounds: Bounds::new(point(px(80.), px(70.)), size(px(0.), px(18.))),
            carets: vec![(0, px(0.))],
        };
        assert_eq!(
            empty.bounds_for_bytes("", 0..0),
            Some(Bounds::new(point(px(80.), px(70.)), size(px(1.), px(18.))))
        );
    }

    #[test]
    fn vertical_drag_and_release_keep_the_selected_endpoint() {
        let layout = layout();
        let mut edit = super::NumericEdit::new("gain".into(), "-1.2".into());
        edit.begin_selection(2, false);
        edit.drag_selection(
            layout
                .index_for_position(&edit.text, point(px(115.), px(39.)))
                .unwrap(),
        );
        assert_eq!(edit.selection_range(), 2..4);
        edit.drag_selection(
            layout
                .index_for_position(&edit.text, point(px(115.), px(19.)))
                .unwrap(),
        );
        edit.end_selection();
        assert_eq!(edit.selection_range(), 0..2);
        assert_eq!(edit.cursor, 0);
        edit.drag_selection(4);
        assert_eq!(edit.selection_range(), 0..2);
    }
}
