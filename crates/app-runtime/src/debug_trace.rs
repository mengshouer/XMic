//! Bounded diagnostics with explicit redaction for copied About reports.
use serde::Serialize;
use std::collections::VecDeque;
use xmic_engine_protocol::{
    EngineMetrics, EngineOutput, EngineState, EngineStatus, PrimaryReasonCode,
};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugSample {
    pub elapsed_sec: u64,
    pub state: EngineState,
    pub output: EngineOutput,
    pub reason: Option<PrimaryReasonCode>,
    pub aec_enabled: bool,
    pub metrics: EngineMetrics,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DebugEvent {
    pub elapsed_sec: u64,
    pub kind: &'static str,
    pub delta: u64,
}
#[derive(Default)]
pub struct DebugTrace {
    pub enabled: bool,
    pub samples: VecDeque<DebugSample>,
    pub events: VecDeque<DebugEvent>,
}
impl DebugTrace {
    pub fn clear(&mut self) {
        self.samples.clear();
        self.events.clear();
    }
    pub fn observe(&mut self, status: &EngineStatus, elapsed_sec: u64) {
        if !self.enabled {
            return;
        }
        if let Some(previous) = self.samples.back() {
            if previous.elapsed_sec == elapsed_sec
                && previous.state == status.state
                && previous.output == status.output
            {
                return;
            }
            let previous = previous.clone();
            for (kind, current, old) in [
                (
                    "delayReset",
                    status.metrics.host_delay_reset_events,
                    previous.metrics.host_delay_reset_events,
                ),
                (
                    "discontinuity",
                    status.metrics.device_discontinuities,
                    previous.metrics.device_discontinuities,
                ),
                (
                    "deviceRestart",
                    status.metrics.device_restarts,
                    previous.metrics.device_restarts,
                ),
                (
                    "queueOverflow",
                    status
                        .metrics
                        .capture_overflows
                        .saturating_add(status.metrics.render_overflows),
                    previous
                        .metrics
                        .capture_overflows
                        .saturating_add(previous.metrics.render_overflows),
                ),
            ] {
                if current > old {
                    self.events.push_back(DebugEvent {
                        elapsed_sec,
                        kind,
                        delta: current - old,
                    });
                }
            }
            if previous.state != status.state || previous.output != status.output {
                self.events.push_back(DebugEvent {
                    elapsed_sec,
                    kind: "stateChange",
                    delta: 1,
                });
            }
        }
        self.samples.push_back(DebugSample {
            elapsed_sec,
            state: status.state,
            output: status.output,
            reason: status.primary_reason.as_ref().map(|r| r.code),
            aec_enabled: status.settings.dsp.aec.enabled,
            metrics: status.metrics,
        });
        while self.samples.len() > 180 {
            self.samples.pop_front();
        }
        while self.events.len() > 100 {
            self.events.pop_front();
        }
    }
    pub fn findings(&self) -> Vec<&'static str> {
        if self
            .samples
            .back()
            .is_none_or(|s| s.state != EngineState::Processing || !s.aec_enabled)
        {
            return vec!["insufficientData"];
        }
        let active: Vec<_> = self
            .samples
            .iter()
            .rev()
            .take(20)
            .filter(|s| s.state == EngineState::Processing && s.aec_enabled)
            .collect();
        if active.len() < 3 {
            return vec!["insufficientData"];
        }
        let mic = active
            .iter()
            .filter(|s| s.metrics.input_peak_dbfs.is_some_and(|v| v > -50.))
            .count();
        let render = active
            .iter()
            .filter(|s| s.metrics.render_peak_dbfs.is_some_and(|v| v > -80.))
            .count();
        let mut result = vec![];
        let delivery_stalled = self.samples.iter().rev().take(3).all(|s| {
            s.state == EngineState::Processing
                && s.aec_enabled
                && s.metrics.render_peak_dbfs.is_none()
                && s.metrics.render_queue_blocks > 0
        });
        if delivery_stalled {
            result.push("renderDeliveryStalled");
        } else if mic >= 3 && render == 0 {
            result.push("noRenderSignal");
        }
        let both: Vec<_> = active
            .iter()
            .filter(|s| {
                s.metrics.render_peak_dbfs.is_some_and(|v| v > -45.)
                    && s.metrics.input_peak_dbfs.is_some_and(|v| v > -50.)
                    && s.metrics.aec_output_peak_dbfs.is_some()
            })
            .collect();
        if both.len() >= 3 {
            if both.iter().all(|s| {
                s.metrics.aec_estimated_delay_ms == Some(0)
                    && s.metrics.host_delay_raw_skew_ms.is_some_and(|v| v > 20.)
                    && s.metrics.render_queue_blocks
                        > s.metrics.capture_queue_blocks.saturating_add(2)
            }) {
                result.push("referenceLag");
            } else {
                let known_erle: Vec<_> = both
                    .iter()
                    .filter_map(|s| {
                        s.metrics
                            .aec_echo_return_loss_enhancement_db
                            .filter(|v| v.is_finite())
                    })
                    .collect();
                let reduction = both
                    .iter()
                    .map(|s| {
                        s.metrics.input_peak_dbfs.unwrap_or(-120.)
                            - s.metrics.aec_output_peak_dbfs.unwrap_or(-120.)
                    })
                    .sum::<f32>()
                    / both.len() as f32;
                if known_erle.len() >= 3 && reduction < 1.5 && known_erle.iter().all(|v| *v < 2.) {
                    result.push("aecLowAttenuation");
                }
            }
        }
        if self.events.iter().any(|e| e.kind == "delayReset") {
            result.push("delayResets");
        }
        if self.events.iter().any(|e| e.kind == "discontinuity") {
            result.push("discontinuities");
        }
        if mic < 3 && render < 3 && result.is_empty() {
            result.push("insufficientData");
        } else if result.is_empty() {
            result.push("healthy");
        }
        result
    }
}
fn report_value(status: &EngineStatus, trace: &DebugTrace) -> serde_json::Value {
    use xmic_engine_protocol::ConfigurationIssue;

    let span = trace
        .samples
        .back()
        .zip(trace.samples.front())
        .map(|(last, first)| last.elapsed_sec.saturating_sub(first.elapsed_sec))
        .unwrap_or(0);
    let configuration_issue = status.primary_reason.as_ref().and_then(|reason| {
        reason
            .configuration_issue
            .as_ref()
            .map(|issue| match issue {
                ConfigurationIssue::PhysicalCaptureRequired { .. } => {
                    serde_json::json!({"type": "physicalCaptureRequired"})
                }
                ConfigurationIssue::VirtualDeviceRequired { reason } => {
                    serde_json::json!({"type": "virtualDeviceRequired", "reason": reason})
                }
                ConfigurationIssue::VirtualRouteConflict { kind, .. } => {
                    serde_json::json!({"type": "virtualRouteConflict", "kind": kind})
                }
            })
    });
    let settings = &status.settings;
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "state": status.state,
        "desiredEnabled": status.desired_enabled,
        "output": status.output,
        "reason": status.primary_reason.as_ref().map(|reason| reason.code),
        "reasonContext": {
            "configurationIssue": configuration_issue,
            "retryAfterMs": status.primary_reason.as_ref().and_then(|reason| reason.retry_after_ms),
        },
        "dspValidation": {
            "expectedAbi": status.dsp_validation.expected_abi,
            "actualAbi": status.dsp_validation.actual_abi,
        },
        "route": {
            "renderBound": status.active_route.as_ref().is_some_and(|route| route.render_endpoint_id.is_some()),
            "captureBound": status.active_route.as_ref().is_some_and(|route| route.capture_endpoint_id.is_some()),
            "outputBound": status.active_route.is_some(),
        },
        "routeConfig": {
            "render": if settings.follow_default_render { "followDefault" } else if settings.render_endpoint_id.is_some() { "explicit" } else { "unset" },
            "capture": if settings.capture_endpoint_id.is_some() { "explicit" } else { "followDefault" },
            "captureChannel": settings.capture_channel,
            "output": if settings.output_endpoint_id.is_some() { "explicit" } else { "unset" },
            "virtualDeviceMode": settings.virtual_device_mode,
        },
        "dsp": settings.dsp,
        "degradedOutput": settings.degraded_output,
        "metrics": status.metrics,
        "trace": {
            "sampleCount": trace.samples.len(),
            "spanSeconds": span,
            "findings": trace.findings(),
            "samples": trace.samples,
            "events": trace.events,
        },
    })
}

