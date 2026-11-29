use gpui::{Bounds, Pixels, Size, point, px, size};

pub(super) const ROW_HEIGHT: Pixels = px(26.);

pub(super) fn bounds(
    trigger: Bounds<Pixels>,
    viewport: Size<Pixels>,
    option_count: usize,
    prefer_above: bool,
) -> Option<Bounds<Pixels>> {
    let margin = px(8.);
    let gap = px(4.);
    let right = viewport.width - margin;
    let bottom = viewport.height - margin;
    let width = trigger.size.width.min(right - margin);
    if option_count == 0 || width <= px(2.) || bottom <= margin {
        return None;
    }

    let above_bottom = (trigger.top() - gap).clamp(margin, bottom);
    let below_top = (trigger.bottom() + gap).clamp(margin, bottom);
    let above_space = above_bottom - margin;
    let below_space = bottom - below_top;
    let desired_height = (ROW_HEIGHT * option_count + px(2.)).min(px(260.));
    let above = if prefer_above {
        above_space >= desired_height || above_space >= below_space
    } else {
        below_space < desired_height && above_space > below_space
    };
    let (top, height) = if above {
        let height = desired_height.min(above_space);
        (above_bottom - height, height)
    } else {
        (below_top, desired_height.min(below_space))
    };
    let left = trigger.left().clamp(margin, right - width);
    (height > px(2.)).then_some(Bounds::new(point(left, top), size(width, height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[test]
    fn capture_endpoint_aligns_to_its_trigger_above_with_reference_row_height() {
        assert_eq!(
            bounds(
                rect(202., 450., 257., 36.),
                size(px(800.), px(600.)),
                2,
                true
            ),
            Some(rect(202., 392., 257., 54.)),
        );
    }

    #[test]
    fn select_popup_flips_if_only_the_other_side_fits() {
        let viewport = size(px(720.), px(520.));
        assert_eq!(
            bounds(rect(100., 16., 250., 36.), viewport, 2, true),
            Some(rect(100., 56., 250., 54.)),
        );
        assert_eq!(
            bounds(rect(100., 450., 250., 36.), viewport, 2, false),
            Some(rect(100., 392., 250., 54.)),
        );
    }

    #[test]
    fn select_popup_long_list_uses_available_space_and_leaves_viewport_margins() {
        let viewport = size(px(300.), px(240.));
        assert_eq!(
            bounds(rect(20., 108., 320., 36.), viewport, 17, false),
            Some(rect(8., 8., 284., 96.)),
        );
        assert_eq!(bounds(rect(100., 92., 190., 36.), viewport, 0, false), None,);
    }
}
