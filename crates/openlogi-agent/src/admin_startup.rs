//! Routes a normal agent launch to the current user's elevated scheduled task.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::process::ExitCode;

use openlogi_core::brand::{
    WINDOWS_AGENT_STARTUP_KEY, WINDOWS_DISABLE_ELEVATED_AGENT, WINDOWS_ELEVATED_AGENT_VALUE,
    WINDOWS_ENABLE_ELEVATED_AGENT,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramFiles, IsUserAnAdmin, SHGetKnownFolderPath};
use winreg::RegKey;
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};

const TASK_ENTRY: &str = "--scheduled-elevated-agent";

const CONTEXT: &str = r"
    $ErrorActionPreference = 'Stop'
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $sid = $identity.User.Value
    $taskName = 'OpenLogi Elevated Agent ' + $sid
    $scheduler = New-Object -ComObject Schedule.Service
    $scheduler.Connect()
    $root = $scheduler.GetFolder('\')
";

const REGISTER: &str = r"
    $definition = $scheduler.NewTask(0)
    $definition.Principal.UserId = $sid
    $definition.Principal.LogonType = 3
    $definition.Principal.RunLevel = 1
    $definition.Settings.ExecutionTimeLimit = 'PT0S'
    $definition.Settings.DisallowStartIfOnBatteries = $false
    $definition.Settings.StopIfGoingOnBatteries = $false
    $definition.Settings.MultipleInstances = 2
    $action = $definition.Actions.Create(0)
    $action.Path = $env:OPENLOGI_TASK_EXE
    $action.Arguments = '--scheduled-elevated-agent'
    $action.WorkingDirectory = [IO.Path]::GetDirectoryName($action.Path)
    $access = 'O:BAG:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGX;;;' + $sid + ')'
    $root.RegisterTaskDefinition($taskName, $definition, 22, $sid, $null, 3, $access) | Out-Null
";

const REMOVE: &str = r"
    if ($root.GetTasks(1) | Where-Object Name -eq $taskName) {
        $root.DeleteTask($taskName, 0)
    }
";

pub(crate) enum Startup {
    Exit(ExitCode),
    Ordinary,
    Fallback(io::Error),
}

impl Startup {
    fn from_task(result: io::Result<()>) -> Self {
        match result {
            Ok(()) => Self::Exit(ExitCode::SUCCESS),
            Err(error) => Self::Fallback(error),
        }
    }

    /// Only the long-lived agent opens log files. Report handoff errors after
    /// the tracing subscriber exists and before trying the singleton lock.
    pub(crate) fn initialize(
        self,
        init: impl FnOnce(),
        report: impl FnOnce(io::Error),
    ) -> Option<ExitCode> {
        if let Self::Exit(code) = self {
            return Some(code);
        }
        init();
        if let Self::Fallback(error) = self {
            report(error);
        }
        None
    }
}

pub(crate) fn dispatch() -> Startup {
    let mut arguments = std::env::args().skip(1);
    match arguments.next().as_deref() {
        Some(action @ (WINDOWS_ENABLE_ELEVATED_AGENT | WINDOWS_DISABLE_ELEVATED_AGENT)) => {
            let enabled = action == WINDOWS_ENABLE_ELEVATED_AGENT;
            let result = arguments
                .next()
                .ok_or_else(|| io::Error::other("missing task owner"))
                .and_then(|sid| configure(enabled, &sid));
            Startup::Exit(if result.is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Some(TASK_ENTRY) if !is_administrator() || protected_agent().is_err() => {
            Startup::Exit(ExitCode::FAILURE)
        }
        None if enabled() && !is_administrator() => Startup::from_task(launch_task()),
        _ => Startup::Ordinary,
    }
}

fn enabled() -> bool {
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(WINDOWS_AGENT_STARTUP_KEY)
        .and_then(|key| key.get_value::<u32, _>(WINDOWS_ELEVATED_AGENT_VALUE))
        .is_ok_and(|value| value == 1)
}

fn configure(enabled: bool, sid: &str) -> io::Result<()> {
    if !is_administrator() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "administrator approval required",
        ));
    }
    let exe = protected_agent()?;
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(WINDOWS_AGENT_STARTUP_KEY)?;
    let action = if enabled { REGISTER } else { REMOVE };
    let script = format!(
        "if ($sid -ne $env:OPENLOGI_TASK_OWNER) {{ throw 'Different Windows account' }}\n{action}"
    );
    let mut command = powershell(&script)?;
    command
        .env("OPENLOGI_TASK_OWNER", sid)
        .env("OPENLOGI_TASK_EXE", exe);
    run(&mut command)?;
    key.set_value(WINDOWS_ELEVATED_AGENT_VALUE, &u32::from(enabled))
}

