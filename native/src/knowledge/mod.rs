//! Projects and notes: the knowledge domain (A3).
//!
//! The module owns eleven pilot channels. Every read goes through A1's
//! [`WorkspaceSession`](crate::storage::WorkspaceSession); nothing here opens a
//! database or applies a migration of its own. The Markdown file is the body
//! authority and `project.db` the metadata authority, exactly as the
//! TypeScript foundation has it (`packages/core/src/notefile.ts`).
//!
//! Writes are optimistic on the SHA-256 of the whole file, atomic on disk and
//! publish one `entity.changed` event after the transaction commits. A stale
//! token is `CONFLICT` and touches neither side.

mod domain;
mod handler;
mod ids;
mod notes;
mod project;
mod write;

pub mod markdown;

pub use domain::{ActivityItem, ProjectMeta, ProjectStats};
pub use handler::{KnowledgeHandler, CHANNELS};
