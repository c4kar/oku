pub mod engine;
pub mod omp_rpc;
pub mod tools;
pub mod trace;

use std::sync::mpsc::Receiver;

use serde_json::Value;

use self::omp_rpc::OmpEvent;

/// Minimal backend trait keeping room for future ACP adapters (`claude`, `codex`, `agy`)
/// and deterministic mock/replay test backends.
pub trait AgentBackend {
    fn send_prompt(&mut self, message: &str) -> String;
    fn send_host_tool_result(&mut self, id: &str, content: &str, details: &Value, is_error: bool);
    fn abort(&mut self);
    fn receiver(&self) -> &Receiver<OmpEvent>;

    fn set_host_tools(&mut self, _tools: &[Value]) {}
    fn set_event_filter(&mut self) {}
    fn get_state(&mut self) -> Option<String> {
        None
    }
    fn send_extension_ui_cancel(&mut self, _id: &str) {}
}
