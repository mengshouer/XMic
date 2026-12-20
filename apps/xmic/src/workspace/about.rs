//! About composition and states from the immutable 4053f5e AboutView and CSS.
use super::*;
use xmic_app_runtime::debug_trace::DebugTrace;

const NOTICES: [(&str, &str); 5] = [
    ("XMic MIT", "xmic"),
    ("Third-party", "thirdParty"),
    ("Cargo", "cargo"),
    ("Lucide", "lucide"),
    ("WebRTC", "webrtc"),
];

fn renderer_identity() -> String {
    format!("GPUI {}", env!("XMIC_GPUI_VERSION"))
}

fn notice_text(id: &str) -> Option<&'static str> {
    match id {
        "XMic MIT" => Some(include_str!("../../../../LICENSE")),
        "Cargo" => Some(include_str!(concat!(env!("OUT_DIR"), "/cargo-notices.txt"))),
        "Lucide" => Some(include_str!(
            "../../../../third-party/licenses/lucide-ISC.txt"
        )),
        "WebRTC" => Some(include_str!(
            "../../../../artifacts/webrtc/win-x64/WEBRTC_THIRD_PARTY_NOTICES.txt"
        )),
        "Third-party" => Some(include_str!("../../../../THIRD_PARTY_NOTICES.md")),
        _ => None,
    }
}

struct DiagnosticItem {
    label: &'static str,
    value: String,
    detail: Option<String>,
    danger: bool,
}

fn validation_state(diagnostics: &Value) -> (&'static str, Option<&str>) {
    let error = diagnostics["dspValidationError"]
        .as_str()
        .filter(|text| !text.is_empty())
        .or_else(|| {
            diagnostics["dspSelectionGuardError"]
                .as_str()
                .filter(|text| !text.is_empty())
        });
    let actual = diagnostics["actualDspAbi"].as_u64();
    let expected = diagnostics["expectedDspAbi"].as_u64();
    if error.is_some() || actual.is_some() && actual != expected {
        ("about.validationFailed", error)
    } else if actual.is_none() {
        ("about.validationPending", None)
    } else {
        ("about.validationValid", None)
    }
}

fn stream_format(
    rate: Option<u32>,
    channels: Option<u16>,
    extra: Option<String>,
    fallback: String,
) -> String {
    let Some(rate) = rate else {
        return fallback;
    };
    let base = format!(
        "{rate} Hz · {}ch",
        channels
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into())
    );
    extra
        .map(|extra| format!("{base} · {extra}"))
        .unwrap_or(base)
}

fn number(value: Option<f32>, digits: usize) -> String {
    value
        .filter(|n| n.is_finite())
        .map(|n| format!("{n:.digits$}"))
        .unwrap_or_else(|| "--".into())
}

fn drift(value: Option<f32>) -> String {
    value
        .filter(|n| n.is_finite())
        .map(|n| format!("{n:+.1} ppm"))
        .unwrap_or_else(|| "--".into())
}

fn format_normalized_time_error_ms(value: Option<f32>) -> String {
    value
        .filter(|n| n.is_finite())
        .map(|n| format!("{n:+.1} ms"))
        .unwrap_or_else(|| "--".into())
}

fn event_summary(kind: &str, delta: u64) -> String {
    let name = match kind {
        "delayReset" => "hostDelayReset",
        "discontinuity" => "deviceDiscontinuity",
        other => other,
    };
    format!("{name} +{delta}")
}

fn timeline_preview(trace: &DebugTrace) -> String {
    let mut lines = Vec::new();
    if !trace.events.is_empty() {
        lines.push("Events:".into());
        for event in trace
            .events
            .iter()
            .skip(trace.events.len().saturating_sub(12))
        {
            lines.push(format!(
                "  [+{}s] {}",
                event.elapsed_sec,
                event_summary(event.kind, event.delta)
            ));
        }
        lines.push(String::new());
    }
    lines.push("t     | state/out              | R / In / AEC / Out dBFS     | H/Skew/AEC ms | ERL / ERLE / Res  | VAD / Gate".into());
    for sample in trace
        .samples
        .iter()
        .skip(trace.samples.len().saturating_sub(30))
    {
        let enum_name = |value: Value| value.as_str().unwrap_or("--").to_owned();
        let reason = sample
            .reason
            .map(|reason| format!("({})", enum_name(json!(reason))))
            .unwrap_or_default();
        let state = format!(
            "{}/{}{reason}",
            enum_name(json!(sample.state)),
            enum_name(json!(sample.output))
        );
        let m = &sample.metrics;
        let fmt = |value: Option<f32>, digits| format!("{:>5}", number(value, digits));
        let levels = [
            m.render_peak_dbfs,
            m.input_peak_dbfs,
            m.aec_output_peak_dbfs,
            m.output_peak_dbfs,
        ]
        .map(|v| fmt(v, 1))
        .join("/");
        let delays = format!(
            "{}/{}/{}",
            fmt(m.host_delay_ms.map(|v| v as f32), 0),
            fmt(m.host_delay_raw_skew_ms, 1),
            fmt(m.aec_estimated_delay_ms.map(|v| v as f32), 0)
        );
        let echo = format!(
            "{}/{}/{}",
            fmt(m.aec_echo_return_loss_db, 1),
            fmt(m.aec_echo_return_loss_enhancement_db, 1),
            fmt(m.aec_residual_echo_likelihood, 2)
        );
        let gate = m
            .vad_gate_open
            .map(|open| if open { "open" } else { "shut" })
            .unwrap_or("-");
        lines.push(format!(
            "+{:>3}s | {state:<22} | {levels} | {delays} | {echo} | {} {gate}",
            sample.elapsed_sec,
            fmt(m.vad_probability, 2)
        ));
    }
    lines.join("\n")
}

