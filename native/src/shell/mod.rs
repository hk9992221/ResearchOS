//! Window-facing shell behaviour that the WebView must not own.
//!
//! Everything here runs in Rust and receives window identity from Tauri
//! (`VerifiedWindow` in `contracts::context`), never from the renderer
//! payload.
//!
//! - [`app_handlers`]: the `app.*` pilot commands, backed by real state.
//! - [`flush`]: the close/switch-workspace/backup handshake machine.
//! - [`window`]: Tauri close interception and the state the handlers share.
//! - [`preferences`]: the real, file-backed preferences/config document.
//! - [`host`]: the only module that touches `tauri::AppHandle`.
//! - [`dashboard`]: the `dashboard.local` request protocol.
//! - [`drafts`]: the Electron → Tauri draft handoff planner.
//! - [`time`]: ISO-8601 UTC timestamps.

pub mod app_handlers;
pub mod dashboard;
pub mod dashboard_port;
pub mod drafts;
#[cfg(feature = "qa-fixtures")]
pub mod fixtures;
pub mod flush;
pub mod host;
pub mod preferences;
pub mod profile;
pub mod time;
pub mod updates;
pub mod window;
