use std::ops::Deref;

use openlogi_core::config::{Config, ConfigError, ConfigFile, ConfigRevision};
use tracing::warn;

/// Tests opt into [`Self::MemoryOnly`] so realistic device fixtures can never
/// modify the developer's actual `config.toml`.
#[derive(Debug, Clone)]
pub enum ConfigPersistence {
    /// Preserves comments and refuses to overwrite edits made after startup.
    UserFile(ConfigFile),
    /// A load error made the config unsafe to write for this process lifetime.
    ReadOnly(String),
    /// Keep changes in the in-memory [`Config`] only.
    #[cfg_attr(
        not(any(test, all(feature = "native-ui-qa", target_os = "macos"))),
        expect(dead_code, reason = "test-only persistence boundary")
    )]
    MemoryOnly,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum ConfigStateError {
    #[error(transparent)]
    File(#[from] ConfigError),
    #[error("{0}")]
    ReadOnly(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConfigIssue {
    Persistence(String),
    Reload(String),
}

impl ConfigIssue {
    fn message(&self) -> &str {
        match self {
            Self::Persistence(message) | Self::Reload(message) => message,
        }
    }
}

/// Owns the live and last-persisted revisions as one rollback boundary.
pub(super) struct ConfigState {
    current: Config,
    persisted: Config,
    persistence: ConfigPersistence,
    issue: Option<ConfigIssue>,
}

impl ConfigState {
    pub(super) fn new(current: Config, persistence: ConfigPersistence) -> Self {
        let issue = match &persistence {
            ConfigPersistence::ReadOnly(error) => Some(ConfigIssue::Persistence(error.clone())),
            ConfigPersistence::UserFile(_) | ConfigPersistence::MemoryOnly => None,
        };
        let persisted = current.clone();
        Self {
            current,
            persisted,
            persistence,
            issue,
        }
    }

    pub(super) fn issue(&self) -> Option<&str> {
        self.issue.as_ref().map(ConfigIssue::message)
    }

    pub(super) fn should_reload_agent(&self) -> bool {
        self.issue.is_none() && matches!(&self.persistence, ConfigPersistence::UserFile(_))
    }

    /// Without a user file there is no such file, so the revision matches no file
    /// the agent reads.
    pub(super) fn revision(&self) -> ConfigRevision {
        match &self.persistence {
            ConfigPersistence::UserFile(file) => file.revision(),
            ConfigPersistence::ReadOnly(_) | ConfigPersistence::MemoryOnly => {
                ConfigRevision::default()
            }
        }
    }

    /// The agent's report only says when to look. Only this process's current
    /// revision needs no look: another writer can restore a revision the agent
    /// reported before a local save. The file answers whether the agent is merely
    /// behind or the GUI must adopt an external edit.
    pub(super) fn saved_elsewhere(&mut self, reported: ConfigRevision) -> bool {
        if reported == self.revision() {
            return false;
        }
        let ConfigPersistence::UserFile(file) = &self.persistence else {
            return false;
        };
        match file.reload() {
            Ok((_, on_disk)) => on_disk.revision() != file.revision(),
            Err(error) => {
                warn!(%error, "could not read config.toml the agent reloaded");
                false
            }
        }
    }

    pub(super) fn is_writable(&self) -> bool {
        !matches!(self.persistence, ConfigPersistence::ReadOnly(_))
    }

    /// Runtime callers must follow it with the appropriate `AppState` persistence
    /// path; startup migration and tests are the only intentional in-memory-only
    /// callers.
    pub(super) fn edit<R>(&mut self, edit: impl FnOnce(&mut Config) -> R) -> R {
        edit(&mut self.current)
    }

    pub(super) fn persist(&mut self, what: &str) -> bool {
        if let Err(error) = self.try_persist(what) {
            self.issue = Some(ConfigIssue::Persistence(error.to_string()));
            return false;
        }
        if matches!(&self.issue, Some(ConfigIssue::Persistence(_))) {
            self.issue = None;
        }
        true
    }

    /// A failure does not replace the whole window with [`ConfigIssue`]: the caller
    /// retains its recovery token.
    pub(super) fn try_persist(&mut self, what: &str) -> Result<(), ConfigStateError> {
        let result = match &mut self.persistence {
            ConfigPersistence::UserFile(file) => {
                file.save(&self.current).map_err(ConfigStateError::from)
            }
            ConfigPersistence::ReadOnly(error) => Err(ConfigStateError::ReadOnly(error.clone())),
            ConfigPersistence::MemoryOnly => Ok(()),
        };
        if let Err(error) = result {
            warn!(%error, what, "could not persist to config.toml");
            self.restore();
            return Err(error);
        }
        self.persisted.clone_from(&self.current);
        Ok(())
    }

    pub(super) fn refresh_feature(&mut self) -> Result<(), ConfigStateError> {
        match &self.persistence {
            ConfigPersistence::UserFile(file) => {
                let (config, file) = file.reload()?;
                self.current = config.clone();
                self.persisted = config;
                self.persistence = ConfigPersistence::UserFile(file);
                if matches!(&self.issue, Some(ConfigIssue::Persistence(_))) {
                    self.issue = None;
                }
                Ok(())
            }
            ConfigPersistence::ReadOnly(error) => Err(ConfigStateError::ReadOnly(error.clone())),
            ConfigPersistence::MemoryOnly => {
                self.current.clone_from(&self.persisted);
                Ok(())
            }
        }
    }

    pub(super) fn apply_reload_result(
        &mut self,
        result: Result<(), openlogi_ipc::ConfigReloadError>,
    ) -> bool {
        let next = match result {
            Err(error) => Some(ConfigIssue::Reload(error.message)),
            Ok(()) if matches!(&self.issue, Some(ConfigIssue::Reload(_))) => None,
            Ok(()) => return false,
        };
        if self.issue == next {
            return false;
        }
        self.issue = next;
        true
    }

    fn restore(&mut self) {
        self.current.clone_from(&self.persisted);
    }
}

impl Deref for ConfigState {
    type Target = Config;

    fn deref(&self) -> &Self::Target {
        &self.current
    }
}
