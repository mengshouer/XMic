//! Visible notice rows retain the same layout used for painting and pointer hits.
use super::{
    Workspace,
    design::Palette,
    fixture_evidence,
    notice_selection::{NoticeRow, char_boundary, row_selection},
};
use gpui::*;
use std::{cell::RefCell, ops::Range, rc::Rc};

pub(super) type NoticeLayouts = Rc<RefCell<NoticeLayoutCache>>;

fn terminal_hit(
    hit: usize,
    end: usize,
    glyph: Option<(usize, Pixels)>,
    width: Pixels,
    x: Pixels,
) -> usize {
    if hit == end
        && let Some((index, origin)) = glyph
        && x >= origin
        && x <= (origin + width) / 2.
    {
        index
    } else {
        hit
    }
}

fn closest_wrapped_index(
    line: &WrappedLineLayout,
    position: Point<Pixels>,
    height: Pixels,
) -> usize {
    let hit = line
        .closest_index_for_position(position, height)
        .unwrap_or_else(|index| index);
    let segment = (position.y / height) as usize;
    if segment != line.wrap_boundaries.len() {
        return hit;
    }
    let origin = line.wrap_boundaries.last().map_or(px(0.), |boundary| {
        line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix]
            .position
            .x
    });
    let glyph = line
        .runs()
        .iter()
        .rev()
        .find_map(|run| run.glyphs.last())
        .map(|glyph| (glyph.index, glyph.position.x));
    terminal_hit(
        hit,
        line.len(),
        glyph,
        line.unwrapped_layout.width,
        position.x + origin,
    )
}

fn caret_scroll(viewport: Bounds<Pixels>, caret: Point<Pixels>, height: Pixels) -> Pixels {
    if caret.y < viewport.top() {
        caret.y - viewport.top()
    } else if caret.y + height > viewport.bottom() {
        caret.y + height - viewport.bottom()
    } else {
        px(0.)
    }
}

struct PaintedRow {
    index: usize,
    row: NoticeRow,
    layout: TextLayout,
    bounds: Bounds<Pixels>,
}

#[derive(Default)]
pub(super) struct NoticeLayoutCache {
    generation: u64,
    viewport: Option<Bounds<Pixels>>,
    scroll: Option<ListOffset>,
    rows: Vec<PaintedRow>,
}

impl NoticeLayoutCache {
    pub fn invalidate(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.viewport = None;
        self.scroll = None;
        self.rows.clear();
        self.generation
    }

    fn begin_paint(&mut self, generation: u64) {
        if self.generation == generation {
            self.viewport = None;
            self.scroll = None;
            self.rows.clear();
        }
    }

    fn matches_scroll(&self, scroll: &ListOffset) -> bool {
        self.scroll.is_some_and(|cached| {
            cached.item_ix == scroll.item_ix && cached.offset_in_item == scroll.offset_in_item
        })
    }

    fn current(&self, generation: u64, scroll: &ListOffset) -> bool {
        self.generation == generation && self.matches_scroll(scroll)
    }

