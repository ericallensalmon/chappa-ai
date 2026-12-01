//! Windows probes and the stored password for "Run as".
//!
//! Group membership comes from the local groups the account is in
//! (indirect included), matched by well-known identity so a translated
//! group name still counts. What the account can read is tried for real:
//! the app logs on as the account with its stored password and, on a
//! thread impersonating it, opens each path; only "access denied" counts
//! as unreadable, anything else it could not decide fails the check. The
//! agent itself later runs at low integrity, which can read no more than
//! this medium-integrity probe could.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

use term_core::run_as::{Logon, RunAs, Secret, RELAY_ARG};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_FILE_NOT_FOUND,
    ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::NetworkManagement::NetManagement::{
    NERR_Success, NetApiBufferFree, NetUserGetLocalGroups, LG_INCLUDE_INDIRECT,
    LOCALGROUP_USERS_INFO_0, MAX_PREFERRED_LENGTH,
};
use windows_sys::Win32::Security::Credentials::{
    CredDeleteW, CredFree, CredPackAuthenticationBufferW, CredReadW,
    CredUIPromptForWindowsCredentialsW, CredUnPackAuthenticationBufferW, CredWriteW, CREDENTIALW,
    CREDUIWIN_GENERIC, CREDUI_INFOW, CRED_PACK_GENERIC_CREDENTIALS, CRED_PERSIST_LOCAL_MACHINE,
    CRED_TYPE_GENERIC,
};
use windows_sys::Win32::Security::{
    EqualSid, GetTokenInformation, ImpersonateLoggedOnUser, IsWellKnownSid, LogonUserW,
    LookupAccountNameW, RevertToSelf, SidTypeUser, TokenUser, WinBuiltinAdministratorsSid,
    WinBuiltinBackupOperatorsSid, WinBuiltinHyperVAdminsSid, LOGON32_LOGON_INTERACTIVE,
    LOGON32_PROVIDER_DEFAULT, PSID, SID_NAME_USE, TOKEN_QUERY, TOKEN_USER, WELL_KNOWN_SID_TYPE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
    FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::*;

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn last_error() -> u32 {
    // SAFETY: reads this thread's last error.
    unsafe { GetLastError() }
}

/// The account's identity and kind, `None` when no such account resolves.
fn lookup(name: &str) -> Option<(Vec<u8>, SID_NAME_USE)> {
    let name_w = wide(name);
    let mut sid_len = 0u32;
    let mut dom_len = 0u32;
    let mut kind: SID_NAME_USE = 0;
    // SAFETY: the first call sizes the buffers the second fills.
    unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut sid_len,
            std::ptr::null_mut(),
            &mut dom_len,
            &mut kind,
        );
        if sid_len == 0 {
            return None;
        }
        let mut sid = vec![0u8; sid_len as usize];
        let mut dom = vec![0u16; dom_len.max(1) as usize];
        if LookupAccountNameW(
            std::ptr::null(),
            name_w.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
            dom.as_mut_ptr(),
            &mut dom_len,
            &mut kind,
        ) == 0
        {
            return None;
        }
        Some((sid, kind))
    }
}

/// The identity this app runs as.
fn own_sid() -> Option<Vec<u8>> {
    // SAFETY: plain token queries into a buffer sized by the first call.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let token = OwnedHandle::from_raw_handle(token as RawHandle);
        let mut len = 0u32;
        GetTokenInformation(
            token.as_raw_handle() as HANDLE,
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut len,
        );
        let mut buf = vec![0u8; len as usize];
        if GetTokenInformation(
            token.as_raw_handle() as HANDLE,
            TokenUser,
            buf.as_mut_ptr().cast(),
            len,
            &mut len,
        ) == 0
        {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let sid = user.User.Sid as *const u8;
        let sid_len = windows_sys::Win32::Security::GetLengthSid(user.User.Sid) as usize;
        Some(std::slice::from_raw_parts(sid, sid_len).to_vec())
    }
}

fn same_sid(a: &[u8], b: &[u8]) -> bool {
    // SAFETY: both are complete SIDs owned by the caller.
    unsafe { EqualSid(a.as_ptr() as PSID, b.as_ptr() as PSID) != 0 }
}