impl Workspace {
    fn about_mode(&self) -> String {
        self.snapshot
            .as_ref()
            .filter(|_| self.about_visited)
            .and_then(|snapshot| snapshot.diagnostics["mode"].as_str())
            .map(|mode| self.tr(&format!("about.modes.{mode}")))
            .unwrap_or_else(|| "--".into())
    }

    pub(super) fn about_line_count(
        &self,
        text: &str,
        width: f32,
        size: f32,
        mono: bool,
        cx: &Context<Self>,
    ) -> usize {
        text.split('\n')
            .map(|line| {
                let fragments = [LineFragment::text(line)];
                1 + cx
                    .text_system()
                    .line_wrapper(font(if mono { MONO_FONT } else { UI_FONT }), px(size))
                    .wrap_line(&fragments, px(width.max(1.)))
                    .count()
            })
            .sum()
    }

    fn about_path(&self, text: String, width: f32, cx: &Context<Self>) -> String {
        let mut wrapped = String::new();
        let mut used = 0.;
        for ch in text.chars() {
            let advance = self.text_width(&ch.to_string(), 12., 400., true, cx);
            if used > 0. && used + advance > width.max(1.) {
                wrapped.push('\n');
                used = 0.;
            }
            wrapped.push(ch);
            used += advance;
        }
        wrapped
    }

    fn about_subtitle(&self, text: &str, width: f32, cx: &Context<Self>) -> String {
        // CSS allows breaks after hyphens and ignores a trailing space when fitting a line.
        let tokens = if text
            .chars()
            .any(|ch| ('\u{2e80}'..='\u{ffef}').contains(&ch))
        {
            text.chars().map(|ch| ch.to_string()).collect::<Vec<_>>()
        } else {
            text.split_inclusive([' ', '-'])
                .flat_map(|token| {
                    if self.text_width(token.trim_end(), 12., 400., false, cx) > width.max(1.) {
                        token.chars().map(|ch| ch.to_string()).collect::<Vec<_>>()
                    } else {
                        vec![token.to_owned()]
                    }
                })
                .collect::<Vec<_>>()
        };
        let mut lines = Vec::new();
        let mut line = String::new();
        for token in tokens {
            let candidate = format!("{line}{token}");
            if !line.is_empty()
                && self.text_width(candidate.trim_end(), 12., 400., false, cx) > width.max(1.)
            {
                lines.push(line.trim_end().to_owned());
                line.clear();
            }
            line.push_str(&token);
        }
        if !line.is_empty() {
            lines.push(line.trim_end().to_owned());
        }
        lines.join("\n")
    }

    fn about_heading_height(
        &self,
        width: f32,
        subtitle: &str,
        trailing_width: f32,
        cx: &Context<Self>,
    ) -> f32 {
        let text_width = (width - 74. - trailing_width).max(1.);
        (38. + 16.
            * self
                .about_subtitle(&self.tr(subtitle), text_width, cx)
                .lines()
                .count() as f32)
            .max(46.)
    }

