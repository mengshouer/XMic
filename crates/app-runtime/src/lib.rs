//! Audio application services shared by the desktop hosts.
//! UI event loops must call potentially blocking controller methods from a worker.

pub mod debug_trace;
pub mod diagnostics;
pub mod endpoint_cache;
pub mod engine;
pub mod engine_client;
pub mod engine_ipc;
pub mod engine_process;
pub mod lifecycle;
pub mod preferences;
pub mod route_validation;
pub mod runtime;
pub mod service;
pub mod settings_store;
pub mod ui_model;
pub mod update_download;
pub mod update_file;
pub mod update_install;
pub mod update_task;
pub mod updater;
pub mod updater_client;