/// The local groups the account is in, directly or through another group.
fn local_groups(account: &str) -> Result<Vec<String>, String> {
    let name = wide(account);
    let mut buf: *mut u8 = std::ptr::null_mut();
    let mut read = 0u32;
    let mut total = 0u32;
    // SAFETY: the buffer the call allocates is read for `read` entries and
    // freed below.
    unsafe {
        let rc = NetUserGetLocalGroups(
            std::ptr::null(),
            name.as_ptr(),
            0,
            LG_INCLUDE_INDIRECT,
            &mut buf,
            MAX_PREFERRED_LENGTH,
            &mut read,
            &mut total,
        );
        if rc != NERR_Success {
            if !buf.is_null() {
                NetApiBufferFree(buf.cast());
            }
            return Err(format!("its groups could not be read (error {rc})"));
        }
        let entries =
            std::slice::from_raw_parts(buf as *const LOCALGROUP_USERS_INFO_0, read as usize);
        let names = entries
            .iter()
            .map(|e| {
                let mut len = 0;
                while *e.lgrui0_name.add(len) != 0 {
                    len += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(e.lgrui0_name, len))
            })
            .collect();
        NetApiBufferFree(buf.cast());
        Ok(names)
    }
}

/// Group names as the check knows them: the well-known administrator,
/// backup and hypervisor groups under their English names whatever the
/// system language, everything else as named.
fn canonical(groups: Vec<String>) -> Vec<String> {
    const KNOWN: [(WELL_KNOWN_SID_TYPE, &str); 3] = [
        (WinBuiltinAdministratorsSid, "Administrators"),
        (WinBuiltinHyperVAdminsSid, "Hyper-V Administrators"),
        (WinBuiltinBackupOperatorsSid, "Backup Operators"),
    ];
    groups
        .into_iter()
        .map(|g| {
            let Some((sid, _)) = lookup(&g) else { return g };
            KNOWN
                .iter()
                // SAFETY: `sid` is a complete SID.
                .find(|(kind, _)| unsafe { IsWellKnownSid(sid.as_ptr() as PSID, *kind) } != 0)
                .map(|(_, name)| (*name).to_owned())
                .unwrap_or(g)
        })
        .collect()
}

// ---- the stored password ---------------------------------------------------------

/// The Credential Manager entry for `account`, specific to this app.
fn cred_target(account: &str) -> String {
    format!("chappa-ai/run-as/{}", account.to_lowercase())
}

fn read_password(account: &str) -> Option<Secret> {
    let target = wide(&cred_target(account));
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: the credential the call allocates is copied and freed.
    unsafe {
        if CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred) == 0 {
            return None;
        }
        let c = &*cred;
        let units = std::slice::from_raw_parts(
            c.CredentialBlob as *const u16,
            c.CredentialBlobSize as usize / 2,
        );
        let text = String::from_utf16(units).ok();
        CredFree(cred.cast());
        text.map(Secret::new)
    }
}

fn store_password(account: &str, password: &Secret) -> Result<(), String> {
    let mut target = wide(&cred_target(account));
    let mut user = wide(account);
    let mut blob: Vec<u16> = OsStr::new(password.expose()).encode_wide().collect();
    let cred = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: (blob.len() * 2) as u32,
        CredentialBlob: blob.as_mut_ptr().cast(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: user.as_mut_ptr(),
        ..CREDENTIALW::default()
    };
    // SAFETY: every pointer in `cred` is to a live local buffer.
    let ok = unsafe { CredWriteW(&cred, 0) };
    for c in blob.iter_mut() {
        // SAFETY: an exclusively borrowed element of a live buffer.
        unsafe { std::ptr::write_volatile(c, 0) };
    }
    if ok == 0 {
        return Err(format!(
            "the password could not be stored (error {})",
            last_error()
        ));
    }
    Ok(())
}

/// Remove the stored password for `account` (nothing stored is fine).
pub fn forget_password(account: &str) -> Result<(), String> {
    let target = wide(&cred_target(account));
    // SAFETY: a NUL-terminated local buffer.
    if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        let e = last_error();
        if e != ERROR_NOT_FOUND {
            return Err(format!("the password could not be removed (error {e})"));
        }
    }
    Ok(())
}

