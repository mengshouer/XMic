use crate::{
    engine_client::EngineController,
    runtime::{
        discover_runtime_paths_from_environment, prepare_runtime, AppMode, DspLibrarySource,
        RuntimeSession,
    },
};
use serde::Serialize;
use std::{fs, path::Path};
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplicationDiagnostics {
    mode: AppMode,
    data_directory: String,
    runtime_directory: String,
    dsp_source: DspLibrarySource,
    dsp_custom: bool,
    dsp_library_path: String,
    dsp_library_file_name: String,
    dsp_selection_pinned: bool,
    dsp_selection_guard_error: Option<String>,
    expected_dsp_abi: u32,
    actual_dsp_abi: Option<u32>,
    dsp_validation_error: Option<String>,
}

pub fn application_diagnostics(
    runtime: &RuntimeSession,
    validation: xmic_engine_protocol::DspLibraryValidation,
) -> ApplicationDiagnostics {
    ApplicationDiagnostics {
        mode: runtime.paths.mode,
        data_directory: runtime.paths.data_dir.to_string_lossy().into_owned(),
        runtime_directory: runtime.paths.runtime_root.to_string_lossy().into_owned(),
        dsp_source: runtime.selection.source,
        dsp_custom: runtime.selection.source.is_custom(),
        dsp_library_path: runtime.selection.path.to_string_lossy().into_owned(),
        dsp_library_file_name: runtime.selected_file_name(),
        dsp_selection_pinned: runtime.selection_is_pinned(),
        dsp_selection_guard_error: runtime.selection_guard_error(),
        expected_dsp_abi: validation.expected_abi,
        actual_dsp_abi: validation.actual_abi,
        dsp_validation_error: validation.error,
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeSelfTestReport {
    diagnostics: ApplicationDiagnostics,
    embedded_library_matches: bool,
    current_runtime_cleaned: bool,
}

pub fn run_runtime_self_test(report_path: &Path) -> Result<(), String> {
    let paths = discover_runtime_paths_from_environment()?;
    let runtime = prepare_runtime(paths, None)?;
    let embedded_library_matches = runtime.managed_dsp_matches_embedded();
    let controller = EngineController::new(
        runtime.helper_executable.clone(),
        runtime.selection.path.clone(),
        runtime.selection_guard_error(),
        runtime.paths.config_dir.clone(),
        false,
    )?;
    let validation = controller.query_dsp_validation_for_self_test();
    let diagnostics = application_diagnostics(&runtime, validation.clone());
    controller.shutdown();
    drop(controller);
    runtime.cleanup();
    let current_runtime_cleaned = !runtime.run_dir.exists();
    let report = RuntimeSelfTestReport {
        diagnostics,
        embedded_library_matches,
        current_runtime_cleaned,
    };
    let json = serde_json::to_vec_pretty(&report)
        .map_err(|error| format!("serialize runtime self-test report: {error}"))?;
    fs::write(report_path, json).map_err(|error| {
        format!(
            "write runtime self-test report {}: {error}",
            report_path.display()
        )
    })?;
    if !embedded_library_matches {
        return Err("managed WebRTC DSP does not match the bytes embedded in XMic".to_owned());
    }
    if !validation.is_valid() {
        return Err(format!(
            "selected DSP validation failed: {}",
            validation
                .error
                .unwrap_or_else(|| "unknown error".to_owned())
        ));
    }
    if !report.diagnostics.dsp_selection_pinned {
        return Err("selected DSP library was not pinned for this application run".to_owned());
    }
    if !current_runtime_cleaned {
        return Err(format!(
            "current runtime directory was not cleaned: {}",
            runtime.run_dir.display()
        ));
    }
    Ok(())
}
