//! Credential-free discovery and explicitly approved, non-inference status reads.
pub mod discovery;
mod dto;
mod history_store;
mod inventory;
mod service;
pub use discovery::{installation_candidates, Discovery, SystemDiscovery};
pub use dto::*;
pub use inventory::{
    local_usage_observation, merge_claude_mcps, merge_claude_usage, Endpoint, LocalStatus,
    Observation, StatusReader,
};
pub use service::Service;
pub mod antigravity;
pub mod antigravity_usage;
pub mod auth;
pub mod auth_types;
pub mod billing;
pub mod claude;
pub mod claude_inputs;
pub mod claude_usage;
pub mod codex;
pub mod codex_usage;
pub mod codex_auth;
pub mod context;
pub mod gemini_usage;
pub mod hermes;
pub mod hermes_usage;
pub mod native_auth;
pub mod opencode_status;
pub mod opencode_usage;
pub mod panel;
pub mod process_monitor;
pub mod session_activity;
pub mod status_command;
pub mod usage;