    fn closest_row(&self, position: Point<Pixels>) -> Option<&PaintedRow> {
        self.rows.iter().min_by(|a, b| {
            let distance = |bounds: Bounds<Pixels>| {
                (bounds.top() - position.y).max(px(0.)) + (position.y - bounds.bottom()).max(px(0.))
            };
            distance(a.bounds)
                .partial_cmp(&distance(b.bounds))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    }

    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        scroll: &ListOffset,
    ) -> Option<usize> {
        if !self.matches_scroll(scroll) {
            return None;
        }
        let viewport = self.viewport?;
        let position = point(
            position.x,
            position.y.clamp(
                viewport.top(),
                (viewport.bottom() - px(0.5)).max(viewport.top()),
            ),
        );
        let painted = self.closest_row(position)?;
        if position.y >= painted.bounds.bottom() {
            return Some(painted.row.end);
        }
        let local = if position.y < painted.bounds.top() {
            0
        } else if let Some(line) = painted.layout.line_layout_for_index(0) {
            closest_wrapped_index(
                &line,
                position - painted.layout.bounds().origin,
                painted.layout.line_height(),
            )
        } else {
            0
        };
        Some(painted.row.content.start + char_boundary(&painted.row.text, local))
    }

    pub fn edge_scroll(
        &self,
        position: Point<Pixels>,
        scroll: &ListOffset,
        row_count: usize,
    ) -> Pixels {
        if !self.matches_scroll(scroll) {
            return px(0.);
        }
        let Some(viewport) = self.viewport else {
            return px(0.);
        };
        let first = self.rows.iter().min_by_key(|row| row.index);
        let last = self.rows.iter().max_by_key(|row| row.index);
        if position.y < viewport.top()
            && first.is_some_and(|row| row.index > 0 || row.bounds.top() < viewport.top())
        {
            -px(17.)
        } else if position.y >= viewport.bottom()
            && last.is_some_and(|row| {
                row.index + 1 < row_count || row.bounds.bottom() > viewport.bottom()
            })
        {
            px(17.)
        } else {
            px(0.)
        }
    }

    pub fn prepare_reveal(&self, list: &ListState, row: usize) -> bool {
        if self.matches_scroll(&list.logical_scroll_top())
            && self.rows.iter().any(|painted| painted.index == row)
        {
            false
        } else {
            list.scroll_to(ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
            true
        }
    }

    fn reveal_scroll(&self, index: usize, scroll: &ListOffset) -> Option<Pixels> {
        if !self.matches_scroll(scroll) {
            return None;
        }
        let viewport = self.viewport?;
        let painted = self
            .rows
            .iter()
            .rev()
            .find(|painted| index >= painted.row.content.start && index <= painted.row.end)?;
        let local = (index - painted.row.content.start).min(painted.row.text.len());
        let caret = painted
            .layout
            .position_for_index(local)
            .unwrap_or(painted.bounds.origin);
        Some(caret_scroll(viewport, caret, painted.layout.line_height()))
    }

    pub fn page_height(&self) -> Pixels {
        self.viewport
            .map_or(px(120.), |bounds| bounds.size.height.max(px(17.)))
    }
}

pub(super) struct NoticeText {
    text: fixture_evidence::Text,
    row: NoticeRow,
    index: usize,
    generation: u64,
    layouts: NoticeLayouts,
    list: ListState,
    newline_selected: bool,
    selection_color: Hsla,
}

impl NoticeText {
    pub fn new(
        index: usize,
        row: NoticeRow,
        selection: Range<usize>,
        layouts: NoticeLayouts,
        list: ListState,
        generation: u64,
        p: Palette,
    ) -> Self {
        let highlights = row_selection(&selection, &row.content).map(|range| {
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
            text: fixture_evidence::text(row.text.clone()).with_highlights(highlights),
            newline_selected: row.end > row.content.end
                && selection.start <= row.content.end
                && selection.end > row.content.end,
            row,
            index,
            generation,
            layouts,
            list,
            selection_color: rgb(p.accent).into(),
        }
    }
}

impl IntoElement for NoticeText {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for NoticeText {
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
        let bounds = Bounds::new(
            layout.bounds().origin,
            size(
                layout.bounds().size.width.max(px(1.)),
                layout.bounds().size.height.max(px(17.)),
            ),
        );
        if self.newline_selected {
            let origin = layout
                .position_for_index(self.row.text.len())
                .unwrap_or(bounds.origin);
            window.paint_quad(fill(
                Bounds::new(origin, size(px(2.), px(17.))),
                self.selection_color,
            ));
        }
        let viewport = window.content_mask().bounds;
        let visible = bounds.intersect(&viewport);
        if visible.size.height > px(0.) && visible.size.width > px(0.) {
            let mut cache = self.layouts.borrow_mut();
            if cache.generation == self.generation {
                cache.viewport = Some(viewport);
                cache.scroll = Some(self.list.logical_scroll_top());
                cache.rows.push(PaintedRow {
                    index: self.index,
                    row: self.row.clone(),
                    layout: layout.clone(),
                    bounds,
                });
            }
        }
    }
}

/// The callback observes this frame's freshly painted rows, including wheel scrolling.
pub(super) struct NoticeBody {
    pub list: List,
    pub layouts: NoticeLayouts,
    pub state: ListState,
    pub generation: u64,
    pub view: WeakEntity<Workspace>,
    pub dragging: bool,
    pub cursor: usize,
    pub row_count: usize,
    pub reveal: Option<usize>,
}

impl IntoElement for NoticeBody {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for NoticeBody {
    type RequestLayoutState = <List as Element>::RequestLayoutState;
    type PrepaintState = <List as Element>::PrepaintState;
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.list.request_layout(id, inspector, window, cx)
    }
    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.list.prepaint(id, inspector, bounds, state, window, cx)
    }
    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.layouts.borrow_mut().begin_paint(self.generation);
        self.list
            .paint(id, inspector, bounds, state, prepaint, window, cx);
        if !self.dragging && self.reveal.is_none() {
            return;
        }
        let scroll = self.state.logical_scroll_top();
        let cache = self.layouts.borrow();
        let position = window.mouse_position();
        let index = self
            .dragging
            .then(|| cache.index_for_position(position, &scroll))
            .flatten();
        let delta = if self.dragging {
            cache.edge_scroll(position, &scroll, self.row_count)
        } else {
            px(0.)
        };
        if self.reveal.is_some()
            || index.is_some_and(|index| index != self.cursor)
            || delta != px(0.)
        {
            let view = self.view.clone();
            let generation = self.generation;
            window.on_next_frame(move |window, cx| {
                if let Some(view) = view.upgrade() {
                    view.update(cx, |s, cx| {
                        if !s.notice_can_select(window) {
                            return;
                        }
                        let scroll = s.notice_list.logical_scroll_top();
                        if !s.notice_layouts.borrow().current(generation, &scroll) {
                            return;
                        }
                        if let Some(index) = s.notice_reveal.take() {
                            let delta = s.notice_layouts.borrow().reveal_scroll(index, &scroll);
                            if let Some(delta) = delta
                                && delta != px(0.)
                            {
                                s.notice_list.scroll_by(delta);
                                s.notice_layouts.borrow_mut().invalidate();
                                cx.notify();
                            }
                            return;
                        }
                        if !s.notice_selection.is_dragging() {
                            return;
                        }
                        let position = window.mouse_position();
                        let changed = s.drag_notice_selection(position, window);
                        let delta = s.notice_layouts.borrow().edge_scroll(
                            position,
                            &scroll,
                            s.notice_rows.len(),
                        );
                        if delta != px(0.) {
                            s.notice_list.scroll_by(delta);
                            s.notice_layouts.borrow_mut().invalidate();
                        }
                        if changed || delta != px(0.) {
                            cx.notify();
                        }
                    });
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::notice_selection::notice_rows;
    use super::{NoticeLayoutCache, PaintedRow, caret_scroll, terminal_hit};
    use gpui::{Bounds, ListAlignment, ListOffset, ListState, TextLayout, point, px, size};

    fn cache() -> NoticeLayoutCache {
        let rows = notice_rows("abc\n\ndef\nghi\n");
        NoticeLayoutCache {
            generation: 4,
            viewport: Some(Bounds::new(
                point(px(10.), px(20.)),
                size(px(150.), px(50.)),
            )),
            scroll: Some(ListOffset::default()),
            rows: rows
                .into_iter()
                .enumerate()
                .map(|(index, row)| PaintedRow {
                    index,
                    row,
                    layout: TextLayout::default(),
                    bounds: Bounds::new(
                        point(px(24.), px(17. + index as f32 * 17.)),
                        size(px(70.), px(17.)),
                    ),
                })
                .collect(),
        }
    }

    #[test]
    fn keyboard_jump_reaches_an_unmeasured_destination_without_prefix_heights() {
        let list = ListState::new(100_000, ListAlignment::Top, px(170.));
        let cache = NoticeLayoutCache::default();
        assert!(cache.prepare_reveal(&list, 99_999));
        assert_eq!(list.logical_scroll_top().item_ix, 99_999);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(0.));
        assert!(cache.prepare_reveal(&list, 0));
        assert_eq!(list.logical_scroll_top().item_ix, 0);
    }

    #[test]
    fn keyboard_navigation_in_a_visible_row_preserves_its_pixel_offset() {
        let list = ListState::new(100, ListAlignment::Top, px(170.));
        let mut cache = cache();
        let scroll = ListOffset {
            item_ix: 1,
            offset_in_item: px(9.),
        };
        list.scroll_to(scroll);
        cache.scroll = Some(scroll);
        assert!(!cache.prepare_reveal(&list, 2));
        assert_eq!(list.logical_scroll_top().item_ix, 1);
        assert_eq!(list.logical_scroll_top().offset_in_item, px(9.));
    }

    #[test]
    fn wrapped_keyboard_caret_reveal_scrolls_to_the_actual_visual_line() {
        let viewport = Bounds::new(point(px(10.), px(20.)), size(px(150.), px(100.)));
        assert_eq!(
            caret_scroll(viewport, point(px(24.), px(420.)), px(17.)),
            px(317.)
        );
        assert_eq!(
            caret_scroll(viewport, point(px(24.), px(-31.)), px(17.)),
            -px(51.)
        );
        assert_eq!(
            caret_scroll(viewport, point(px(24.), px(103.)), px(17.)),
            px(0.)
        );
    }

    #[test]
    fn terminal_ascii_glyph_uses_both_halves_and_the_real_terminal_width() {
        assert_eq!(
            terminal_hit(11, 11, Some((10, px(90.))), px(102.), px(91.)),
            10
        );
        assert_eq!(
            terminal_hit(11, 11, Some((10, px(90.))), px(102.), px(96.)),
            10
        );
        assert_eq!(
            terminal_hit(11, 11, Some((10, px(90.))), px(102.), px(96.1)),
            11
        );
        assert_eq!(
            terminal_hit(11, 11, Some((10, px(90.))), px(102.), px(150.)),
            11
        );
    }

    #[test]
    fn terminal_multibyte_glyph_returns_its_source_start_or_source_end() {
        let text = "a中🙂";
        for (x, expected) in [(20., 4), (23., 4), (23.1, 8), (30., 8)] {
            let index = terminal_hit(text.len(), text.len(), Some((4, px(17.))), px(29.), px(x));
            assert_eq!(index, expected);
            assert!(text.is_char_boundary(index));
        }
    }

    #[test]
    fn terminal_wrapped_segment_preserves_the_retained_unwrapped_origin() {
        let origin = px(60.);
        assert_eq!(
            terminal_hit(11, 11, Some((10, px(90.))), px(102.), origin + px(31.)),
            10
        );
        assert_eq!(
            terminal_hit(11, 11, Some((10, px(90.))), px(102.), origin + px(40.)),
            11
        );
        assert_eq!(
            terminal_hit(5, 11, Some((10, px(90.))), px(102.), px(91.)),
            5
        );
        assert_eq!(terminal_hit(0, 0, None, px(0.), px(0.)), 0);
    }

    #[test]
    fn repeated_paints_replace_the_visible_cache_instead_of_accumulating_rows() {
        let mut cache = cache();
        cache.begin_paint(3);
        assert_eq!(cache.rows.len(), 4);
        cache.begin_paint(4);
        assert!(cache.rows.is_empty());
        assert!(cache.viewport.is_none());
        assert!(cache.scroll.is_none());
    }

    #[test]
    fn cache_invalidates_both_old_layouts_and_pending_frame_callbacks() {
        let mut cache = cache();
        assert!(cache.current(4, &ListOffset::default()));
        assert_eq!(cache.invalidate(), 5);
        assert!(cache.rows.is_empty());
        assert!(cache.viewport.is_none());
        assert!(!cache.current(4, &ListOffset::default()));
        assert_eq!(
            cache.index_for_position(point(px(30.), px(30.)), &ListOffset::default()),
            None
        );
    }

    #[test]
    fn changed_scroll_rejects_previous_geometry_before_a_new_paint() {
        let cache = cache();
        let scroll = ListOffset {
            item_ix: 1,
            offset_in_item: px(0.),
        };
        assert!(!cache.current(4, &scroll));
        assert_eq!(
            cache.index_for_position(point(px(30.), px(30.)), &scroll),
            None
        );
        assert_eq!(
            cache.edge_scroll(point(px(30.), px(100.)), &scroll, 100),
            px(0.)
        );
    }

    #[test]
    fn pixel_scrolling_within_one_row_also_rejects_stale_geometry() {
        let cache = cache();
        let scroll = ListOffset {
            item_ix: 0,
            offset_in_item: px(1.),
        };
        assert!(!cache.current(4, &scroll));
        assert_eq!(
            cache.index_for_position(point(px(30.), px(30.)), &scroll),
            None
        );
    }

    #[test]
    fn pointer_below_last_visible_row_includes_its_original_line_ending() {
        let mut cache = cache();
        cache.rows.truncate(1);
        assert_eq!(
            cache.index_for_position(point(px(30.), px(60.)), &ListOffset::default()),
            Some(4)
        );
        assert_eq!(cache.rows[0].row.content.end, 3);
    }

    #[test]
    fn cross_row_pointer_choice_includes_blank_rows_and_vertical_bounds() {
        let cache = cache();
        for (y, expected) in [(0., 0), (25., 0), (42., 1), (59., 2), (75., 3), (500., 3)] {
            assert_eq!(
                cache.closest_row(point(px(30.), px(y))).unwrap().index,
                expected
            );
        }
    }

    #[test]
    fn edge_scroll_is_bounded_and_stops_at_document_edges() {
        let mut cache = cache();
        let scroll = ListOffset::default();
        assert_eq!(
            cache.edge_scroll(point(px(30.), px(10.)), &scroll, 100),
            -px(17.)
        );
        assert_eq!(
            cache.edge_scroll(point(px(30.), px(500.)), &scroll, 100),
            px(17.)
        );
        assert_eq!(
            cache.edge_scroll(point(px(30.), px(50.)), &scroll, 100),
            px(0.)
        );
        cache.rows[0].bounds.origin.y = px(20.);
        assert_eq!(
            cache.edge_scroll(point(px(30.), px(10.)), &scroll, 4),
            px(0.)
        );
        cache.rows.last_mut().unwrap().bounds.origin.y = px(50.);
        assert_eq!(
            cache.edge_scroll(point(px(30.), px(500.)), &scroll, 4),
            px(0.)
        );
    }
}
