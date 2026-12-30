//! Live configuration, persistence, and rollback state.

use std::ops::Deref;

use openlogi_core::config::{Config, ConfigFile, ConfigRevision};
use tracing::warn;

/// Where [`super::AppState`] may persist configuration mutations.
///
/// Runtime state uses [`Self::UserFile`]. Tests opt into
/// [`Self::MemoryOnly`] so realistic device fixtures can never modify the
/// developer's actual `config.toml`.
#[derive(Debug, Clone)]
pub enum ConfigPersistence {
    /// Persist through the tracked user file, preserving comments and refusing
    /// to overwrite edits made after startup.
    UserFile(ConfigFile),
    /// A load error made the config unsafe to write for this process lifetime.
    ReadOnly(String),
    /// Keep changes in the in-memory [`Config`] only.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "test-only persistence boundary")
    )]
    MemoryOnly,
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
    /// The revision of `config.toml` the agent last reported it loaded, or
    /// `None` before its first report.
    agent_revision: Option<ConfigRevision>,
    /// Changes to the live config, including in-memory edits and external reloads.
    generation: u64,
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
            agent_revision: None,
            generation: 0,
        }
    }

    pub(super) fn issue(&self) -> Option<&str> {
        self.issue.as_ref().map(ConfigIssue::message)
    }

    pub(super) fn should_reload_agent(&self) -> bool {
        self.issue.is_none() && matches!(&self.persistence, ConfigPersistence::UserFile(_))
    }

    /// The revision of `config.toml` as this process last loaded or saved
    /// it. Without a user file there is no such file, so the revision matches
    /// no file the agent reads.
    pub(super) fn revision(&self) -> ConfigRevision {
        match &self.persistence {
            ConfigPersistence::UserFile(file) => file.revision(),
            ConfigPersistence::ReadOnly(_) | ConfigPersistence::MemoryOnly => {
                ConfigRevision::default()
            }
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    fn advance_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Whether another writer saved `config.toml` since this process last
    /// loaded or saved it, asked when the agent reports it loaded the file
    /// at `reported`.
    ///
    /// The report only says when to look. A report the agent made before,
    /// or of this process's own revision, needs no look. Any other is read
    /// from the file, which answers: the agent may only be behind, still at
    /// an earlier save of this process, and then the file is unchanged. A
    /// report whose file could not be read is looked at again with the next.
    pub(super) fn saved_elsewhere(&mut self, reported: ConfigRevision) -> bool {
        if self.agent_revision == Some(reported) || reported == self.revision() {
            self.agent_revision = Some(reported);
            return false;
        }
        let ConfigPersistence::UserFile(file) = &self.persistence else {
            return false;
        };
        match file.reload() {
            Ok((_, on_disk)) => {
                self.agent_revision = Some(reported);
                on_disk.revision() != file.revision()
            }
            Err(error) => {
                warn!(%error, "could not read config.toml the agent reloaded");
                false
            }
        }
    }

    pub(super) fn is_writable(&self) -> bool {
        !matches!(self.persistence, ConfigPersistence::ReadOnly(_))
    }

    /// Scope an uncommitted edit to this rollback boundary. Runtime callers
    /// must follow it with the appropriate `AppState` persistence path; startup
    /// migration and tests are the only intentional in-memory-only callers.
    pub(super) fn edit<R>(&mut self, edit: impl FnOnce(&mut Config) -> R) -> R {
        let previous = self.current.clone();
        let result = edit(&mut self.current);
        if !self.current.same_persisted_content(&previous) {
            self.advance_generation();
        }
        result
    }

    /// Route adoption and identity reconciliation report their own changes.
    /// Trust that result rather than cloning the live config on every snapshot.
    pub(super) fn reconcile_inventory(
        &mut self,
        reconcile: impl FnOnce(&mut Config) -> bool,
    ) -> bool {
        let changed = reconcile(&mut self.current);
        if changed {
            self.advance_generation();
        }
        changed
    }

    /// Persist the live revision, restoring the last persisted one on failure.
    pub(super) fn persist(&mut self, what: &str) -> bool {
        let result = match &mut self.persistence {
            ConfigPersistence::UserFile(file) => file.save(&self.current),
            ConfigPersistence::ReadOnly(_) => {
                self.restore();
                return false;
            }
            ConfigPersistence::MemoryOnly => Ok(()),
        };
        if let Err(error) = result {
            warn!(error = %error, what, "could not persist to config.toml");
            self.issue = Some(ConfigIssue::Persistence(error.to_string()));
            self.restore();
            return false;
        }
        self.persisted.clone_from(&self.current);
        if matches!(&self.issue, Some(ConfigIssue::Persistence(_))) {
            self.issue = None;
        }
        true
    }

    /// Persist a recoverable feature transaction without replacing the whole
    /// window with [`ConfigIssue`]. On failure the live config is restored to
    /// the last persisted revision and the caller retains its recovery token.
    pub(super) fn persist_feature(&mut self, what: &str) -> Result<(), String> {
        let result = match &mut self.persistence {
            ConfigPersistence::UserFile(file) => file.save(&self.current),
            ConfigPersistence::ReadOnly(error) => {
                let error = error.clone();
                self.restore();
                return Err(error);
            }
            ConfigPersistence::MemoryOnly => Ok(()),
        };
        if let Err(error) = result {
            warn!(error = %error, what, "could not persist feature transaction");
            self.restore();
            return Err(error.to_string());
        }
        self.persisted.clone_from(&self.current);
        Ok(())
    }

    /// Refresh the tracked source revision for feature-local conflict retry.
    pub(super) fn refresh_feature(&mut self) -> Result<(), String> {
        let result = match &self.persistence {
            ConfigPersistence::UserFile(file) => {
                let (config, file) = file.reload().map_err(|error| error.to_string())?;
                self.current = config.clone();
                self.persisted = config;
                self.persistence = ConfigPersistence::UserFile(file);
                Ok(())
            }
            ConfigPersistence::ReadOnly(error) => Err(error.clone()),
            ConfigPersistence::MemoryOnly => {
                self.current.clone_from(&self.persisted);
                Ok(())
            }
        };
        if result.is_ok() {
            self.advance_generation();
        }
        result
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
        self.advance_generation();
    }
}

impl Deref for ConfigState {
    type Target = Config;

    fn deref(&self) -> &Self::Target {
        &self.current
    }
}
