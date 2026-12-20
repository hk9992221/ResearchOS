//! Native plugin management, script host and panel bridge.
//!
//! Layout:
//! - [`store`] reads and writes the global `plugins` table through A1's session;
//! - [`manifest`] validates an installed folder and resolves its entry scripts;
//! - [`permissions`] is the grant vocabulary, ported from core;
//! - [`storage`] is the plugin private `plugin_kv` namespace;
//! - [`prompt`] is the `ui.prompt`/`ui.confirm` broker;
//! - [`host`] starts one isolated script process per active plugin;
//! - [`rpc`] answers the script's host calls with a live permission check;
//! - [`panel`] serves `plugin://` assets and the sandboxed frame bridge;
//! - [`handler`] is the [`crate::dispatch::DomainHandler`] the registry mounts.
//!
//! Activation metadata is restored before any workspace scripts are launched.
//! The Node helper is only needed when a plugin actually starts.

mod activation;
pub mod commands;
pub mod handler;
pub mod host;
mod http;
pub mod manifest;
pub mod panel;
pub mod permissions;
pub mod ports;
pub mod prompt;
pub mod rpc;
mod source;
mod settings;
pub mod storage;
pub mod store;
pub use http::{MarketReply, MarketTransport};

pub use handler::{PluginHandler, CHANNELS};
pub use host::{ExitRecord, HostConfig, HostReport, PluginHost};
pub use ports::{
    ClipboardPort, HostContextState, LiteraturePort, NotesPort, ProjectsPort, ReaderPort,
    RelationsPort, SessionProjects, ShellUiPort, Unwired,
};
pub use prompt::{EventPromptPresenter, PromptBroker, PromptKind, PromptPresenter};
pub use rpc::{RpcDeps, RpcRouter};
