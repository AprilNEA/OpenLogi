use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use openlogi_core::{config::Config, paths};

/// Commands for local configuration files.
#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// Validate a config file without writing it or contacting the agent.
    Check {
        /// Config file to check (defaults to the current profile's config file).
        path: Option<PathBuf>,
    },
}

impl ConfigCmd {
    pub fn run(self) -> Result<()> {
        let Self::Check { path } = self;
        let path = match path {
            Some(path) => path,
            None => paths::config_path()?,
        };
        // ConfigError's display already includes the underlying diagnostic.
        Config::validate_from_path(&path).map_err(anyhow::Error::msg)?;
        println!("Config is valid: {}", path.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, io, path::Path, process::ExitCode, time::Duration};

    use clap::Parser;
    use openlogi_core::{
        config::{ConfigError, SCHEMA_VERSION},
        paths::CONFIG_FILE,
    };

    use crate::Cli;

    async fn check(path: &Path) -> anyhow::Result<ExitCode> {
        let cmd = Cli::try_parse_from([
            "openlogi".as_ref(),
            "config".as_ref(),
            "check".as_ref(),
            path.as_os_str(),
        ])
        .unwrap()
        .cmd
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), cmd.run())
            .await
            .expect("config check should finish within five seconds")
    }

    #[tokio::test]
    async fn config_check_accepts_current_and_older_files_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);
        for version in [SCHEMA_VERSION, 1] {
            let source = format!("# Preserve this comment\nschema_version = {version}\n");
            fs::write(&path, &source).unwrap();

            assert_eq!(check(&path).await.unwrap(), ExitCode::SUCCESS);
            assert_eq!(fs::read_to_string(&path).unwrap(), source);
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }

    #[tokio::test]
    async fn config_check_reports_syntax_and_field_type_errors_with_locations() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);
        for (body, location) in [
            ("[devices.mouse", "line 2, column"),
            (
                "[devices.mouse.action_ring.default.slots]\nRight = \"Redo\"\n",
                "line 3, column",
            ),
        ] {
            let source = format!("schema_version = {SCHEMA_VERSION}\n{body}");
            fs::write(&path, &source).unwrap();

            let error = check(&path).await.unwrap_err();
            assert!(matches!(
                error.downcast_ref(),
                Some(ConfigError::Parse { .. })
            ));
            assert!(error.to_string().contains(location), "{error}");
        }
    }

    #[tokio::test]
    async fn config_check_reports_schema_and_alias_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE);
        fs::write(&path, format!("schema_version = {}\n", SCHEMA_VERSION + 1)).unwrap();
        assert!(matches!(
            check(&path).await.unwrap_err().downcast_ref(),
            Some(ConfigError::UnsupportedSchemaVersion { .. })
        ));

        fs::write(
            &path,
            format!("schema_version = {SCHEMA_VERSION}\n[devices.mouse.per_app_bindings.\"app:editor\"]\nBack = \"Undo\"\n"),
        )
        .unwrap();
        assert!(matches!(
            check(&path).await.unwrap_err().downcast_ref(),
            Some(ConfigError::UndefinedAppAlias { .. })
        ));
    }

    #[tokio::test]
    async fn config_check_reports_a_missing_file_without_creating_it() {
        let dir = tempfile::tempdir().unwrap();

        let error = check(&dir.path().join(CONFIG_FILE)).await.unwrap_err();
        assert!(matches!(
            error.downcast_ref(),
            Some(ConfigError::Read { source, .. }) if source.kind() == io::ErrorKind::NotFound
        ));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
