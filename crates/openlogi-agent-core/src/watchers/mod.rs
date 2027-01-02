//! Background watchers that observe external state — event-first HID inventory
//! and foreground app, polled permissions, device pairing — and forward changes
//! over channels to the agent's orchestrator.

pub mod accessibility;
pub mod camera;
mod capture_manager;
mod capture_session;
pub mod foreground_app;
pub mod gesture;
pub mod host_switch;
pub mod input_monitoring;
pub mod inventory;
pub mod key_display;
pub mod keyboard;
pub mod light;
pub mod microphone;
pub mod pairing;
pub mod pointer;
mod poll;
pub(crate) mod retry;
pub mod secure_input;
pub mod shutdown;