pub fn redacted_report(status: &EngineStatus, trace: &DebugTrace) -> String {
    serde_json::to_string_pretty(&report_value(status, trace))
        .expect("numeric diagnostics serialize")
}

/// Adds allowlisted support metadata without copying diagnostic paths or error details.
pub fn redacted_application_report(
    status: &EngineStatus,
    trace: &DebugTrace,
    diagnostics: &serde_json::Value,
) -> String {
    let mode = diagnostics["mode"]
        .as_str()
        .filter(|mode| matches!(*mode, "standard" | "portable"));
    let source = diagnostics["dspSource"].as_str().filter(|source| {
        matches!(
            *source,
            "commandLine" | "executableSidecar" | "persistentOverride" | "embedded"
        )
    });
    let library_file = diagnostics["dspLibraryFileName"]
        .as_str()
        .and_then(|name| name.rsplit(['/', '\\']).next())
        .filter(|name| {
            !name.is_empty() && !name.contains(':') && !name.chars().any(char::is_control)
        });
    let live = &status.dsp_validation;
    let live_resolved = live.actual_abi.is_some() || live.error.is_some();
    let abi = |key: &str| {
        diagnostics[key]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
    };
    let expected = if live_resolved {
        live.expected_abi
    } else {
        abi("expectedDspAbi").unwrap_or(live.expected_abi)
    };
    let actual = if live_resolved {
        live.actual_abi
    } else {
        abi("actualDspAbi")
    };
    let has_error = |key: &str| {
        diagnostics[key]
            .as_str()
            .is_some_and(|error| !error.is_empty())
    };
    let validation = if has_error("dspSelectionGuardError")
        || if live_resolved {
            live.error.is_some()
        } else {
            has_error("dspValidationError")
        }
        || actual.is_some_and(|actual| actual != expected)
    {
        "failed"
    } else if actual.is_none() {
        "pending"
    } else {
        "valid"
    };
    let mut report = report_value(status, trace);
    report["application"] = serde_json::json!({
        "mode": mode,
        "dspSource": source,
        "dspCustom": diagnostics["dspCustom"].as_bool(),
        "dspLibraryFileName": library_file,
        "dspSelectionPinned": diagnostics["dspSelectionPinned"].as_bool(),
    });
    report["dspValidation"] = serde_json::json!({
        "expectedAbi": expected,
        "actualAbi": actual,
        "state": validation,
    });
    serde_json::to_string_pretty(&report).expect("redacted application diagnostics serialize")
}