fn launch_task() -> io::Result<()> {
    let exe = protected_agent()?;
    let mut command = powershell(
        r"
        $task = $root.GetTask($taskName)
        $actions = $task.Definition.Actions
        if ($actions.Count -ne 1 -or $actions.Item(1).Path -ne $env:OPENLOGI_TASK_EXE -or
            $actions.Item(1).Arguments -ne '--scheduled-elevated-agent') {
            throw 'Unexpected OpenLogi task action'
        }
        $task.RunEx($null, 4, [Diagnostics.Process]::GetCurrentProcess().SessionId, $null) | Out-Null
        ",
    )?;
    command.env("OPENLOGI_TASK_EXE", exe);
    run(&mut command)
}

fn protected_agent() -> io::Result<PathBuf> {
    let receipt = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(r"Software\OpenLogi", KEY_READ | KEY_WOW64_64KEY)?;
    let directory: String = receipt.get_value("InstallLocation")?;
    let expected = protected_program_files()?.join(r"OpenLogi\openlogi-agent.exe");
    let current = std::env::current_exe()?;
    if current.canonicalize()? != expected
        || Path::new(&directory)
            .join("openlogi-agent.exe")
            .canonicalize()?
            != expected
    {
        return Err(io::Error::other(
            "agent does not match the machine-wide installation",
        ));
    }
    Ok(current)
}

#[expect(
    unsafe_code,
    reason = "Windows supplies the administrator-token status"
)]
fn is_administrator() -> bool {
    // SAFETY: this query has no arguments and reports the current effective token.
    unsafe { IsUserAnAdmin() != 0 }
}

#[expect(
    unsafe_code,
    reason = "Windows supplies the canonical Program Files location"
)]
fn protected_program_files() -> io::Result<PathBuf> {
    let mut path = std::ptr::null_mut();
    // SAFETY: path is writable and receives a COM task allocator string on success.
    let result = unsafe {
        SHGetKnownFolderPath(
            &FOLDERID_ProgramFiles,
            0,
            std::ptr::null_mut(),
            &raw mut path,
        )
    };
    if result < 0 || path.is_null() {
        return Err(io::Error::other(format!(
            "could not locate Program Files: {result:#x}"
        )));
    }
    // SAFETY: path is a non-null Windows string terminated by a NUL.
    let result = unsafe {
        let directory = PathBuf::from(widestring::U16CStr::from_ptr_str(path).to_os_string());
        CoTaskMemFree(path.cast());
        directory
    };
    result.canonicalize()
}

#[expect(
    unsafe_code,
    reason = "GetSystemDirectoryW resolves the system PowerShell path"
)]
fn powershell(script: &str) -> io::Result<Command> {
    let mut buffer = [0u16; 260];
    // SAFETY: the buffer contains 260 writable UTF-16 units.
    let count = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), 260) } as usize;
    if count == 0 || count >= buffer.len() {
        return Err(io::Error::other("could not resolve the system directory"));
    }
    let system = PathBuf::from(OsString::from_wide(&buffer[..count]));
    let mut command = Command::new(system.join(r"WindowsPowerShell\v1.0\powershell.exe"));
    command
        .current_dir(system)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(format!("{CONTEXT}\n{script}"));
    Ok(command)
}

fn run(command: &mut Command) -> io::Result<()> {
    let output = command.output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn elevated_startup_fallback_reports_failure() {
        let log = std::cell::RefCell::new(Vec::new());
        let startup = Startup::from_task(Err(io::Error::other("missing task")));
        assert!(
            startup
                .initialize(
                    || log.borrow_mut().push("init".to_owned()),
                    |error| log.borrow_mut().push(error.to_string()),
                )
                .is_none()
        );
        assert_eq!(*log.borrow(), ["init", "missing task"]);
    }
}
