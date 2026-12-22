//! Start the desktop with the user's standard token, even from a high-integrity tray.
use std::io;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use widestring::U16CString;
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_LINKED_TOKEN, TOKEN_QUERY, TokenElevation,
    TokenLinkedToken,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessWithTokenW, GetCurrentProcess, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW,
};

trait Session {
    type Token;
    fn elevated(&self, token: &Self::Token) -> io::Result<bool>;
    fn linked(&self, token: &Self::Token) -> io::Result<Self::Token>;
    fn spawn(&self, token: Option<&Self::Token>) -> io::Result<()>;
}

fn launch<S: Session>(session: &S, current: &S::Token) -> io::Result<()> {
    if !session.elevated(current)? {
        return session.spawn(None);
    }
    // Use the same user's split UAC token. Never fall back to inheriting
    // administrator rights if UAC is disabled or any lookup fails.
    let limited = session.linked(current)?;
    if session.elevated(&limited)? {
        return Err(io::Error::other("no unelevated desktop token"));
    }
    session.spawn(Some(&limited))
}

pub(super) fn desktop(gui: &Path) -> io::Result<()> {
    let mut token = null_mut();
    // SAFETY: The pseudo-handle is valid and the output pointer is writable.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: OpenProcessToken transferred ownership on success.
    let current = unsafe { OwnedHandle::from_raw_handle(token) };
    launch(&Desktop(gui), &current)
}

struct Desktop<'a>(&'a Path);

impl Session for Desktop<'_> {
    type Token = OwnedHandle;

    fn elevated(&self, token: &OwnedHandle) -> io::Result<bool> {
        let mut value = TOKEN_ELEVATION::default();
        let mut written = 0;
        // SAFETY: The borrowed handle is live and the buffer matches TokenElevation.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenElevation,
                (&raw mut value).cast(),
                u32::try_from(size_of::<TOKEN_ELEVATION>()).map_err(io::Error::other)?,
                &raw mut written,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(value.TokenIsElevated != 0)
    }

    fn linked(&self, token: &OwnedHandle) -> io::Result<OwnedHandle> {
        let mut value = TOKEN_LINKED_TOKEN::default();
        let mut written = 0;
        // SAFETY: The borrowed handle is live and the output matches TokenLinkedToken.
        if unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TokenLinkedToken,
                (&raw mut value).cast(),
                u32::try_from(size_of::<TOKEN_LINKED_TOKEN>()).map_err(io::Error::other)?,
                &raw mut written,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: TokenLinkedToken gives the caller a new owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(value.LinkedToken) })
    }

    fn spawn(&self, token: Option<&OwnedHandle>) -> io::Result<()> {
        let Some(token) = token else {
            return std::process::Command::new(self.0).spawn().map(drop);
        };
        let application = U16CString::from_os_str(self.0).map_err(io::Error::other)?;
        let startup = STARTUPINFOW {
            cb: u32::try_from(size_of::<STARTUPINFOW>()).map_err(io::Error::other)?,
            ..Default::default()
        };
        let mut child = PROCESS_INFORMATION::default();
        // SAFETY: The checked token and absolute application path stay live.
        // Windows supplies the token's environment and uses the image as argv[0].
        if unsafe {
            CreateProcessWithTokenW(
                token.as_raw_handle(),
                0,
                application.as_ptr(),
                null_mut(),
                0,
                null(),
                null(),
                &raw const startup,
                &raw mut child,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The successful launch returns two independent handles to close.
        unsafe {
            drop(OwnedHandle::from_raw_handle(child.hThread));
            drop(OwnedHandle::from_raw_handle(child.hProcess));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn tray_launch_preserves_medium_integrity() {
        struct Fake {
            linked: Option<bool>,
            launches: RefCell<Vec<Option<bool>>>,
        }
        impl Session for Fake {
            type Token = bool;
            fn elevated(&self, token: &bool) -> io::Result<bool> {
                Ok(*token)
            }
            fn linked(&self, _: &bool) -> io::Result<bool> {
                self.linked
                    .ok_or_else(|| io::Error::other("no linked token"))
            }
            fn spawn(&self, token: Option<&bool>) -> io::Result<()> {
                self.launches.borrow_mut().push(token.copied());
                Ok(())
            }
        }
        let mut session = Fake {
            linked: Some(false),
            launches: RefCell::default(),
        };
        launch(&session, &false).unwrap();
        launch(&session, &true).unwrap();
        for invalid in [None, Some(true)] {
            session.linked = invalid;
            assert!(launch(&session, &true).is_err());
        }
        assert_eq!(*session.launches.borrow(), [None, Some(false)]);
    }
}
