//! UAC setup for the current user's optional elevated background agent.

use std::io;
use std::os::windows::process::CommandExt as _;
use std::path::PathBuf;
use std::process::Command;

use openlogi_core::brand::{
    WINDOWS_AGENT_STARTUP_KEY, WINDOWS_DISABLE_ELEVATED_AGENT, WINDOWS_ELEVATED_AGENT_VALUE,
    WINDOWS_ENABLE_ELEVATED_AGENT,
};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};

pub(crate) fn enabled() -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(WINDOWS_AGENT_STARTUP_KEY)
        .and_then(|key| key.get_value::<u32, _>(WINDOWS_ELEVATED_AGENT_VALUE))
        .is_ok_and(|value| value == 1)
}

pub(crate) fn available() -> bool {
    agent().is_ok()
}

fn agent() -> io::Result<PathBuf> {
    let receipt = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"Software\OpenLogi", KEY_READ | KEY_WOW64_64KEY)?;
    let directory: PathBuf = PathBuf::from(receipt.get_value::<String, _>("InstallLocation")?);
    if directory.join("OpenLogi.exe").canonicalize()? != std::env::current_exe()?.canonicalize()? {
        return Err(io::Error::other(
            "not running from the machine-wide installation",
        ));
    }
    Ok(directory.join("openlogi-agent.exe"))
}

pub(crate) fn configure(enable: bool) -> io::Result<()> {
    let agent = agent()?;
    let system_root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("missing Windows system path"))?;
    let script = r"
        $ErrorActionPreference = 'Stop'
        $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
        $directory = [IO.Path]::GetDirectoryName($env:OPENLOGI_TASK_EXE)
        $child = Start-Process -FilePath $env:OPENLOGI_TASK_EXE -WorkingDirectory $directory -ArgumentList $env:OPENLOGI_TASK_ACTION,$sid -Verb RunAs -Wait -PassThru
        exit $child.ExitCode
    ";
    let action = if enable {
        WINDOWS_ENABLE_ELEVATED_AGENT
    } else {
        WINDOWS_DISABLE_ELEVATED_AGENT
    };
    let status = Command::new(
        PathBuf::from(system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    )
    .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
    .args(["-NoProfile", "-NonInteractive", "-Command", script])
    .env("OPENLOGI_TASK_EXE", agent)
    .env("OPENLOGI_TASK_ACTION", action)
    .status()?;
    if status.success() && enabled() == enable {
        Ok(())
    } else {
        Err(io::Error::other("elevated startup change did not complete"))
    }
}
