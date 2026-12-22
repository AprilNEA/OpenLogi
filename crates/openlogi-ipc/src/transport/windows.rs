//! Windows pipe access for the same user at normal and elevated integrity.

use std::io;
use std::mem::size_of_val;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::ptr::null_mut;

use interprocess::local_socket::ListenerOptions;
use interprocess::os::windows::local_socket::ListenerOptionsExt as _;
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use tokio::net::windows::named_pipe::NamedPipeClient;
use widestring::U16CString;
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, INVALID_HANDLE_VALUE, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::IsUserAnAdmin;

// FILE_APPEND_DATA aliases FILE_CREATE_PIPE_INSTANCE, so omit it for clients.
const CLIENT_ACCESS: u32 = FILE_GENERIC_READ | FILE_WRITE_ATTRIBUTES | FILE_WRITE_DATA;

#[expect(unsafe_code, reason = "Windows supplies the administrator status")]
pub(super) fn listener_security(options: ListenerOptions<'_>) -> io::Result<ListenerOptions<'_>> {
    // SAFETY: this query has no arguments and does not modify the token.
    if unsafe { IsUserAnAdmin() } == 0 {
        return Ok(options);
    }
    let sid = current_user_sid()?;
    let descriptor = U16CString::from_str(format!(
        "O:BAG:BAD:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;{CLIENT_ACCESS:#x};;;{sid})S:(ML;;NW;;;ME)"
    ))
    .map_err(io::Error::other)?;
    Ok(options.security_descriptor(SecurityDescriptor::deserialize(&descriptor)?))
}

#[expect(
    unsafe_code,
    reason = "open the pipe with restricted rights and identification-only impersonation"
)]
pub(super) async fn connect(path: &str) -> io::Result<NamedPipeClient> {
    let path = U16CString::from_str(path).map_err(io::Error::other)?;
    loop {
        // SAFETY: path is NUL terminated and the last argument is an optional
        // null template handle. The returned client handle is overlapped.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                CLIENT_ACCESS,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            // SAFETY: CreateFileW returned a new overlapped pipe client.
            return unsafe { NamedPipeClient::from_raw_handle(handle) };
        }
        let error = io::Error::last_os_error();
        if error
            .raw_os_error()
            .and_then(|code| u32::try_from(code).ok())
            != Some(ERROR_PIPE_BUSY)
        {
            return Err(error);
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[expect(
    unsafe_code,
    reason = "the pipe's access descriptor uses the current Windows token's SID"
)]
fn current_user_sid() -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: the process pseudo-handle is valid and token is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken returned a new owned handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // TOKEN_USER followed by the SID, which is at most SECURITY_MAX_SID_SIZE.
    let mut buffer = [0usize; 32];
    let mut written = 0;
    let capacity = u32::try_from(size_of_val(&buffer)).map_err(io::Error::other)?;
    // SAFETY: buffer is pointer-aligned and has capacity writable bytes.
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            capacity,
            &raw mut written,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut text = null_mut();
    // SAFETY: GetTokenInformation filled a TOKEN_USER and its referenced SID in buffer.
    if unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &raw mut text)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful conversion returns a NUL-terminated allocation
    // owned by LocalAlloc. Create an owned String before releasing it.
    unsafe {
        let sid = widestring::U16CStr::from_ptr_str(text).to_string_lossy();
        LocalFree(text.cast());
        Ok(sid)
    }
}

#[cfg(test)]
mod tests {
    use interprocess::local_socket::tokio::prelude::*;
    use interprocess::local_socket::{GenericNamespaced, ToNsName};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    #[tokio::test]
    async fn pipe_accepts_reads_and_writes_from_the_current_user() {
        tokio::time::timeout(std::time::Duration::from_secs(5), exchange())
            .await
            .expect("pipe_accepts_reads_and_writes_from_the_current_user timed out");
    }

    async fn exchange() {
        let pipe_name = format!("openlogi-test-same-user-{}", std::process::id());
        let name = pipe_name
            .as_str()
            .to_ns_name::<GenericNamespaced>()
            .expect("valid pipe name");
        let listener = listener_security(ListenerOptions::new().name(name))
            .expect("token security descriptor")
            .create_tokio()
            .expect("created named pipe");
        let mut client = connect(&format!(r"\\.\pipe\{pipe_name}"))
            .await
            .expect("client connected");
        let mut peer = listener.accept().await.expect("server accepted connection");
        client
            .write_u8(42)
            .await
            .expect("client can write to the pipe");
        assert_eq!(peer.read_u8().await.expect("server can read"), 42);
        peer.write_u8(7).await.expect("server can write");
        assert_eq!(client.read_u8().await.expect("client can read"), 7);
    }
}
