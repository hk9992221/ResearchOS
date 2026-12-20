//! Native model gateway, MCP, jobs, exports, and backups.
pub mod ai;
pub mod backup;
pub mod commands;
pub mod credentials;
mod db;
pub mod export;
pub mod jobs;
pub mod mcp;

pub use backup::{
    backup_error, sha256_file, Access, BackupCore, BackupEngine, BackupFault, BackupFlush,
    BackupRunner, DatabaseEntry, FileEntry, Manifest, NoFault, Remote, Sha256, ShellBackupFlush,
    BACKUP_JOB, MANIFEST_FORMAT,
};
pub use commands::{handlers, ServicesDeps, ServicesHandlers, SERVICES_CHANNELS};
pub use credentials::{
    backup_account, backup_schedule_file, provider_key_ref, KeyringEntry, MemorySecretStore,
    SecretStore, UnavailableSecretStore, BACKUP_SERVICE, PROVIDER_SERVICE,
};
pub use jobs::{
    now_timestamp, state_str, JobProgressPort, JobRunContext, JobRunner, JobTerminal, JobTracker,
    JOB_DONE_EVENT, JOB_PROGRESS_EVENT,
};
pub use mcp::{MCP_ACCESS_MODE, MCP_HOST, MCP_NOT_SERVED, MCP_NO_WORKSPACE, MCP_PATH, MCP_PORT};