/// Builds explicit device diagnostics for the currently applied engine configuration.
pub fn device_report(status: &EngineStatus) -> String {
    device_report_with_context(
        status,
        &status.settings,
        status.configuration_issue(),
        false,
        false,
    )
}

/// Friendly names are explicit device diagnostics; identifiers and free-text errors stay private.
pub fn device_report_with_context(
    status: &EngineStatus,
    settings: &xmic_engine_protocol::EngineSettings,
    issue: Option<&xmic_engine_protocol::ConfigurationIssue>,
    ui_error: bool,
    lifecycle_error: bool,
) -> String {
    use xmic_engine_protocol::ConfigurationIssue;

    let endpoints = &status.endpoints;
    let mut reason = String::from("none");
    if let Some(primary) = &status.primary_reason {
        reason = diagnostic_code(primary.code);
        if primary.detail.is_some() {
            reason.push_str(" (detail redacted)");
        }
        if primary
            .endpoint_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
        {
            reason.push_str(&format!(
                " [{}]",
                diagnostic_endpoint(primary.endpoint_id.as_deref(), endpoints, "unknown")
            ));
        }
        if let Some(retry) = primary.retry_after_ms {
            reason.push_str(&format!(" retry={retry}ms"));
        }
    }
    let route = status.active_route.as_ref();
    let configuration = match issue {
        Some(ConfigurationIssue::PhysicalCaptureRequired { .. }) => {
            "physicalCaptureRequired:capture".into()
        }
        Some(ConfigurationIssue::VirtualDeviceRequired { reason }) => {
            format!("virtualDeviceRequired:{}", diagnostic_code(reason))
        }
        Some(ConfigurationIssue::VirtualRouteConflict { kind, .. }) => {
            format!("virtualRouteConflict:{}", diagnostic_code(kind))
        }
        None => "none".into(),
    };
    let mut lines = vec![
        "XMic audio device diagnostics".into(),
        format!("Desired enabled: {}", status.desired_enabled),
        format!("State: {}", diagnostic_code(status.state)),
        format!("Output: {}", diagnostic_code(status.output)),
        format!("Primary reason: {reason}"),
        format!(
            "Active render: {}",
            diagnostic_endpoint(
                route.and_then(|route| route.render_endpoint_id.as_deref()),
                endpoints,
                "not in use",
            )
        ),
        format!(
            "Active capture: {}",
            diagnostic_endpoint(
                route.and_then(|route| route.capture_endpoint_id.as_deref()),
                endpoints,
                "not in use",
            )
        ),
        format!(
            "Active output: {}",
            diagnostic_endpoint(
                route.map(|route| route.output_endpoint_id.as_str()),
                endpoints,
                "inactive",
            )
        ),
        format!(
            "VB-CABLE: {}",
            if crate::route_validation::standard_vb_cable_pair(endpoints).is_some() {
                "detected"
            } else {
                "not detected"
            }
        ),
        format!(
            "Virtual device mode: {}",
            settings
                .virtual_device_mode
                .map(diagnostic_code)
                .unwrap_or_else(|| "automatic".into())
        ),
        "DSP settings: global".into(),
        format!("Configuration issue: {configuration}"),
        format!(
            "UI error detail: {}",
            if ui_error {
                "present (redacted)"
            } else {
                "none"
            }
        ),
        format!(
            "Lifecycle error detail: {}",
            if lifecycle_error {
                "present (redacted)"
            } else {
                "none"
            }
        ),
        "Endpoints:".into(),
    ];
    for endpoint in endpoints {
        let roles = if endpoint.default_roles.is_empty() {
            "none".into()
        } else {
            endpoint
                .default_roles
                .iter()
                .map(diagnostic_code)
                .collect::<Vec<_>>()
                .join(",")
        };
        lines.push(format!(
            "- [{}] {} | roles={roles} | group={} | id#={:08x}",
            diagnostic_code(endpoint.flow),
            diagnostic_name(&endpoint.friendly_name),
            if endpoint.group_id.as_ref().is_some_and(|id| !id.is_empty()) {
                "present"
            } else {
                "none"
            },
            diagnostic_endpoint_hash(&endpoint.id),
        ));
    }
    lines.join("\n")
}

