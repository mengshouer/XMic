use xmic_engine_protocol::{EngineMetrics, VadGateAudioFrame, VadGateDecision, VadGateOpening};

/// RNNoise supplies the Gate with the previous frame's audio and VAD. Retain its numeric
/// capture/reference context separately from the current frame and the status-window maxima.
#[derive(Default)]
pub(super) struct VadGateDiagnostics {
    previous_audio: Option<VadGateAudioFrame>,
    was_open: bool,
}

impl VadGateDiagnostics {
    pub(super) fn observe(
        &mut self,
        metrics: &mut EngineMetrics,
        open: bool,
        decision: VadGateDecision,
        audio: VadGateAudioFrame,
    ) {
        metrics.vad_gate_decision = Some(decision);
        if open && !self.was_open {
            metrics.vad_gate_open_events = metrics.vad_gate_open_events.saturating_add(1);
            metrics.vad_gate_last_opening = Some(VadGateOpening {
                processed_blocks: metrics.processed_blocks.saturating_add(1),
                decision,
                audio: self.previous_audio,
            });
        }
        self.previous_audio = Some(audio);
        self.was_open = open;
    }

    pub(super) fn reset(&mut self, metrics: &mut EngineMetrics) {
        *self = Self::default();
        metrics.vad_gate_decision = None;
        metrics.vad_gate_last_opening = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(input_peak_dbfs: f32, referenced: bool) -> VadGateAudioFrame {
        VadGateAudioFrame {
            input_peak_dbfs,
            aec_output_peak_dbfs: Some(input_peak_dbfs - 5.0),
            render_peak_dbfs: referenced.then_some(-10.0),
            render_reference_age_ms: referenced.then_some(2.233),
            render_frames_delivered: u32::from(referenced),
        }
    }

    fn decision(confirmed: bool) -> VadGateDecision {
        VadGateDecision {
            vad_probability: if confirmed { 0.95 } else { 0.01 },
            speech_vad_active: Some(confirmed),
            voice_confirmed: confirmed,
            hold_remaining_ms: if confirmed { 300 } else { 0 },
        }
    }

    #[test]
    fn opening_retains_delayed_audio_after_gate_closes_without_a_timeline() {
        let mut diagnostics = VadGateDiagnostics::default();
        let mut metrics = EngineMetrics {
            processed_blocks: 99,
            vad_gate_open_events: 7,
            ..EngineMetrics::default()
        };
        let previous = audio(-20.0, true);
        let current = audio(-70.0, false);
        diagnostics.observe(&mut metrics, false, decision(false), previous);
        metrics.processed_blocks += 1;
        diagnostics.observe(&mut metrics, true, decision(true), current);
        let opening = metrics.vad_gate_last_opening.unwrap();
        assert_eq!(opening.processed_blocks, 101);
        assert_eq!(opening.decision, decision(true));
        assert_eq!(opening.audio, Some(previous));
        assert_eq!(metrics.vad_gate_open_events, 8);

        metrics.processed_blocks += 1;
        diagnostics.observe(&mut metrics, true, decision(false), current);
        metrics.processed_blocks += 1;
        diagnostics.observe(&mut metrics, false, decision(false), current);
        assert_eq!(metrics.vad_gate_last_opening, Some(opening));
        assert_eq!(metrics.vad_gate_decision, Some(decision(false)));
        assert_eq!(metrics.vad_gate_open_events, 8);

        let mut status = xmic_engine_protocol::EngineStatus::bootstrap(vec![]);
        status.metrics = metrics;
        status.metrics.vad_gate_open = Some(false);
        let report: serde_json::Value = serde_json::from_str(&crate::debug_trace::redacted_report(
            &status,
            &crate::debug_trace::DebugTrace::default(),
        ))
        .unwrap();
        assert_eq!(report["trace"]["sampleCount"], 0);
        assert_eq!(report["metrics"]["vadGateOpen"], false);
        assert_eq!(
            report["metrics"]["vadGateLastOpening"]["processedBlocks"],
            101
        );
        assert_eq!(
            report["metrics"]["vadGateLastOpening"]["audio"]["renderFramesDelivered"],
            1
        );

        metrics.processed_blocks += 1;
        diagnostics.observe(&mut metrics, true, decision(true), previous);
        assert_eq!(metrics.vad_gate_open_events, 9);
        let latest = metrics.vad_gate_last_opening.unwrap();
        assert_eq!(latest.processed_blocks, 104);
        assert_eq!(latest.audio, Some(current));
    }

    #[test]
    fn raw_fallback_clears_opening_without_discarding_event_counters() {
        let mut diagnostics = VadGateDiagnostics::default();
        let mut metrics = EngineMetrics::default();
        diagnostics.observe(&mut metrics, false, decision(false), audio(-20.0, true));
        diagnostics.observe(&mut metrics, true, decision(true), audio(-30.0, true));
        crate::engine::clear_dsp_metrics(&mut metrics);
        assert_eq!(metrics.vad_gate_last_opening, None);
        assert_eq!(metrics.vad_gate_decision, None);
        assert_eq!(metrics.vad_gate_open_events, 1);
    }

    #[test]
    fn rebuilding_echo_path_clears_previous_opening_and_delayed_audio() {
        let mut diagnostics = VadGateDiagnostics::default();
        let mut metrics = EngineMetrics::default();
        diagnostics.observe(&mut metrics, false, decision(false), audio(-20.0, true));
        diagnostics.observe(&mut metrics, true, decision(true), audio(-30.0, true));
        assert!(metrics.vad_gate_last_opening.unwrap().audio.is_some());

        diagnostics.reset(&mut metrics);
        assert_eq!(metrics.vad_gate_last_opening, None);
        assert_eq!(metrics.vad_gate_decision, None);
        diagnostics.observe(&mut metrics, true, decision(true), audio(-70.0, false));
        assert_eq!(metrics.vad_gate_open_events, 2);
        assert_eq!(metrics.vad_gate_last_opening.unwrap().audio, None);
    }
}
