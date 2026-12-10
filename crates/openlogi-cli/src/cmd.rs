use std::process::ExitCode;

use anyhow::Result;
use clap::Subcommand;

pub mod api;
pub mod assets;
pub mod backlight;
pub mod camera;
pub mod diag;
pub mod fixture;
#[cfg(target_os = "linux")]
pub mod gnome_extension;
#[cfg(target_os = "macos")]
mod input_monitoring;
pub mod light;
pub mod list;
pub mod snapshot;

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Versioned JSON automation through the running agent (no hardware fallback).
    Api(api::ApiArgs),
    /// List connected Logitech HID++ devices.
    List(list::ListArgs),
    /// Read or persistently set the keyboard backlight (HID++ 0x1982).
    Backlight(backlight::BacklightArgs),
    /// Capture one frame from a Logitech webcam to a PNG.
    Snapshot(snapshot::SnapshotArgs),
    /// Read or write device-level UVC image controls on a webcam.
    Camera(camera::CameraArgs),
    /// Manage assets fetched from OpenLogi's asset mirrors.
    #[command(subcommand)]
    Assets(assets::AssetsCmd),
    /// Real-device round-trip smoke tests against the HID++ write path.
    #[command(subcommand)]
    Diag(diag::DiagCmd),
    /// Record and validate privacy-safe device fixtures.
    #[command(subcommand)]
    Fixture(fixture::FixtureCmd),
    /// Inspect and control standalone Logitech lights.
    #[command(subcommand)]
    Light(light::LightCmd),
    /// Check or enable the GNOME Shell extension that per-app profiles need on Wayland.
    #[cfg(target_os = "linux")]
    #[command(subcommand)]
    GnomeExtension(gnome_extension::GnomeExtensionCmd),
}

impl Command {
    /// Dispatch the parsed subcommand and report the process exit status.
    ///
    /// `list` distinguishes nothing connected; `api` emits its own JSON errors.
    /// Other subcommands either succeed or fail outright.
    pub async fn run(self) -> Result<ExitCode> {
        match self {
            Self::Api(command) => return api::run(command).await,
            Self::List(args) => return list::run(args).await,
            Self::Backlight(args) => backlight::run(args).await?,
            // Camera capture is blocking AVFoundation — no need for the async runtime.
            Self::Snapshot(args) => snapshot::run(args)?,
            // UVC control transfers are blocking IOKit — no async runtime needed.
            Self::Camera(args) => camera::run(args)?,
            // `assets sync` is blocking HTTP — no need for the async runtime.
            Self::Assets(cmd) => cmd.run()?,
            Self::Diag(cmd) => cmd.run().await?,
            Self::Fixture(cmd) => cmd.run().await?,
            Self::Light(cmd) => cmd.run().await?,
            // Blocking gsettings and D-Bus calls — no async runtime needed.
            #[cfg(target_os = "linux")]
            Self::GnomeExtension(cmd) => cmd.run()?,
        }
        Ok(ExitCode::SUCCESS)
    }
}
