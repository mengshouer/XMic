//! Dimensions and colors from the 4053f5e desktop design.
use gpui::{BoxShadow, point, px, rgba};

pub const UI_FONT: &str = "Segoe UI Variable Text";
pub const MONO_FONT: &str = "JetBrains Mono";
const CJK_HEADING_FONT: &str = "Microsoft YaHei";

pub fn heading_font(text: &str) -> &'static str {
    // Chromium resolves these headings to YaHei. Keep mixed-script copy on the UI font.
    if !text.is_empty()
        && text
            .chars()
            .all(|ch| ('\u{3400}'..='\u{9fff}').contains(&ch))
    {
        CJK_HEADING_FONT
    } else {
        UI_FONT
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ShellLayout {
    pub sidebar_width: f32,
    pub compact: bool,
    pub short: bool,
    pub page_padding: f32,
    pub page_top: f32,
    pub page_bottom: f32,
    pub content_width: f32,
    pub section_gap: f32,
    pub section_padding: f32,
}
impl ShellLayout {
    pub fn new(width: f32, height: f32) -> Self {
        let compact = width <= 750.;
        let intermediate = width <= 920.;
        let sidebar_width = if compact {
            64.
        } else if intermediate {
            172.
        } else {
            212.
        };
        let page_padding = if intermediate { 14. } else { 20. };
        Self {
            sidebar_width,
            compact,
            short: height <= 640.,
            page_padding,
            page_top: if intermediate { 14. } else { 18. },
            page_bottom: if intermediate { 22. } else { 26. },
            // The historical scroller reserves a stable nine-pixel gutter.
            content_width: (width - sidebar_width - page_padding * 2. - 9.).clamp(0., 1180.),
            section_gap: if intermediate { 26. } else { 36. },
            section_padding: if intermediate { 22. } else { 30. },
        }
    }
    pub fn narrow_content(self) -> bool {
        self.content_width <= 580.
    }
    pub fn medium_content(self) -> bool {
        self.content_width <= 820.
    }
}

#[derive(Clone, Copy)]
pub enum NoticeTone {
    Danger,
    Warning,
    Success,
    Info,
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg: u32,
    pub sidebar: u32,
    pub surface: u32,
    pub raised: u32,
    pub strong: u32,
    pub line: u32,
    pub line_strong: u32,
    pub text: u32,
    pub secondary: u32,
    pub muted: u32,
    pub accent: u32,
    pub accent_strong: u32,
    pub accent_ink: u32,
    pub accent_border: u32,
    pub switch_on: u32,
    pub cyan: u32,
    pub amber: u32,
    pub danger: u32,
    pub danger_button_border: u32,
    pub danger_button_text: u32,
    pub danger_button_surface: u32,
    pub danger_button_hover_border: u32,
    pub danger_button_hover_text: u32,
    pub danger_button_hover_surface: u32,
    pub popover: u32,
    pub nav_active_bg: u32,
    pub nav_active_border: u32,
}
impl Palette {
    pub fn new(dark: bool) -> Self {
        if dark {
            Self {
                dark,
                bg: 0x0b0f17,
                sidebar: 0x0e141f,
                surface: 0x131b29,
                raised: 0x192335,
                strong: 0x202d42,
                line: 0x233046,
                line_strong: 0x314361,
                text: 0xf1f5f9,
                secondary: 0xcbd5e1,
                muted: 0x7e91ab,
                accent: 0x38bdf8,
                accent_strong: 0x0ea5e9,
                accent_ink: 0x06131f,
                accent_border: 0x1d6fa5,
                switch_on: 0x0c4a6e,
                cyan: 0x34d399,
                amber: 0xfbbf24,
                danger: 0xf87171,
                danger_button_border: 0x9f4d47,
                danger_button_text: 0xffe1de,
                danger_button_surface: 0x3a1c1a,
                danger_button_hover_border: 0xc96058,
                danger_button_hover_text: 0xffffff,
                danger_button_hover_surface: 0x47211e,
                popover: 0x202d42,
                nav_active_bg: 0x38bdf81f,
                nav_active_border: 0x38bdf847,
            }
        } else {
            Self {
                dark,
                bg: 0xf1f5f9,
                sidebar: 0xe2e8f0,
                surface: 0xffffff,
                raised: 0xf8fafc,
                strong: 0xe2e8f0,
                line: 0xcbd5e1,
                line_strong: 0x94a3b8,
                text: 0x0f172a,
                secondary: 0x334155,
                muted: 0x64748b,
                accent: 0x0284c7,
                accent_strong: 0x0369a1,
                accent_ink: 0xffffff,
                accent_border: 0x38bdf8,
                switch_on: 0x0284c7,
                cyan: 0x059669,
                amber: 0xd97706,
                danger: 0xdc2626,
                danger_button_border: 0xf87171,
                danger_button_text: 0x991b1b,
                danger_button_surface: 0xfee2e2,
                danger_button_hover_border: 0xef4444,
                danger_button_hover_text: 0x7f1d1d,
                danger_button_hover_surface: 0xfecaca,
                popover: 0xffffff,
                nav_active_bg: 0x0284c71f,
                nav_active_border: 0x0284c759,
            }
        }
    }
    pub fn notice_colors(self, tone: NoticeTone) -> (u32, u32, u32, u32) {
        match (self.dark, tone) {
            (true, NoticeTone::Danger) => (0x2d161b, 0x763934, 0xffc8c3, 0xe8aaa5),
            (false, NoticeTone::Danger) => (0xfef2f2, 0xfca5a5, 0x991b1b, 0xb91c1c),
            (true, NoticeTone::Warning) => (0x2b2114, 0x705829, 0xf4d59a, 0xd2ba91),
            (false, NoticeTone::Warning) => (0xfffbeb, 0xfcd34d, 0x92400e, 0xb45309),
            (true, NoticeTone::Success) => (0x101d1b, 0x264440, 0xb9ebe7, 0x83b9b5),
            (false, NoticeTone::Success) => (0xecfdf5, 0x6ee7b7, 0x065f46, 0x047857),
            (true, NoticeTone::Info) => (0x122321, 0x315a57, 0xb9ebe7, 0x91c6c2),
            (false, NoticeTone::Info) => (0xf0f9ff, 0x7dd3fc, 0x075985, 0x0369a1),
        }
    }
    pub fn surface_shadow(self) -> BoxShadow {
        BoxShadow {
            color: rgba(if self.dark { 0x00000038 } else { 0x0f172a0f }).into(),
            offset: point(px(0.), px(if self.dark { 6. } else { 4. })),
            blur_radius: px(if self.dark { 20. } else { 14. }),
            spread_radius: px(0.),
        }
    }
    pub fn popover_shadow(self) -> BoxShadow {
        BoxShadow {
            color: rgba(if self.dark { 0x0000006b } else { 0x0f172a24 }).into(),
            offset: point(px(0.), px(if self.dark { 10. } else { 8. })),
            blur_radius: px(24.),
            spread_radius: px(0.),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heading_font_preserves_latin_and_mixed_script_titles() {
        assert_eq!(heading_font("实时声音监控"), "Microsoft YaHei");
        assert_eq!(heading_font("Live audio monitor"), UI_FONT);
        assert_eq!(heading_font("关于 XMic"), UI_FONT);
        assert_eq!(heading_font(""), UI_FONT);
    }

    #[test]
    fn shell_matches_inclusive_legacy_window_edges() {
        for (width, expected) in [
            (720., 64.),
            (749., 64.),
            (750., 64.),
            (751., 172.),
            (919., 172.),
            (920., 172.),
            (921., 212.),
            (1280., 212.),
        ] {
            assert_eq!(
                ShellLayout::new(width, 650.).sidebar_width,
                expected,
                "width {width}"
            );
        }
        assert!(ShellLayout::new(800., 639.).short);
        assert!(ShellLayout::new(800., 640.).short);
        assert!(!ShellLayout::new(800., 641.).short);
    }
    #[test]
    fn content_thresholds_include_padding_and_stable_scroll_gutter() {
        assert_eq!(ShellLayout::new(800., 600.).content_width, 591.);
        assert_eq!(ShellLayout::new(720., 520.).content_width, 619.);
        assert_eq!(ShellLayout::new(1280., 800.).content_width, 1019.);
        assert!(ShellLayout::new(789., 650.).narrow_content());
        assert!(!ShellLayout::new(790., 650.).narrow_content());
        assert!(ShellLayout::new(1081., 650.).medium_content());
        assert!(!ShellLayout::new(1082., 650.).medium_content());
    }
}
