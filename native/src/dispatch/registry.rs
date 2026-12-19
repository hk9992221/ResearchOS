use std::collections::HashMap;
use std::fmt::{self, Display};
use std::sync::Arc;

use crate::contracts::generated::COMMAND_CHANNELS;

use super::DomainHandler;

/// Startup-time registration failures. Each one is fatal: a build either has a
/// command table that matches `packages/shared` exactly, or it does not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// Two handlers claim the same channel.
    DuplicateChannel {
        channel: String,
        owner: &'static str,
        previous_owner: &'static str,
    },
    /// A handler claims a channel that does not exist in `CommandMap`.
    UnknownChannel {
        channel: String,
        owner: &'static str,
    },
}

impl Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateChannel {
                channel,
                owner,
                previous_owner,
            } => write!(
                f,
                "duplicate command handler: {channel} (registered by {owner}, already owned by {previous_owner})"
            ),
            Self::UnknownChannel { channel, owner } => {
                write!(f, "unknown command channel: {channel} (claimed by {owner})")
            }
        }
    }
}

impl std::error::Error for RegistryError {}

/// Linear lookup over the generated table. The table is 353 entries and this
/// runs only on registration or once per IPC call, so a hash set is not worth
/// keeping in sync with the generated list.
pub fn is_known_channel(channel: &str) -> bool {
    COMMAND_CHANNELS.contains(&channel)
}

/// What the build actually exposes, compared with the shared contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub known: usize,
    pub registered: usize,
    /// Known channels with no handler in this build. They answer `UNSUPPORTED`
    /// and are reported at startup; they never answer a fake success.
    pub unregistered: Vec<&'static str>,
}

impl Coverage {
    pub fn is_complete(&self) -> bool {
        self.unregistered.is_empty()
    }

    pub fn missing_count(&self) -> usize {
        self.unregistered.len()
    }
}

#[derive(Default)]
pub struct DomainRegistry {
    handlers: HashMap<&'static str, Arc<dyn DomainHandler>>,
}

impl DomainRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers every channel a module owns. Duplicate and unknown channels
    /// are refused before anything is inserted for that handler's channel.
    pub fn register(&mut self, handler: Arc<dyn DomainHandler>) -> Result<(), RegistryError> {
        for channel in handler.channels() {
            if !is_known_channel(channel) {
                return Err(RegistryError::UnknownChannel {
                    channel: (*channel).to_owned(),
                    owner: handler.name(),
                });
            }
            if let Some(previous) = self.handlers.get(channel) {
                return Err(RegistryError::DuplicateChannel {
                    channel: (*channel).to_owned(),
                    owner: handler.name(),
                    previous_owner: previous.name(),
                });
            }
        }
        for channel in handler.channels() {
            self.handlers.insert(channel, Arc::clone(&handler));
        }
        Ok(())
    }

    /// Removes one channel so it can be re-registered after a workspace switch.
    pub fn unregister(&mut self, channel: &str) -> Option<Arc<dyn DomainHandler>> {
        self.handlers.remove(channel)
    }

    pub fn get(&self, channel: &str) -> Option<&Arc<dyn DomainHandler>> {
        self.handlers.get(channel)
    }

    pub fn len(&self) -> usize {
        self.handlers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }

    pub fn channels(&self) -> Vec<&'static str> {
        let mut channels: Vec<&'static str> = self.handlers.keys().copied().collect();
        channels.sort_unstable();
        channels
    }

    pub fn coverage(&self) -> Coverage {
        let unregistered: Vec<&'static str> = COMMAND_CHANNELS
            .iter()
            .copied()
            .filter(|channel| !self.handlers.contains_key(channel))
            .collect();
        Coverage {
            known: COMMAND_CHANNELS.len(),
            registered: self.handlers.len(),
            unregistered,
        }
    }
}