/// `DOMAIN\name` → (name, Some(DOMAIN)); a UPN → (it, None); a bare name
/// is local (`.`).
fn split(account: &str) -> (String, Option<String>) {
    if let Some((domain, user)) = account.split_once('\\') {
        (user.to_owned(), Some(domain.to_owned()))
    } else if account.contains('@') {
        (account.to_owned(), None)
    } else {
        (account.to_owned(), Some(".".to_owned()))
    }
}

/// Log on as the account: its token, or the Windows error.
fn logon(account: &str, password: &Secret) -> Result<OwnedHandle, u32> {
    let (user, domain) = split(account);
    let user = wide(&user);
    let domain = domain.map(|d| wide(&d));
    let mut pass: Vec<u16> = wide(password.expose());
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: NUL-terminated local buffers; the token is owned below.
    let ok = unsafe {
        LogonUserW(
            user.as_ptr(),
            domain.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
            pass.as_ptr(),
            LOGON32_LOGON_INTERACTIVE,
            LOGON32_PROVIDER_DEFAULT,
            &mut token,
        )
    };
    let err = last_error();
    for c in pass.iter_mut() {
        // SAFETY: an exclusively borrowed element of a live buffer.
        unsafe { std::ptr::write_volatile(c, 0) };
    }
    if ok == 0 {
        return Err(err);
    }
    // SAFETY: a token handle LogonUserW just returned.
    Ok(unsafe { OwnedHandle::from_raw_handle(token as RawHandle) })
}