    fn about_diagnostic_items(&self, width: f32, cx: &Context<Self>) -> Vec<DiagnosticItem> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        let d = &snapshot.diagnostics;
        let value = |key: &str| {
            d[key].as_str().map(str::to_owned).unwrap_or_else(|| {
                if d[key].is_null() {
                    self.tr("about.unavailable")
                } else {
                    d[key].to_string()
                }
            })
        };
        let columns = if self.layout.narrow_content() { 1. } else { 2. };
        let value_width = (width - 30. - (columns - 1.)) / columns - 20.;
        let path = |key: &str| self.about_path(value(key), value_width, cx);
        let (validation_key, detail) = validation_state(d);
        [
            (
                "about.mode",
                self.tr(&format!("about.modes.{}", value("mode"))),
            ),
            ("about.dataDirectory", path("dataDirectory")),
            ("about.runtimeDirectory", path("runtimeDirectory")),
            ("about.renderer", renderer_identity()),
            (
                "about.dspSource",
                self.tr(&format!("about.sources.{}", value("dspSource"))),
            ),
            ("about.dspLibrary", path("dspLibraryPath")),
            ("about.expectedAbi", value("expectedDspAbi")),
            ("about.actualAbi", value("actualDspAbi")),
            ("about.validation", self.tr(validation_key)),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (label, value))| DiagnosticItem {
            label,
            value,
            detail: if index == 8 {
                detail.map(str::to_owned)
            } else {
                None
            },
            danger: index == 8 && validation_key == "about.validationFailed",
        })
        .collect()
    }

    fn about_legal_action_lines(
        &self,
        reference_key: &str,
        width: f32,
        cx: &Context<Self>,
    ) -> Vec<String> {
        // Native legal viewers occupy the original responsive quick-action slots.
        // The source buttons use weight 650, including when measuring wrapped labels.
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in self.tr(reference_key).split_whitespace() {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if !line.is_empty()
                && self.text_width(&candidate, 12., 650., false, cx) > (width - 72.).max(1.)
            {
                lines.push(line);
                line = word.to_owned();
            } else {
                line = candidate;
            }
        }
        lines.push(line);
        lines
    }

    fn about_legal_action_height(
        &self,
        reference_key: &str,
        width: f32,
        cx: &Context<Self>,
    ) -> f32 {
        (12. + 16.
            * self
                .about_legal_action_lines(reference_key, width, cx)
                .len() as f32)
            .max(32.)
    }

    fn about_legal_actions_height(&self, width: f32, cx: &Context<Self>) -> f32 {
        [
            "about.openProject",
            "about.openMplLicense",
            "about.openMplSource",
        ]
        .into_iter()
        .map(|key| self.about_legal_action_height(key, width, cx))
        .sum::<f32>()
            + 2. * 7.
    }

    fn about_summary_height(&self, left: f32, right: f32, cx: &Context<Self>) -> f32 {
        let mode = self.about_mode();
        let badge_width = self.text_width(&mode, 11., 650., true, cx) + 18.;
        let version = format!(
            "{}: v{}",
            self.tr("about.version"),
            env!("CARGO_PKG_VERSION")
        );
        let product_height = (23.
            + 15.
                * self.about_line_count(&version, left - 86. - badge_width, 11., true, cx) as f32)
            .max(36.);
        let custom_height = if self
            .snapshot
            .as_ref()
            .is_some_and(|s| self.about_visited && s.diagnostics["dspCustom"] == true)
        {
            13. + 20.
                + 16.
                + 2.
                + 16.
                    * self.about_line_count(
                        &self.tr("about.customDspBody"),
                        left - 75.,
                        11.,
                        false,
                        cx,
                    ) as f32
        } else {
            0.
        };
        let overview = 2.
            + self.about_heading_height(left, "about.overviewSubtitle", 0., cx)
            + 28.
            + product_height
            + custom_height
            + 13.
            + self.about_legal_actions_height(left, cx);
        let copied = self
            .copied
            .as_ref()
            .is_some_and(|(target, time)| target == "copy" && time.elapsed().as_secs_f32() < 1.8);
        let copy_width = self.about_copy_width(
            if copied {
                "about.copied"
            } else {
                "about.copyDiagnostics"
            },
            true,
            cx,
        );
        let mut body = 128_f32;
        if self
            .snapshot
            .as_ref()
            .is_some_and(|s| self.about_visited && s.diagnostics.is_object())
        {
            let cell_width = (right - 31.) / 2. - 20.;
            let items = self.about_diagnostic_items(right, cx);
            body = 28.
                + [vec![0, 1], vec![2, 3], vec![4, 5], vec![6, 7], vec![8]]
                    .iter()
                    .map(|indices| {
                        let row = indices.iter().map(|index| &items[*index]);
                        row.map(|item| {
                            16. + 15.
                                * self.about_line_count(
                                    &self.tr(item.label),
                                    cell_width,
                                    11.,
                                    false,
                                    cx,
                                ) as f32
                                + 2.
                                + 17.
                                    * self.about_line_count(&item.value, cell_width, 12., true, cx)
                                        as f32
                                + item
                                    .detail
                                    .as_ref()
                                    .map(|detail| {
                                        2. + 16.
                                            * self.about_line_count(
                                                detail, cell_width, 11., false, cx,
                                            ) as f32
                                    })
                                    .unwrap_or(0.)
                        })
                        .fold(0_f32, f32::max)
                    })
                    .sum::<f32>()
                + 4.;
        }
        overview
            .max(
                2. + self.about_heading_height(right, "about.diagnosticsSubtitle", copy_width, cx)
                    + body,
            )
            .ceil()
    }

    fn about_button(
        &self,
        id: &str,
        key: &str,
        action: Action,
        icon: Option<&str>,
        p: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let copied = matches!(action, Action::Copy)
            && self.copied.as_ref().is_some_and(|(target, time)| {
                target == "copy" && time.elapsed().as_secs_f32() < 1.8
            });
        let label = self.tr(if copied { "about.copied" } else { key });
        let disabled = self.action_disabled(&action);
        let danger = id == "about-retry";
        let foreground = if danger { p.danger_button_text } else { p.text };
        let icon_size = if icon == Some("external-link") {
            14.
        } else {
            13.
        };
        let button_width = self.text_width(&label, 12., 650., false, cx)
            + 22.
            + if icon.is_some() { icon_size + 6. } else { 0. };
        let reference_key = match id {
            "project" => Some("about.openProject"),
            "about-mit-license" => Some("about.openMplLicense"),
            "about-cargo-notices" => Some("about.openMplSource"),
            _ => None,
        };
        let overview_width = if self.layout.narrow_content() {
            self.layout.content_width
        } else {
            ((self.layout.content_width - 14.) * 0.4).max(220.)
        };
        let height = reference_key
            .map(|key| self.about_legal_action_height(key, overview_width, cx))
            .unwrap_or(32.);
        let wrapped_slot = reference_key.filter(|_| height > 32.).map(|key| {
            let max_label_width = self
                .about_legal_action_lines(key, overview_width, cx)
                .iter()
                .map(|line| self.text_width(line, 12., 650., false, cx))
                .fold(0_f32, f32::max);
            ((overview_width - 72.).max(1.), max_label_width)
        });
        let mut button = self
            .control(id.to_owned(), action, p, cx)
            .when(reference_key.is_none(), |button| button.w(px(button_width)))
            .min_h(px(height))
            .flex_none()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(7.))
            .border_1()
            .border_color(rgb(if danger {
                p.danger_button_border
            } else {
                p.line_strong
            }))
            .bg(rgb(if danger {
                p.danger_button_surface
            } else {
                p.raised
            }))
            .text_color(rgb(foreground))
            .text_size(px(12.))
            .line_height(px(16.))
            .font_weight(FontWeight(650.))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .when(!disabled, |button| {
                button.hover(|style| {
                    style
                        .border_color(rgb(if danger {
                            p.danger_button_hover_border
                        } else {
                            p.accent_border
                        }))
                        .bg(rgb(if danger {
                            p.danger_button_hover_surface
                        } else {
                            p.strong
                        }))
                        .text_color(rgb(if danger {
                            p.danger_button_hover_text
                        } else {
                            p.text
                        }))
                })
            });
        if let Some(icon) = icon {
            button =
                button.child(self.icon(if copied { "check" } else { icon }, icon_size, foreground));
        }
        // A wrapped legacy action reserves the full anonymous flex-text slot;
        // constrain the truthful native label inside it and center both lines.
        let label = if let Some((slot_width, max_label_width)) = wrapped_slot {
            div()
                .w(px(slot_width))
                .flex_none()
                .flex()
                .justify_center()
                .child(
                    div()
                        .max_w(px(max_label_width))
                        .text_center()
                        .child(fixture_evidence::text(label)),
                )
        } else {
            div()
                .when(reference_key.is_none(), |label| label.whitespace_nowrap())
                .child(fixture_evidence::text(label))
        };
        button.child(label).into_any_element()
    }

    fn about_badge(&self, text: String, recording: bool, p: Palette) -> Div {
        div()
            .flex_none()
            .px(px(8.))
            .py(px(3.))
            .rounded_full()
            .border_1()
            .border_color(rgb(if recording { p.danger } else { p.line_strong }))
            .bg(rgb(p.bg))
            .font_family(MONO_FONT)
            .text_size(px(11.))
            .line_height(px(15.))
            .font_weight(FontWeight(650.))
            .text_color(rgb(if recording { p.danger } else { p.accent }))
            .whitespace_nowrap()
            .child(fixture_evidence::text(text))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The source heading has a measured trailing action column"
    )]
    fn about_heading(
        &self,
        width: f32,
        icon: &str,
        title: &str,
        subtitle: &str,
        trailing: Option<(f32, AnyElement)>,
        p: Palette,
        cx: &Context<Self>,
    ) -> Div {
        // The source grid retains its empty third column and both nine-pixel gaps.
        let text_width =
            (width - 74. - trailing.as_ref().map(|(width, _)| *width).unwrap_or(0.)).max(1.);
        let height = self.about_heading_height(
            width,
            subtitle,
            trailing.as_ref().map(|(width, _)| *width).unwrap_or(0.),
            cx,
        );
        let title = self.tr(title);
        let style = TextStyle {
            font_family: UI_FONT.into(),
            font_size: px(14.).into(),
            font_weight: FontWeight(670.),
            ..Default::default()
        };
        let mut runs = vec![style.to_run(title.len())];
        let clipped = cx
            .text_system()
            .line_wrapper(style.font(), px(14.))
            .truncate_line(title.into(), px(text_width), "…", &mut runs);
        div()
            .flex_none()
            .min_h(px(height))
            .px(px(14.))
            .py(px(9.))
            .border_b_1()
            .border_color(rgb(p.line))
            .flex()
            .items_center()
            .gap(px(9.))
            .child(
                div()
                    .size(px(26.))
                    .flex_none()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgb(p.line_strong))
                    .bg(rgb(p.bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(self.icon(icon, 14., p.accent)),
            )
            .child(
                div()
                    .w(px(text_width))
                    .flex_none()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_size(px(14.))
                            .line_height(px(18.))
                            .font_weight(FontWeight(670.))
                            .child(fixture_evidence::text(clipped)),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(rgb(p.muted))
                            .whitespace_nowrap()
                            .child(fixture_evidence::text(self.about_subtitle(
                                &self.tr(subtitle),
                                text_width,
                                cx,
                            ))),
                    ),
            )
            .children(trailing.map(|(_, element)| element))
    }

    fn about_panel(&self, width: f32, heading: Div, body: AnyElement, p: Palette) -> Div {
        div()
            .w(px(width))
            .min_w_0()
            .flex_none()
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(p.line))
            .bg(rgb(p.surface))
            .shadow(vec![p.surface_shadow()])
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(heading)
            .child(body)
    }

    fn about_diagnostic(
        &self,
        label: &str,
        value: String,
        detail: Option<String>,
        danger: bool,
        p: Palette,
    ) -> Div {
        div()
            .min_w_0()
            .px(px(10.))
            .py(px(8.))
            .bg(rgb(p.surface))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(rgb(p.muted))
                    .child(fixture_evidence::text(self.tr(label))),
            )
            .child(
                div()
                    .min_w_0()
                    .font_family(MONO_FONT)
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(rgb(if danger { p.danger } else { p.secondary }))
                    .child(fixture_evidence::text(value)),
            )
            .children(detail.map(|text| {
                div()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(rgb(p.danger))
                    .child(fixture_evidence::text(text))
            }))
    }

    fn about_warning(&self, title: Option<String>, body: String, healthy: bool, p: Palette) -> Div {
        let finding = title.is_none();
        let (surface, border, text, _) = p.notice_colors(NoticeTone::Warning);
        div()
            .px(px(10.))
            .py(px(9.))
            .rounded(px(7.))
            .border_1()
            .border_color(rgb(if healthy { p.line_strong } else { border }))
            .bg(rgb(if healthy { p.bg } else { surface }))
            .text_color(rgb(if healthy { p.accent } else { text }))
            .flex()
            .items_start()
            .gap(px(8.))
            .child(self.icon(
                if title.is_some() {
                    "shield-alert"
                } else {
                    "info"
                },
                if title.is_some() { 17. } else { 15. },
                if healthy { p.accent } else { text },
            ))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(title.map(|title| {
                        div()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .font_weight(FontWeight(700.))
                            .child(fixture_evidence::text(title))
                    }))
                    .child(
                        div()
                            .text_size(px(if finding { 12. } else { 11. }))
                            .line_height(px(if finding { 17. } else { 16. }))
                            .child(body),
                    ),
            )
    }

    fn about_copy_width(&self, key: &str, icon: bool, cx: &Context<Self>) -> f32 {
        self.text_width(&self.tr(key), 12., 650., false, cx) + 22. + if icon { 19. } else { 0. }
    }

    fn about_diagnostics(&self, width: f32, p: Palette, cx: &Context<Self>) -> Div {
        let copied = self
            .copied
            .as_ref()
            .is_some_and(|(target, time)| target == "copy" && time.elapsed().as_secs_f32() < 1.8);
        let copy_width = self.about_copy_width(
            if copied {
                "about.copied"
            } else {
                "about.copyDiagnostics"
            },
            true,
            cx,
        );
        let heading = self.about_heading(
            width,
            "folder-cog",
            "about.diagnosticsTitle",
            "about.diagnosticsSubtitle",
            Some((
                copy_width,
                self.about_button(
                    "about-copy",
                    "about.copyDiagnostics",
                    Action::Copy,
                    Some("copy"),
                    p,
                    cx,
                ),
            )),
            p,
            cx,
        );
        let mut body = div().min_h(px(128.)).p(px(14.));
        if self.about_visited
            && let Some(snapshot) = &self.snapshot
        {
            let d = &snapshot.diagnostics;
            if d.is_null() {
                body = body.child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(rgb(p.muted))
                        .child(fixture_evidence::text(self.tr("about.diagnosticsLoading"))),
                );
            } else if !d.is_object() {
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .text_color(rgb(p.danger))
                        .child(fixture_evidence::text(self.tr("about.diagnosticsFailed")))
                        .child(self.about_button(
                            "about-retry",
                            "about.retry",
                            Action::Refresh,
                            Some("refresh-cw"),
                            p,
                            cx,
                        )),
                );
            } else {
                let left_edges = std::rc::Rc::new(std::cell::RefCell::new([px(0.); 4]));
                body = body.child(
                    div()
                        .grid()
                        .grid_cols(if self.layout.narrow_content() { 1 } else { 2 })
                        .gap(px(1.))
                        .bg(rgb(p.line))
                        .children(
                            self.about_diagnostic_items(width, cx)
                                .into_iter()
                                .enumerate()
                                .map(|(index, item)| {
                                    let renderer = item.label == "about.renderer";
                                    let cell = self.about_diagnostic(
                                        item.label,
                                        item.value,
                                        item.detail,
                                        item.danger,
                                        p,
                                    );
                                    let cell = if renderer {
                                        fixture_evidence::anchor("about-renderer", cell)
                                    } else {
                                        cell
                                    };
                                    if self.layout.narrow_content() {
                                        cell
                                    } else {
                                        let cell = cell
                                            .col_start((index % 2 + 1) as i16)
                                            .row_start((index / 2 + 1) as i16)
                                            .when(index == 8, |cell| cell.col_span(2));
                                        if index == 8 {
                                            return cell;
                                        }
                                        let measured_edges = left_edges.clone();
                                        let painted_edges = left_edges.clone();
                                        cell.relative().child(
                                            canvas(
                                                move |bounds, _, _| {
                                                    if index % 2 == 0 {
                                                        measured_edges.borrow_mut()[index / 2] =
                                                            bounds.right();
                                                    }
                                                },
                                                move |bounds, _, window, _| {
                                                    if index % 2 == 1 {
                                                        // Rounded grid tracks can expose two pixels
                                                        // of background. Keep one divider pixel and
                                                        // extend only this row's surface over the rest.
                                                        let left = painted_edges.borrow()
                                                            [index / 2]
                                                            + px(1.);
                                                        let extra = bounds.origin.x - left;
                                                        if extra > px(0.) {
                                                            window.paint_quad(fill(
                                                                Bounds::new(
                                                                    point(left, bounds.origin.y),
                                                                    size(extra, bounds.size.height),
                                                                ),
                                                                rgb(p.surface),
                                                            ));
                                                        }
                                                    }
                                                },
                                            )
                                            .absolute()
                                            .inset_0(),
                                        )
                                    }
                                }),
                        ),
                );
            }
        }
        fixture_evidence::anchor(
            "about-diagnostics",
            self.about_panel(width, heading, body.into_any_element(), p),
        )
    }

    fn about_overview(&self, width: f32, p: Palette, cx: &Context<Self>) -> Div {
        let mode = self.about_mode();
        let heading = self.about_heading(
            width,
            "info",
            "about.overviewTitle",
            "about.overviewSubtitle",
            None,
            p,
            cx,
        );
        let mut body = div().p(px(14.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(
                    div()
                        .size(px(36.))
                        .flex_none()
                        .rounded(px(9.))
                        .border_1()
                        .border_color(rgb(p.accent))
                        .bg(rgb(p.accent))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(self.icon("info", 18., p.accent_ink)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(
                            div()
                                .text_size(px(18.))
                                .line_height(px(22.))
                                .font_weight(FontWeight(700.))
                                .child(fixture_evidence::text("XMic")),
                        )
                        .child(
                            div()
                                .font_family(MONO_FONT)
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .text_color(rgb(p.muted))
                                .child(fixture_evidence::text(format!(
                                    "{}: v{}",
                                    self.tr("about.version"),
                                    env!("CARGO_PKG_VERSION")
                                ))),
                        ),
                )
                .child(self.about_badge(mode, false, p)),
        );
        if self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| self.about_visited && snapshot.diagnostics["dspCustom"] == true)
        {
            body = body.child(div().mt(px(13.)).child(self.about_warning(
                Some(self.tr("about.customDspTitle")),
                self.tr("about.customDspBody"),
                false,
                p,
            )));
        }
        body = body.child(
            div()
                .mt(px(13.))
                .min_h(px(self.about_legal_actions_height(width, cx)))
                .flex()
                .flex_col()
                .gap(px(7.))
                .child(self.about_button(
                    "project",
                    "about.openProject",
                    Action::AboutLink("https://github.com/mengshouer/XMic"),
                    Some("external-link"),
                    p,
                    cx,
                ))
                .child(self.about_button(
                    "about-mit-license",
                    "about.openMitLicense",
                    Action::Notice("XMic MIT".into()),
                    Some("external-link"),
                    p,
                    cx,
                ))
                .child(self.about_button(
                    "about-cargo-notices",
                    "about.openCargoNotices",
                    Action::Notice("Cargo".into()),
                    Some("external-link"),
                    p,
                    cx,
                )),
        );
        fixture_evidence::anchor(
            "about-overview",
            self.about_panel(width, heading, body.into_any_element(), p),
        )
    }

    fn about_debug(&self, p: Palette, cx: &Context<Self>) -> Div {
        let width = self.layout.content_width;
        let copied = self
            .copied
            .as_ref()
            .is_some_and(|(target, time)| target == "copy" && time.elapsed().as_secs_f32() < 1.8);
        let badge = if self.trace.enabled {
            format!(
                "{} · {}s",
                self.tr("about.debug.recordingBadge"),
                self.trace.samples.len()
            )
        } else {
            self.tr("about.debug.idleBadge")
        };
        let toggle_key = if self.trace.enabled {
            "about.debug.disable"
        } else {
            "about.debug.enable"
        };
        let report_key = if copied {
            "about.copied"
        } else {
            "about.debug.copyReport"
        };
        let badge_width = self.text_width(&badge, 11., 650., true, cx) + 18.;
        let mut actions_width = badge_width
            + self.about_copy_width(toggle_key, false, cx)
            + self.about_copy_width(report_key, true, cx)
            + 12.;
        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                self.about_badge(badge, self.trace.enabled, p)
                    .w(px(badge_width)),
            )
            .child(self.about_button("debug", toggle_key, Action::Debug, None, p, cx));
        if !self.trace.samples.is_empty() {
            actions_width += self.about_copy_width("about.debug.clear", true, cx) + 6.;
            actions = actions.child(self.about_button(
                "clear",
                "about.debug.clear",
                Action::ClearDebug,
                Some("trash-2"),
                p,
                cx,
            ));
        }
        actions = actions.child(self.about_button(
            "debug-copy",
            "about.debug.copyReport",
            Action::Copy,
            Some("copy"),
            p,
            cx,
        ));
        // The source auto column can consume the space beside a zero-width copy column.
        let actions_width = actions_width.min((width - 74.).max(1.));
        actions = actions.w(px(actions_width)).flex_none();
        let heading = self.about_heading(
            width,
            "activity",
            "about.debug.title",
            "about.debug.subtitle",
            Some((actions_width, actions.into_any_element())),
            p,
            cx,
        );
        let mut body = div().p(px(14.));
        if let Some(snapshot) = &self.snapshot {
            let m = &snapshot.engine.metrics;
            let db = |n: Option<f32>| {
                if n.is_some_and(f32::is_finite) {
                    format!("{} dBFS", number(n, 1))
                } else {
                    "--".into()
                }
            };
            let fields = [
                ("about.debug.renderPeak", db(m.render_peak_dbfs)),
                ("about.debug.inputPeak", db(m.input_peak_dbfs)),
                ("about.debug.aecPeak", db(m.aec_output_peak_dbfs)),
                ("about.debug.outputPeak", db(m.output_peak_dbfs)),
                (
                    "about.debug.renderStream",
                    stream_format(
                        m.render_sample_rate_hz,
                        m.render_channels,
                        m.render_keepalive_active.map(|on| {
                            self.tr(if on {
                                "about.debug.keepaliveOn"
                            } else {
                                "about.debug.keepaliveOff"
                            })
                        }),
                        self.tr("about.unavailable"),
                    ),
                ),
                (
                    "about.debug.captureStream",
                    stream_format(
                        m.capture_sample_rate_hz,
                        m.capture_channels,
                        None,
                        self.tr("about.unavailable"),
                    ),
                ),
                (
                    "about.debug.clockDrift",
                    format!(
                        "{} / {}",
                        drift(m.render_drift_ppm),
                        drift(m.capture_drift_ppm)
                    ),
                ),
                (
                    "about.debug.normalizedTimeError",
                    format!(
                        "{} / {}",
                        format_normalized_time_error_ms(m.render_normalized_time_error_ms),
                        format_normalized_time_error_ms(m.capture_normalized_time_error_ms)
                    ),
                ),
                (
                    "about.debug.queueAndTimeouts",
                    format!(
                        "Q {}/{} · T {}/{}",
                        m.render_queue_blocks,
                        m.capture_queue_blocks,
                        m.render_wait_timeouts,
                        m.capture_wait_timeouts
                    ),
                ),
            ];
            // The final odd item spans the last row when the grid has two columns.
            let columns = if self.layout.narrow_content() { 1 } else { 2 };
            let field_count = fields.len();
            body = body.child(
                div()
                    .grid()
                    .grid_cols(columns)
                    .gap(px(1.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgb(p.line))
                    .bg(rgb(p.line))
                    .overflow_hidden()
                    .children(
                        fields
                            .into_iter()
                            .enumerate()
                            .map(|(index, (label, value))| {
                                let cell = self.about_diagnostic(label, value, None, false, p);
                                if index + 1 == field_count && index % usize::from(columns) == 0 {
                                    cell.col_span(columns)
                                } else {
                                    cell
                                }
                            }),
                    ),
            );
        }
        if self.trace.samples.len() >= 3 {
            body = body.child(div().mt(px(10.)).flex().flex_col().gap(px(6.)).children(
                self.trace.findings().into_iter().map(|finding| {
                    self.about_warning(
                        None,
                        self.tr(&format!("about.debug.findings.{finding}")),
                        finding == "healthy",
                        p,
                    )
                }),
            ));
        }
        if self.trace.samples.is_empty() {
            body = body.child(
                div()
                    .mt(px(10.))
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(rgb(p.muted))
                    .child(fixture_evidence::text(self.tr("about.debug.emptyHint"))),
            );
        } else {
            let text = timeline_preview(&self.trace);
            let rows = text
                .lines()
                .map(|line| SharedString::from(line.to_owned()))
                .collect::<Vec<_>>();
            body = body.child(
                div()
                    .id("about-debug-log")
                    .mt(px(10.))
                    .max_h(px(220.))
                    .px(px(12.))
                    .py(px(10.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgb(p.line))
                    .bg(rgb(p.bg))
                    .overflow_scroll()
                    .font_family(MONO_FONT)
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(rgb(p.secondary))
                    .flex()
                    .flex_col()
                    .children(rows.into_iter().map(|line| {
                        div()
                            .flex_none()
                            .h(px(16.))
                            .whitespace_nowrap()
                            .child(fixture_evidence::text(line))
                    })),
            );
        }
        fixture_evidence::anchor(
            "about-debug",
            self.about_panel(width, heading, body.into_any_element(), p),
        )
    }

    pub(super) fn notice_title(&self, id: &str) -> String {
        NOTICES
            .iter()
            .find(|(notice, _)| *notice == id)
            .map(|(_, key)| self.tr(&format!("about.notices.{key}.title")))
            .unwrap_or_else(|| id.to_owned())
    }

    pub(super) fn load_notice(&mut self, id: String) {
        let text = notice_text(&id);
        self.notice_error = text.is_none();
        let text = text.unwrap_or_default();
        self.notice_rows = Arc::new(notice_rows(text));
        self.notice_selection = NoticeSelection::default();
        self.notice_reveal = None;
        self.notice_layouts.borrow_mut().invalidate();
        self.notice_list.reset(self.notice_rows.len());
        self.notice_return_focus = self
            .focuses
            .borrow()
            .get(&SharedString::from(format!("license-{id}")))
            .cloned();
        self.popup = None;
        self.help = None;
        self.notice = Some((id, text.into()));
        self.notice_needs_focus = true;
    }

    pub(super) fn about(&self, p: Palette, cx: &Context<Self>) -> AnyElement {
        let width = self.layout.content_width;
        let left = if self.layout.narrow_content() {
            width
        } else {
            ((width - 14.) * 0.4).max(220.)
        };
        let right = if self.layout.narrow_content() {
            width
        } else {
            width - left - 14.
        };
        let heading = self.about_heading(
            width,
            "book-open-text",
            "about.noticesTitle",
            "about.noticesSubtitle",
            None,
            p,
            cx,
        );
        let list = div()
            .grid()
            .grid_cols(if self.layout.narrow_content() { 1 } else { 2 })
            .gap(px(1.))
            .bg(rgb(p.line))
            .children(NOTICES.into_iter().map(|(id, key)| {
                let title = self.tr(&format!("about.notices.{key}.title"));
                let description = self.tr(&format!("about.notices.{key}.description"));
                self.control(format!("license-{id}"), Action::Notice(id.into()), p, cx)
                    .min_w_0()
                    .min_h(px(56.))
                    .px(px(12.))
                    .py(px(9.))
                    .bg(rgb(p.surface))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .hover(|style| style.bg(rgb(p.raised)))
                    .child(div().w(px(18.)).flex_none().child(self.icon(
                        "file-text",
                        15.,
                        p.accent,
                    )))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(13.))
                                    .line_height(px(17.))
                                    .font_weight(FontWeight(650.))
                                    .child(fixture_evidence::text(title)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(16.))
                                    .text_color(rgb(p.muted))
                                    .child(fixture_evidence::text(description)),
                            ),
                    )
                    .child(div().w(px(14.)).flex_none().child(self.icon(
                        "external-link",
                        13.,
                        p.muted,
                    )))
            }));
        let summary_height = self.about_summary_height(left, right, cx);
        div()
            .w_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(self.about_updates(p, cx))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .when(self.layout.narrow_content(), |grid| grid.flex_col())
                    .gap(px(14.))
                    .child(
                        self.about_overview(left, p, cx)
                            .when(!self.layout.narrow_content(), |panel| {
                                panel.h(px(summary_height))
                            }),
                    )
                    .child(
                        self.about_diagnostics(right, p, cx)
                            .when(!self.layout.narrow_content(), |panel| {
                                panel.h(px(summary_height))
                            }),
                    ),
            )
            .child(self.about_debug(p, cx))
            .child(fixture_evidence::anchor(
                "about-notices",
                self.about_panel(width, heading, list.into_any_element(), p),
            ))
            .children(self.about_action_error.clone().map(|error| {
                div()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(rgb(p.danger))
                    .child(fixture_evidence::text(format!(
                        "{}: {error}",
                        self.tr("about.actionFailed")
                    )))
            }))
            .into_any_element()
    }

    pub(super) fn about_fixture_scenario(&mut self) {
        let scenario = std::env::var("XMIC_UI_FIXTURE_SCENARIO").unwrap_or_default();
        match scenario.as_str() {
            "about-debug" | "about-stopped" | "about-events" => {
                self.trace.enabled = true;
                let mut engine = self
                    .snapshot
                    .as_ref()
                    .expect("fixture snapshot")
                    .engine
                    .clone();
                for second in 0..5 {
                    if scenario == "about-events" {
                        engine.metrics.host_delay_reset_events = u64::from(second >= 2);
                        engine.metrics.device_discontinuities = if second >= 3 { 2 } else { 0 };
                        engine.metrics.device_restarts = u64::from(second >= 4);
                    }
                    self.trace.observe(&engine, second);
                }
                self.trace.enabled = scenario != "about-stopped";
                self.fixture_trace_frozen = true;
            }
            "about-copied" => self.copied = Some(("copy".into(), Instant::now())),
            "about-license" => self.load_notice("XMic MIT".into()),
            "about-license-error" => {
                self.load_notice("Cargo".into());
                self.notice_error = true;
                self.notice_rows = Arc::new(Vec::new());
                self.notice_selection = NoticeSelection::default();
                self.notice_reveal = None;
                self.notice_layouts.borrow_mut().invalidate();
                self.notice_list.reset(0);
            }
            "about-link-error" => self.about_action_error = Some("Synthetic link failure".into()),
            "about-loading" => self.snapshot.as_mut().unwrap().diagnostics = Value::Null,
            "about-diagnostics-error" => {
                self.snapshot.as_mut().unwrap().diagnostics = json!("Synthetic diagnostics failure")
            }
            "about-validation-failed" => {
                let d = &mut self.snapshot.as_mut().unwrap().diagnostics;
                d["actualDspAbi"] = json!(1);
                d["dspValidationError"] = json!("Synthetic ABI mismatch");
                d["dspCustom"] = json!(true);
                d["dspSource"] = json!("commandLine");
            }
            "about-pending" => {
                self.snapshot.as_mut().unwrap().diagnostics["actualDspAbi"] = Value::Null
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        NOTICES, drift, notice_text, number, renderer_identity, stream_format, timeline_preview,
        validation_state,
    };
    use serde_json::json;
    use xmic_app_runtime::debug_trace::DebugTrace;
    use xmic_engine_protocol::{EngineState, EngineStatus};

    #[test]
    fn renderer_identity_uses_the_pinned_product_dependency() {
        let version = env!("XMIC_GPUI_VERSION");
        assert_eq!(renderer_identity(), format!("GPUI {version}"));
        assert!(
            include_str!("../../Cargo.toml")
                .contains(&format!("gpui = {{ version = \"={version}\""))
        );
        let lock_lines = include_str!("../../../../Cargo.lock")
            .lines()
            .collect::<Vec<_>>();
        assert!(lock_lines.windows(2).any(|package| {
            package[0] == "name = \"gpui\"" && package[1] == format!("version = \"{version}\"")
        }));
    }

    #[test]
    fn native_legal_viewers_load_the_actual_applicable_resources() {
        assert_eq!(
            notice_text("XMic MIT"),
            Some(include_str!("../../../../LICENSE"))
        );
        let cargo = notice_text("Cargo").expect("embedded Cargo notices");
        assert!(cargo.starts_with("XMic Rust dependency notices"));
        assert!(cargo.contains(&format!("Package: gpui {}", env!("XMIC_GPUI_VERSION"))));
        assert_eq!(
            notice_text("Lucide"),
            Some(include_str!(
                "../../../../third-party/licenses/lucide-ISC.txt"
            ))
        );
        assert!(notice_text("Lucide").unwrap().contains("ISC License"));
        assert_eq!(NOTICES[3], ("Lucide", "lucide"));
        assert_eq!(NOTICES[4], ("WebRTC", "webrtc"));
        assert_eq!(notice_text("mpl"), None);
        assert_eq!(notice_text("mplSources"), None);
        assert_eq!(notice_text("npm"), None);
    }

    #[test]
    fn validation_preserves_pending_mismatch_and_selection_guard_states() {
        assert_eq!(
            validation_state(&json!({"expectedDspAbi":2,"actualDspAbi":null})).0,
            "about.validationPending"
        );
        assert_eq!(
            validation_state(&json!({"expectedDspAbi":2,"actualDspAbi":2})).0,
            "about.validationValid"
        );
        assert_eq!(
            validation_state(&json!({"expectedDspAbi":2,"actualDspAbi":1})).0,
            "about.validationFailed"
        );
        let guarded = json!({"expectedDspAbi":2,"actualDspAbi":2,"dspSelectionGuardError":"Selected library changed"});
        assert_eq!(
            validation_state(&guarded),
            ("about.validationFailed", Some("Selected library changed"))
        );
    }

    #[test]
    fn missing_levels_and_streams_remain_unknown() {
        assert_eq!(number(None, 1), "--");
        assert_eq!(number(Some(f32::NAN), 1), "--");
        assert_eq!(drift(Some(0.25)), "+0.2 ppm");
        assert_eq!(
            stream_format(None, Some(2), None, "Unavailable".into()),
            "Unavailable"
        );
        assert_eq!(
            stream_format(
                Some(48000),
                Some(2),
                Some("Keepalive ON".into()),
                "Unavailable".into()
            ),
            "48000 Hz · 2ch · Keepalive ON"
        );
    }

    #[test]
    fn timeline_is_chronological_bounded_and_has_no_endpoint_identifiers() {
        let mut trace = DebugTrace {
            enabled: true,
            ..Default::default()
        };
        let mut status = EngineStatus::bootstrap(vec![]);
        status.state = EngineState::Processing;
        status.output = xmic_engine_protocol::EngineOutput::Processed;
        status.metrics.input_peak_dbfs = Some(-24.);
        status.metrics.host_delay_reset_events = 0;
        for second in 0..45 {
            status.metrics.host_delay_reset_events += 1;
            trace.observe(&status, second);
        }
        let text = timeline_preview(&trace);
        assert!(text.contains("[+44s] hostDelayReset +1"));
        assert!(!text.contains("#"));
        assert!(!text.contains("rawSkew="));
        assert!(!text.contains("[+31s]"));
        assert!(text.contains("+ 15s | processing/processed"));
        assert!(!text.contains("+ 14s |"));
        assert!(text.find("+ 15s |").unwrap() < text.find("+ 44s |").unwrap());
        assert!(!text.contains("endpoint"));
        assert!(!text.contains("-120"));
    }
}
