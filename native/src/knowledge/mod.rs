//! Project, note and trash commands over generation-checked workspace handles.

mod confirm;
mod context;
mod database;
mod domain;
mod files;
mod filter;
mod handler;
mod ids;
mod lifecycle;
mod metadata;
mod notes;
mod project;
mod provenance;
mod readiness;
mod records;
mod reports;
mod sessions;
mod support;
mod trash;
mod write;

pub mod markdown;

pub use domain::{ActivityItem, ProjectMeta, ProjectStats};
pub use handler::{KnowledgeHandler, CHANNELS};
mod relations;
pub(crate) use relations::plugin_query;
