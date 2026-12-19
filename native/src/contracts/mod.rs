//! Shared contract types: request envelope, error shape, verified contexts and
//! the ports domain modules depend on. `generated` is written by
//! `scripts/tauri-build/gen-contracts.mjs` from `packages/shared`.

pub mod context;
pub mod error;
pub mod generated;
pub mod payload;
pub mod ports;

pub use context::{
    CancellationToken, RequestContext, RequestId, VerifiedWindow, WindowPolicy, WindowRole,
    WorkspaceId, MAIN_WINDOW_LABEL,
};
pub use error::{AppError, ErrorCode, ErrorShape};
pub use generated::{COMMAND_CHANNELS, COMMAND_CHANNEL_COUNT, EVENT_CHANNELS, EVENT_TYPES};
pub use payload::{CommandOutcome, DispatchRequest, Payload};
pub use ports::{
    encode_event_type, AppEvent, DashboardPort, DashboardSnapshot, DashboardUpdate, EventPort,
    JobId, JobPort, JobRequest, JobSnapshot, JobState, NoopEventPort, ServicesPort, WorkspacePort,
    WorkspaceStatus,
};