fn diagnostic_code(value: impl Serialize) -> String {
    serde_json::to_value(value)
        .expect("diagnostic enum serializes")
        .as_str()
        .expect("diagnostic enum uses a string code")
        .to_owned()
}

fn diagnostic_name(name: &str) -> String {
    name.chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                ch
            }
        })
        .collect()
}

fn diagnostic_endpoint(
    id: Option<&str>,
    endpoints: &[xmic_platform_api::EndpointDescriptor],
    empty: &str,
) -> String {
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        return empty.into();
    };
    let name = endpoints
        .iter()
        .find(|endpoint| endpoint.id == id)
        .map(|endpoint| diagnostic_name(&endpoint.friendly_name))
        .unwrap_or_else(|| "unknown".into());
    format!("{name} (id#={:08x})", diagnostic_endpoint_hash(id))
}

fn diagnostic_endpoint_hash(id: &str) -> u32 {
    id.encode_utf16().fold(0x811c9dc5u32, |hash, ch| {
        (hash ^ u32::from(ch)).wrapping_mul(0x01000193)
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_trace_does_not_collect() {
        let mut t = DebugTrace::default();
        t.observe(&EngineStatus::bootstrap(vec![]), 0);
        assert!(t.samples.is_empty());
    }
    #[test]
    fn trace_is_bounded_and_deduplicates_same_second() {
        let mut t = DebugTrace {
            enabled: true,
            ..Default::default()
        };
        let mut s = EngineStatus::bootstrap(vec![]);
        for second in 0..240 {
            t.observe(&s, second);
            t.observe(&s, second);
            s.metrics.device_discontinuities += 1;
        }
        assert_eq!(t.samples.len(), 180);
        assert_eq!(t.events.len(), 100);
        assert_eq!(t.samples.front().unwrap().elapsed_sec, 60);
    }
    #[test]
    fn inactive_or_aec_disabled_trace_is_not_healthy() {
        let mut t = DebugTrace {
            enabled: true,
            ..Default::default()
        };
        let mut s = EngineStatus::bootstrap(vec![]);
        for n in 0..3 {
            t.observe(&s, n);
        }
        assert_eq!(t.findings(), vec!["insufficientData"]);
        s.state = EngineState::Processing;
        s.settings.dsp.aec.enabled = false;
        t.clear();
        for n in 0..3 {
            t.observe(&s, n);
        }
        assert_eq!(t.findings(), vec!["insufficientData"]);
    }
    #[test]
    fn queued_undelivered_references_are_distinct_from_device_silence() {
        let mut status = EngineStatus::bootstrap(vec![]);
        status.state = EngineState::Processing;
        status.metrics.input_peak_dbfs = Some(-25.0);
        status.metrics.render_queue_blocks = 9;
        let mut trace = DebugTrace {
            enabled: true,
            ..Default::default()
        };
        for n in 0..3 {
            trace.observe(&status, n);
        }
        assert_eq!(trace.findings(), vec!["renderDeliveryStalled"]);
        status.metrics.render_peak_dbfs = Some(-120.0);
        trace.observe(&status, 3);
        assert_eq!(trace.findings(), vec!["noRenderSignal"]);
        status.metrics.render_peak_dbfs = Some(-23.0);
        trace.observe(&status, 4);
        assert_eq!(trace.findings(), vec!["healthy"]);
    }

    #[test]
    fn attenuation_hint_needs_known_erle_and_reference_lag_is_separate() {
        let mut status = EngineStatus::bootstrap(vec![]);
        status.state = EngineState::Processing;
        status.metrics.render_peak_dbfs = Some(-10.);
        status.metrics.input_peak_dbfs = Some(-20.);
        status.metrics.aec_output_peak_dbfs = Some(-20.);
        let mut trace = DebugTrace {
            enabled: true,
            ..Default::default()
        };
        for n in 0..3 {
            trace.observe(&status, n);
        }
        assert!(!trace.findings().contains(&"aecLowAttenuation"));
        status.metrics.aec_echo_return_loss_enhancement_db = Some(1.);
        trace.clear();
        for n in 0..3 {
            trace.observe(&status, n);
        }
        assert!(trace.findings().contains(&"aecLowAttenuation"));
        status.metrics.aec_estimated_delay_ms = Some(0);
        status.metrics.host_delay_raw_skew_ms = Some(40.);
        status.metrics.render_queue_blocks = 7;
        status.metrics.capture_queue_blocks = 1;
        trace.clear();
        for n in 0..3 {
            trace.observe(&status, n);
        }
        assert!(trace.findings().contains(&"referenceLag"));
        assert!(!trace.findings().contains(&"aecLowAttenuation"));
    }

    #[test]
    fn copy_report_excludes_paths_ids_and_error_details() {
        let mut s = EngineStatus::bootstrap(vec![]);
        s.settings.capture_endpoint_id = Some("private-device-id".into());
        s.dsp_validation.error = Some("C:\\private\\custom.dll".into());
        let text = redacted_report(&s, &DebugTrace::default());
        assert!(!text.contains("private"));
        assert!(!text.contains("custom.dll"));
        assert!(text.contains("actualAbi"));
        assert!(!text.contains("webview"));
    }
    fn application_diagnostics() -> serde_json::Value {
        serde_json::json!({
            "mode": "portable", "dspSource": "executableSidecar", "dspCustom": true,
            "dspLibraryFileName": "xmic_webrtc_dsp.dll", "dspSelectionPinned": true,
            "expectedDspAbi": 2, "actualDspAbi": 2,
            "dspValidationError": null, "dspSelectionGuardError": null,
            "dataDirectory": "C:\\private\\data", "runtimeDirectory": "C:\\private\\runtime",
            "dspLibraryPath": "C:\\private\\xmic_webrtc_dsp.dll",
        })
    }

    fn application_report(
        status: &EngineStatus,
        diagnostics: &serde_json::Value,
    ) -> serde_json::Value {
        serde_json::from_str(&redacted_application_report(
            status,
            &DebugTrace::default(),
            diagnostics,
        ))
        .unwrap()
    }

    #[test]
    fn application_report_restores_support_metadata_and_route_configuration() {
        let mut status = EngineStatus::bootstrap(vec![]);
        status.settings.capture_endpoint_id = Some("private-capture-id".into());
        status.settings.capture_channel = Some(0);
        status.settings.output_endpoint_id = Some("private-output-id".into());
        let report = application_report(&status, &application_diagnostics());
        assert_eq!(report["application"]["mode"], "portable");
        assert_eq!(report["application"]["dspSource"], "executableSidecar");
        assert_eq!(report["application"]["dspCustom"], true);
        assert_eq!(
            report["application"]["dspLibraryFileName"],
            "xmic_webrtc_dsp.dll"
        );
        assert_eq!(report["application"]["dspSelectionPinned"], true);
        assert_eq!(report["routeConfig"]["render"], "followDefault");
        assert_eq!(report["routeConfig"]["capture"], "explicit");
        assert_eq!(report["routeConfig"]["captureChannel"], 0);
        assert_eq!(report["routeConfig"]["output"], "explicit");
        assert_eq!(report["dspValidation"]["state"], "valid");
        assert!(!report.to_string().contains("private"));
    }

    #[test]
    fn application_report_sanitizes_library_basename_and_omits_error_details() {
        let status = EngineStatus::bootstrap(vec![]);
        let mut diagnostics = application_diagnostics();
        diagnostics["dspLibraryFileName"] = serde_json::json!("C:\\private\\custom.dll");
        diagnostics["dspSelectionGuardError"] =
            serde_json::json!("C:\\private\\changed.dll changed during this run");
        diagnostics["dspValidationError"] =
            serde_json::json!("load C:\\private\\broken.dll denied");
        let report = application_report(&status, &diagnostics);
        assert_eq!(report["application"]["dspLibraryFileName"], "custom.dll");
        assert_eq!(report["dspValidation"]["state"], "failed");
        let text = report.to_string();
        for private in [
            "private",
            "changed.dll",
            "broken.dll",
            "denied",
            "changed during",
        ] {
            assert!(!text.contains(private));
        }
    }

    #[test]
    fn application_report_rejects_invalid_metadata_values() {
        let status = EngineStatus::bootstrap(vec![]);
        let mut diagnostics = application_diagnostics();
        diagnostics["mode"] = serde_json::json!("C:\\private\\mode");
        diagnostics["dspSource"] = serde_json::json!("C:\\private\\source");
        diagnostics["dspLibraryFileName"] = serde_json::json!("C:private.dll");
        diagnostics["dspCustom"] = serde_json::json!({"private": "value"});
        diagnostics["dspSelectionPinned"] = serde_json::json!("private");
        let report = application_report(&status, &diagnostics);
        assert!(report["application"]
            .as_object()
            .unwrap()
            .values()
            .all(serde_json::Value::is_null));
        assert!(!report.to_string().contains("private"));
    }

    #[test]
    fn application_report_live_validation_overrides_stale_failure() {
        let mut status = EngineStatus::bootstrap(vec![]);
        status.dsp_validation.actual_abi = Some(status.dsp_validation.expected_abi);
        let mut diagnostics = application_diagnostics();
        diagnostics["actualDspAbi"] = serde_json::Value::Null;
        diagnostics["dspValidationError"] = serde_json::json!("private stale error");
        assert_eq!(
            application_report(&status, &diagnostics)["dspValidation"]["state"],
            "valid"
        );
        status.dsp_validation.error = Some("private live error".into());
        let report = application_report(&status, &diagnostics);
        assert_eq!(report["dspValidation"]["state"], "failed");
        assert!(!report.to_string().contains("private"));
    }

    #[test]
    fn application_report_pending_live_validation_preserves_resolved_fallback() {
        let status = EngineStatus::bootstrap(vec![]);
        let mut diagnostics = application_diagnostics();
        assert_eq!(
            application_report(&status, &diagnostics)["dspValidation"]["actualAbi"],
            2
        );
        diagnostics["actualDspAbi"] = serde_json::json!(3);
        assert_eq!(
            application_report(&status, &diagnostics)["dspValidation"]["state"],
            "failed"
        );
        diagnostics["actualDspAbi"] = serde_json::Value::Null;
        assert_eq!(
            application_report(&status, &diagnostics)["dspValidation"]["state"],
            "pending"
        );
        assert_eq!(
            application_report(&status, &serde_json::Value::Null)["dspValidation"]["state"],
            "pending"
        );
    }

    #[test]
    fn application_report_guard_failure_remains_authoritative_with_valid_live_abi() {
        let mut status = EngineStatus::bootstrap(vec![]);
        status.dsp_validation.actual_abi = Some(status.dsp_validation.expected_abi);
        let mut diagnostics = application_diagnostics();
        diagnostics["dspSelectionGuardError"] = serde_json::json!("private guard error");
        assert_eq!(
            application_report(&status, &diagnostics)["dspValidation"]["state"],
            "failed"
        );
    }

    #[test]
    fn application_report_configuration_issues_never_include_endpoint_ids() {
        use xmic_engine_protocol::{
            ConfigurationIssue, PrimaryReason, VirtualDeviceIssueReason, VirtualRouteConflictKind,
        };
        let mut status = EngineStatus::bootstrap(vec![]);
        for issue in [
            ConfigurationIssue::PhysicalCaptureRequired {
                virtual_capture_endpoint_id: Some("private-virtual-id".into()),
            },
            ConfigurationIssue::VirtualDeviceRequired {
                reason: VirtualDeviceIssueReason::CustomPairUnconfirmed,
            },
            ConfigurationIssue::VirtualRouteConflict {
                kind: VirtualRouteConflictKind::DefaultRender,
                endpoint_id: "private-render-id".into(),
            },
        ] {
            let mut reason = PrimaryReason::configuration(issue);
            reason.detail = Some("private detailed error".into());
            reason.retry_after_ms = Some(1500);
            status.primary_reason = Some(reason);
            let report = application_report(&status, &application_diagnostics());
            assert_eq!(report["reasonContext"]["retryAfterMs"], 1500);
            assert!(report["reasonContext"]["configurationIssue"]["type"].is_string());
            assert!(!report.to_string().contains("private"));
        }
    }

    #[test]
    fn application_report_distinguishes_unset_fixed_and_active_routes() {
        use xmic_engine_protocol::ActiveRoute;
        let mut status = EngineStatus::bootstrap(vec![]);
        status.settings.follow_default_render = false;
        status.settings.render_endpoint_id = None;
        let report = application_report(&status, &application_diagnostics());
        assert_eq!(report["routeConfig"]["render"], "unset");
        assert_eq!(report["route"]["outputBound"], false);
        status.settings.render_endpoint_id = Some("private-render-id".into());
        status.active_route = Some(ActiveRoute {
            render_endpoint_id: Some("private-render-id".into()),
            capture_endpoint_id: Some("private-capture-id".into()),
            output_endpoint_id: "private-output-id".into(),
        });
        let report = application_report(&status, &application_diagnostics());
        assert_eq!(report["routeConfig"]["render"], "explicit");
        assert_eq!(report["route"]["outputBound"], true);
        assert!(!report.to_string().contains("private"));
    }

    fn device_endpoint(
        id: &str,
        name: &str,
        flow: xmic_platform_api::DataFlow,
    ) -> xmic_platform_api::EndpointDescriptor {
        xmic_platform_api::EndpointDescriptor {
            platform: "private-platform".into(),
            id: id.into(),
            group_id: None,
            friendly_name: name.into(),
            flow,
            default_roles: vec![],
        }
    }

    #[test]
    fn device_report_restores_status_routes_roles_and_group_presence() {
        use xmic_engine_protocol::{ActiveRoute, PrimaryReason};
        use xmic_platform_api::{DataFlow, DeviceRole};
        let mut render = device_endpoint("private-render", "Speakers", DataFlow::Render);
        render.default_roles = vec![DeviceRole::Console, DeviceRole::Multimedia];
        render.group_id = Some("private-group".into());
        let capture = device_endpoint("private-capture", "Microphone", DataFlow::Capture);
        let mut status = EngineStatus::bootstrap(vec![render, capture]);
        status.desired_enabled = true;
        status.state = EngineState::Processing;
        status.output = EngineOutput::Processed;
        status.primary_reason = Some(PrimaryReason::waiting(
            PrimaryReasonCode::WaitingForPlayback,
            Some("private-render".into()),
        ));
        status.primary_reason.as_mut().unwrap().retry_after_ms = Some(1500);
        status.active_route = Some(ActiveRoute {
            render_endpoint_id: Some("private-render".into()),
            capture_endpoint_id: Some("private-capture".into()),
            output_endpoint_id: "private-render".into(),
        });
        let text = device_report(&status);
        for field in [
            "Desired enabled: true",
            "State: processing",
            "Output: processed",
            "Primary reason: waitingForPlayback [Speakers (id#=",
            "retry=1500ms",
            "Active render: Speakers (id#=",
            "Active capture: Microphone (id#=",
            "Active output: Speakers (id#=",
            "VB-CABLE: not detected",
            "Virtual device mode: automatic",
            "DSP settings: global",
            "roles=console,multimedia | group=present",
            "roles=none | group=none",
        ] {
            assert!(text.contains(field), "missing {field}: {text}");
        }
        assert!(!text.contains("private"));
    }

    #[test]
    fn device_report_empty_routes_and_endpoints_remain_explicit() {
        let mut status = EngineStatus::bootstrap(vec![]);
        status.primary_reason = None;
        let text = device_report(&status);
        for line in [
            "Desired enabled: false",
            "State: off",
            "Output: inactive",
            "Primary reason: none",
            "Active render: not in use",
            "Active capture: not in use",
            "Active output: inactive",
            "VB-CABLE: not detected",
            "Configuration issue: none",
            "UI error detail: none",
            "Lifecycle error detail: none",
            "Endpoints:",
        ] {
            assert!(text.lines().any(|actual| actual == line), "missing {line}");
        }
    }

    #[test]
    fn device_report_missing_active_endpoint_uses_unknown_name_and_hash() {
        use xmic_engine_protocol::ActiveRoute;
        let mut status = EngineStatus::bootstrap(vec![]);
        status.active_route = Some(ActiveRoute {
            render_endpoint_id: None,
            capture_endpoint_id: Some("private-missing".into()),
            output_endpoint_id: "private-output".into(),
        });
        let text = device_report(&status);
        assert!(text.contains("Active render: not in use"));
        assert!(text.contains("Active capture: unknown (id#="));
        assert!(text.contains("Active output: unknown (id#="));
        assert!(!text.contains("private"));
    }

    #[test]
    fn device_report_uses_draft_mode_and_issue_without_mutating_status() {
        use xmic_engine_protocol::{
            ConfigurationIssue, VirtualDeviceIssueReason, VirtualDeviceMode,
        };
        let status = EngineStatus::bootstrap(vec![]);
        let mut draft = status.settings.clone();
        draft.virtual_device_mode = Some(VirtualDeviceMode::Custom);
        let issue = ConfigurationIssue::VirtualDeviceRequired {
            reason: VirtualDeviceIssueReason::CustomPairIncomplete,
        };
        let text = device_report_with_context(&status, &draft, Some(&issue), true, true);
        assert!(text.contains("Virtual device mode: custom"));
        assert!(text.contains("Configuration issue: virtualDeviceRequired:customPairIncomplete"));
        assert!(text.contains("UI error detail: present (redacted)"));
        assert!(text.contains("Lifecycle error detail: present (redacted)"));
        assert_eq!(status.settings.virtual_device_mode, None);
        assert!(status.configuration_issue().is_none());
    }

    #[test]
    fn device_report_configuration_variants_exclude_raw_identifiers() {
        use xmic_engine_protocol::{
            ConfigurationIssue, PrimaryReason, VirtualDeviceIssueReason, VirtualRouteConflictKind,
        };
        for (issue, code) in [
            (
                ConfigurationIssue::PhysicalCaptureRequired {
                    virtual_capture_endpoint_id: Some("private-virtual-capture".into()),
                },
                "physicalCaptureRequired:capture",
            ),
            (
                ConfigurationIssue::VirtualDeviceRequired {
                    reason: VirtualDeviceIssueReason::VbCableUnavailable,
                },
                "virtualDeviceRequired:vbCableUnavailable",
            ),
            (
                ConfigurationIssue::VirtualDeviceRequired {
                    reason: VirtualDeviceIssueReason::CustomPairUnconfirmed,
                },
                "virtualDeviceRequired:customPairUnconfirmed",
            ),
            (
                ConfigurationIssue::VirtualRouteConflict {
                    kind: VirtualRouteConflictKind::DefaultRender,
                    endpoint_id: "private-default-render".into(),
                },
                "virtualRouteConflict:defaultRender",
            ),
            (
                ConfigurationIssue::VirtualRouteConflict {
                    kind: VirtualRouteConflictKind::FixedRender,
                    endpoint_id: "private-fixed-render".into(),
                },
                "virtualRouteConflict:fixedRender",
            ),
        ] {
            let mut status = EngineStatus::bootstrap(vec![]);
            status.primary_reason = Some(PrimaryReason::configuration(issue));
            let text = device_report(&status);
            assert!(text.contains(&format!("Configuration issue: {code}")));
            assert!(!text.contains("private"));
        }
    }

    #[test]
    fn device_report_reason_errors_paths_and_unrelated_settings_stay_private() {
        use xmic_engine_protocol::PrimaryReason;
        let mut status = EngineStatus::bootstrap(vec![]);
        status.primary_reason = Some(PrimaryReason::with_detail(
            PrimaryReasonCode::AudioDeviceFailure,
            "C:\\private\\device.log raw-endpoint-id",
        ));
        status.dsp_validation.error = Some("C:\\private\\custom.dll".into());
        status.settings.capture_endpoint_id = Some("private-draft-capture".into());
        let text = device_report_with_context(&status, &status.settings, None, true, true);
        assert!(text.contains("Primary reason: audioDeviceFailure (detail redacted)"));
        assert!(!text.contains("private"));
        assert!(!text.contains("raw-endpoint-id"));
        assert!(!text.contains("custom.dll"));
        assert!(!text.contains("device.log"));
    }

    #[test]
    fn device_report_detects_standard_vb_cable_pair() {
        use xmic_engine_protocol::VirtualDeviceMode;
        use xmic_platform_api::DataFlow;
        let endpoints = vec![
            device_endpoint(
                "private-render",
                "CABLE Input (VB-Audio Virtual Cable)",
                DataFlow::Render,
            ),
            device_endpoint(
                "private-capture",
                "CABLE Output (VB-Audio Virtual Cable)",
                DataFlow::Capture,
            ),
        ];
        let mut status = EngineStatus::bootstrap(endpoints);
        status.settings.virtual_device_mode = Some(VirtualDeviceMode::VbCable);
        let text = device_report(&status);
        assert!(text.contains("VB-CABLE: detected"));
        assert!(text.contains("Virtual device mode: vbCable"));
        status.endpoints.pop();
        assert!(device_report(&status).contains("VB-CABLE: not detected"));
    }

    #[test]
    fn device_report_sanitizes_multiline_names_and_treats_empty_group_as_absent() {
        use xmic_engine_protocol::ActiveRoute;
        use xmic_platform_api::DataFlow;
        let mut endpoint = device_endpoint(
            "private-id",
            "Mic\nState: forged\r\t\u{2028}\u{2029}",
            DataFlow::Capture,
        );
        endpoint.group_id = Some(String::new());
        let mut status = EngineStatus::bootstrap(vec![endpoint]);
        status.active_route = Some(ActiveRoute {
            render_endpoint_id: None,
            capture_endpoint_id: Some("private-id".into()),
            output_endpoint_id: "private-unknown".into(),
        });
        let text = device_report(&status);
        assert_eq!(
            text.lines()
                .filter(|line| line.starts_with("State:"))
                .count(),
            1
        );
        assert!(text.contains("Mic State: forged    "));
        assert!(text.contains("group=none"));
        assert!(!text.contains('\r'));
        assert!(!text.contains('\t'));
        assert!(!text.contains('\u{2028}'));
        assert!(!text.contains('\u{2029}'));
    }

    #[test]
    fn device_report_hash_matches_utf16_baseline_vectors() {
        for (id, expected) in [
            ("", 0x811c9dc5),
            ("abc", 0x1a47e90b),
            ("\u{1f3a4}", 0x552e908d),
            ("\u{9ea6}\u{514b}\u{98ce}", 0x6169f9c8),
        ] {
            assert_eq!(diagnostic_endpoint_hash(id), expected, "{id:?}");
        }
    }

    #[test]
    fn device_report_friendly_names_do_not_enter_about_reports() {
        use xmic_platform_api::DataFlow;
        let endpoint = device_endpoint(
            "private-id",
            "Private friendly microphone",
            DataFlow::Capture,
        );
        let status = EngineStatus::bootstrap(vec![endpoint]);
        assert!(device_report(&status).contains("Private friendly microphone"));
        for report in [
            redacted_report(&status, &DebugTrace::default()),
            redacted_application_report(
                &status,
                &DebugTrace::default(),
                &application_diagnostics(),
            ),
        ] {
            assert!(!report.contains("private-id"));
            assert!(!report.contains("Private friendly microphone"));
        }
    }

    #[test]
    fn report_uses_elapsed_span_not_sample_count() {
        let mut t = DebugTrace {
            enabled: true,
            ..Default::default()
        };
        let s = EngineStatus::bootstrap(vec![]);
        t.observe(&s, 0);
        t.observe(&s, 7);
        let value: serde_json::Value = serde_json::from_str(&redacted_report(&s, &t)).unwrap();
        assert_eq!(value["trace"]["sampleCount"], 2);
        assert_eq!(value["trace"]["spanSeconds"], 7);
    }
}