/// Try to open `path` with `access` (on an impersonating thread).
fn try_open(path: &Path, access: u32) -> Access {
    let p = wide_path(path);
    // SAFETY: a NUL-terminated local buffer; the handle is closed at once.
    let h = unsafe {
        CreateFileW(
            p.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if h != INVALID_HANDLE_VALUE {
        // SAFETY: a handle this call just opened.
        drop(unsafe { OwnedHandle::from_raw_handle(h as RawHandle) });
        return Access::Allowed;
    }
    match last_error() {
        ERROR_ACCESS_DENIED => Access::Denied,
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Access::Missing,
        e => Access::Unknown(format!("Windows error {e}")),
    }
}

/// Open each path as the account (impersonating it on a thread of its
/// own, so no other work of the app ever runs as the account).
fn open_as(token: &OwnedHandle, paths: Vec<(PathBuf, u32)>) -> Result<Vec<Access>, String> {
    let raw = token.as_raw_handle() as usize;
    std::thread::scope(|s| {
        s.spawn(move || {
            // SAFETY: the token outlives this scoped thread.
            if unsafe { ImpersonateLoggedOnUser(raw as HANDLE) } == 0 {
                return Err(format!(
                    "the app could not act as the account to try its access (error {})",
                    last_error()
                ));
            }
            let out = paths.iter().map(|(p, a)| try_open(p, *a)).collect();
            // SAFETY: ends this thread's impersonation.
            if unsafe { RevertToSelf() } == 0 {
                // A thread that cannot stop impersonating must not live on.
                std::process::abort();
            }
            Ok(out)
        })
        .join()
        .unwrap_or_else(|_| Err("the access probe failed".into()))
    })
}

pub fn gather_and_check(account: &str, probe: &Probe) -> (AccountReport, Option<Launch>) {
    let found = lookup(account).filter(|(_, kind)| *kind == SidTypeUser);
    let mut facts = AccountFacts {
        account: account.to_owned(),
        exists: found.is_some(),
        ..AccountFacts::default()
    };
    if let (Some((sid, _)), Some(me)) = (&found, own_sid()) {
        facts.is_person = same_sid(sid, &me);
    }
    match local_groups(account) {
        Ok(groups) => facts.groups = canonical(groups),
        Err(why) if found.is_some() => {
            // Unknown membership is not "no membership".
            facts.groups = vec!["Administrators".into()];
            facts.launch = Some(LaunchFact::NotReady(why));
        }
        Err(_) => {}
    }
    let relay = std::env::current_exe().ok();
    let password = read_password(account);
    let stored = password.is_some();
    let mut targets: Vec<(Target, PathBuf, u32)> = Vec::new();
    if let Some(home) = person_home() {
        targets.push((Target::Home, home, FILE_LIST_DIRECTORY));
    }
    for dir in &probe.app_folders {
        targets.push((Target::AppFolder, dir.clone(), FILE_LIST_DIRECTORY));
    }
    match &probe.token {
        Some(t) => targets.push((Target::PersonToken, t.clone(), FILE_GENERIC_READ)),
        None => facts.reads.push(ReadFact {
            target: Target::PersonToken,
            path: PathBuf::new(),
            access: Access::Missing,
        }),
    }
    if probe.app_folders.is_empty() {
        facts.reads.push(ReadFact {
            target: Target::AppFolder,
            path: PathBuf::new(),
            access: Access::Missing,
        });
    }
    let unknown = |why: &str| -> Vec<Access> {
        targets
            .iter()
            .map(|_| Access::Unknown(why.to_owned()))
            .collect()
    };
    let mut relay_writable = None;
    let (results, relay_access, launch) = match (&found, &password) {
        (None, _) => (unknown("no such account"), None, None),
        (Some(_), None) => (
            unknown("store the account's password first"),
            Some(Access::Unknown("store the account's password first".into())),
            Some(LaunchFact::NotReady(
                "no password is stored for the account (Settings > Agents > the tool > Store password)"
                    .into(),
            )),
        ),
        (Some(_), Some(pass)) => match logon(account, pass) {
            Err(e) => {
                let why = format!("the stored password does not log on as the account (Windows error {e})");
                (unknown(&why), Some(Access::Unknown(why.clone())), Some(LaunchFact::NotReady(why)))
            }
            Ok(token) => {
                let mut paths: Vec<(PathBuf, u32)> =
                    targets.iter().map(|(_, p, a)| (p.clone(), *a)).collect();
                if let Some(r) = &relay {
                    paths.push((r.clone(), FILE_GENERIC_READ | FILE_GENERIC_EXECUTE));
                    paths.push((r.clone(), FILE_GENERIC_WRITE));
                }
                match open_as(&token, paths) {
                    Ok(mut out) => {
                        let writable = relay.as_ref().and_then(|_| out.pop());
                        relay_writable = writable;
                        let relay_access = relay.as_ref().and_then(|_| out.pop());
                        (out, relay_access, Some(LaunchFact::Ready))
                    }
                    Err(why) => (unknown(&why), Some(Access::Unknown(why.clone())), Some(LaunchFact::NotReady(why))),
                }
            }
        },
    };
    for ((target, path, _), access) in targets.iter().zip(results) {
        facts.reads.push(ReadFact {
            target: *target,
            path: path.clone(),
            access,
        });
    }
    facts.relay_writable = relay_writable;
    facts.relay = relay_access.or(Some(Access::Unknown(
        "the app's program was not found".into(),
    )));
    if facts.launch.is_none() {
        facts.launch = launch;
    }
    let mut report = check(&facts);
    report.password_stored = Some(stored);
    let launch = match (report.passed, password, relay) {
        (true, Some(password), Some(relay)) => Some(Launch::Relay(RunAs {
            logon: Logon::Account {
                account: account.to_owned(),
                password,
            },
            relay,
            relay_args: vec![RELAY_ARG.to_owned()],
            relay_env: Vec::new(),
        })),
        _ => None,
    };
    (report, launch)
}

/// Whether the user name typed in the prompt names `account`.
fn same_account(typed: &str, account: &str) -> bool {
    let bare = |s: &str| {
        let s = s.strip_prefix(".\\").unwrap_or(s);
        s.to_lowercase()
    };
    let typed = bare(typed);
    let account = bare(account);
    typed == account
        || (!account.contains('\\') && typed.rsplit_once('\\').is_some_and(|(_, u)| u == account))
}

/// Ask for the account's password in the Windows credential prompt, check
/// that it logs on, and keep it in Credential Manager. The app has no
/// password field of its own.
pub fn prompt_and_store_password(account: &str, parent: isize) -> Result<(), String> {
    validate_account(account, true)?;
    if lookup(account).filter(|(_, k)| *k == SidTypeUser).is_none() {
        return Err(format!("there is no account \"{account}\" on this machine"));
    }
    let caption = wide("Chappa'Ai: run agents as another account");
    let message = wide(&format!(
        "Enter the password of \"{account}\". It is kept in Windows Credential Manager and used \
         only to start agent tools as that account."
    ));
    let info = CREDUI_INFOW {
        cbSize: std::mem::size_of::<CREDUI_INFOW>() as u32,
        hwndParent: parent as _,
        pszMessageText: message.as_ptr(),
        pszCaptionText: caption.as_ptr(),
        hbmBanner: std::ptr::null_mut(),
    };
    let user_w = wide(account);
    let empty = wide("");
    let mut in_len = 0u32;
    // SAFETY: the first call sizes the buffer the second fills.
    let inbuf = unsafe {
        CredPackAuthenticationBufferW(
            CRED_PACK_GENERIC_CREDENTIALS,
            user_w.as_ptr(),
            empty.as_ptr(),
            std::ptr::null_mut(),
            &mut in_len,
        );
        if last_error() != ERROR_INSUFFICIENT_BUFFER && in_len == 0 {
            Vec::new()
        } else {
            let mut buf = vec![0u8; in_len as usize];
            if CredPackAuthenticationBufferW(
                CRED_PACK_GENERIC_CREDENTIALS,
                user_w.as_ptr(),
                empty.as_ptr(),
                buf.as_mut_ptr(),
                &mut in_len,
            ) == 0
            {
                Vec::new()
            } else {
                buf
            }
        }
    };
    let mut package = 0u32;
    let mut out: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut out_len = 0u32;
    let mut save = 0;
    // SAFETY: every pointer is to a live local; the out buffer is freed
    // below after it is wiped.
    let rc = unsafe {
        CredUIPromptForWindowsCredentialsW(
            &info,
            0,
            &mut package,
            if inbuf.is_empty() {
                std::ptr::null()
            } else {
                inbuf.as_ptr().cast()
            },
            inbuf.len() as u32,
            &mut out,
            &mut out_len,
            &mut save,
            CREDUIWIN_GENERIC,
        )
    };
    if rc == ERROR_CANCELLED {
        return Err("cancelled".into());
    }
    if rc != 0 {
        return Err(format!("the credential prompt failed (error {rc})"));
    }
    let mut user = vec![0u16; 514];
    let mut domain = vec![0u16; 338];
    let mut pass = vec![0u16; 1024];
    let (mut ul, mut dl, mut pl) = (user.len() as u32, domain.len() as u32, pass.len() as u32);
    // SAFETY: the out buffer came from the prompt; the destination
    // buffers are sized by the lengths passed.
    let unpacked = unsafe {
        let ok = CredUnPackAuthenticationBufferW(
            0,
            out,
            out_len,
            user.as_mut_ptr(),
            &mut ul,
            domain.as_mut_ptr(),
            &mut dl,
            pass.as_mut_ptr(),
            &mut pl,
        );
        let bytes = std::slice::from_raw_parts_mut(out as *mut u8, out_len as usize);
        for b in bytes.iter_mut() {
            std::ptr::write_volatile(b, 0);
        }
        CoTaskMemFree(out);
        ok != 0
    };
    let typed = from_wide(&user);
    let password = Secret::new(from_wide(&pass));
    for c in pass.iter_mut() {
        // SAFETY: an exclusively borrowed element of a live buffer.
        unsafe { std::ptr::write_volatile(c, 0) };
    }
    if !unpacked {
        return Err("the credential prompt's answer could not be read".into());
    }
    if !same_account(&typed, account) {
        return Err(format!(
            "the prompt was answered for \"{typed}\", not \"{account}\""
        ));
    }
    if let Err(e) = logon(account, &password) {
        return Err(format!(
            "that password does not log on as \"{account}\" (Windows error {e})"
        ));
    }
    store_password(account, &password)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_name_must_be_the_account() {
        assert!(same_account("agent1", "agent1"));
        assert!(same_account(".\\Agent1", "agent1"));
        assert!(same_account("HOST\\agent1", "agent1"));
        assert!(!same_account("me", "agent1"));
        assert!(!same_account("HOST\\me", "agent1"));
        assert!(!same_account("agent1x", "agent1"));
        assert_eq!(split("HOST\\a"), ("a".into(), Some("HOST".into())));
        assert_eq!(split("a@b.test"), ("a@b.test".into(), None));
        assert_eq!(split("a"), ("a".into(), Some(".".into())));
    }
}
