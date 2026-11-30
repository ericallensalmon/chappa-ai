//! The machine-wide policy an administrator writes to turn the
//! physical-confirmation gate off for a machine (one with no security key
//! and no built-in authenticator, for instance).
//!
//! It is honoured only when nothing the current user can do could have
//! produced it: the file and every folder above it are owned by root (Unix)
//! or by Administrators / SYSTEM / TrustedInstaller (Windows), and the
//! current user can neither write the file nor replace it or a folder on
//! its path. Anything an agent running as the person can write — the app's
//! config, data, gate store, a file in the user's profile — therefore can
//! never make the gate read "unprotected". It is read every time the gate's
//! state is read; nothing is cached.
//!
//! Where it lives (each the platform's place for machine-wide settings that
//! only an administrator can write):
//! - Linux: `/etc/chappa-ai/gate-policy`
//! - macOS: `/Library/Application Support/Chappa AI/gate-policy`
//! - Windows: `%ProgramData%\Chappa AI\gate-policy`
//!
//! Format: text; blank lines and `#` comments are ignored; the only other
//! line allowed is `unprotected = true`. Anything else — another line, a
//! typo, a file over 4 KiB, unreadable bytes — means "not unprotected".

use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// What the ownership check found for one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Facts {
    /// Owned by root / Administrators / SYSTEM / TrustedInstaller.
    pub admin_owned: bool,
    /// The current user can change its content (write, append, add files).
    pub user_can_write: bool,
    /// The current user can delete, rename or re-permission it (or, for a
    /// folder, delete what is in it).
    pub user_can_replace: bool,
    /// A symbolic link (or another reparse point) rather than the thing.
    pub is_link: bool,
}

/// Where an ownership answer comes from: the file system (the real check),
/// or a test's stand-in, since tests cannot create root-owned files.
pub trait OwnershipCheck {
    fn facts(&self, path: &Path) -> io::Result<Facts>;
}

/// The real check.
pub struct SystemCheck;

/// The verdict on a policy file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// No policy file.
    Absent,
    /// A policy file that does not count, and why.
    Ignored(String),
    /// An administrator turned the gate off for this machine.
    Unprotected,
}

/// Whether the content says `unprotected = true` and nothing else.
pub fn parse(content: &str) -> bool {
    let mut lines = content
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    let ok = matches!(
        lines.next().and_then(|l| l.split_once('=')),
        Some((k, v)) if k.trim() == "unprotected" && v.trim() == "true"
    );
    ok && lines.next().is_none()
}

/// What each path on the way must satisfy: the file itself and its folder
/// may be neither written nor replaced; a folder further up must not let
/// the user replace what is below it.
pub fn decide(file: &Facts, folder: &Facts, ancestors: &[Facts]) -> Result<(), String> {
    if file.is_link || folder.is_link {
        return Err("the policy file or its folder is a link".into());
    }
    if !file.admin_owned || !folder.admin_owned || ancestors.iter().any(|f| !f.admin_owned) {
        return Err("the policy file or a folder above it is not owned by an administrator".into());
    }
    if file.user_can_write || file.user_can_replace {
        return Err("the current user can change the policy file".into());
    }
    if folder.user_can_write || folder.user_can_replace {
        return Err("the current user can change the policy file's folder".into());
    }
    if ancestors.iter().any(|f| f.user_can_replace) {
        return Err("the current user can replace a folder above the policy file".into());
    }
    Ok(())
}

/// Read and judge the policy at `path` through `check`.
pub fn read_policy(path: &Path, check: &dyn OwnershipCheck) -> Verdict {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Verdict::Absent,
        Err(e) => return Verdict::Ignored(format!("cannot read the policy file: {e}")),
        Ok(_) => {}
    }
    let judged = (|| -> Result<(), String> {
        let facts = |p: &Path| check.facts(p).map_err(|e| format!("{}: {e}", p.display()));
        let file = facts(path)?;
        let folder_path = path.parent().ok_or("the policy file has no folder")?;
        let folder = facts(folder_path)?;
        let mut ancestors = Vec::new();
        let mut up = folder_path.parent();
        while let Some(p) = up {
            if p.as_os_str().is_empty() {
                break;
            }
            ancestors.push(facts(p)?);
            up = p.parent();
        }
        decide(&file, &folder, &ancestors)
    })();
    if let Err(why) = judged {
        return Verdict::Ignored(why);
    }
    let mut text = String::new();
    let read =
        std::fs::File::open(path).and_then(|f| f.take(4097).read_to_string(&mut text).map(|_| ()));
    if read.is_err() || text.len() > 4096 {
        return Verdict::Ignored("the policy file cannot be read as short text".into());
    }
    if parse(&text) {
        Verdict::Unprotected
    } else {
        Verdict::Ignored("the policy file does not say `unprotected = true`".into())
    }
}

/// This platform's policy file.
pub fn machine_policy_path() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        Some(PathBuf::from("/etc/chappa-ai/gate-policy"))
    } else if cfg!(target_os = "macos") {
        Some(PathBuf::from(
            "/Library/Application Support/Chappa AI/gate-policy",
        ))
    } else if cfg!(windows) {
        // The variable only says where to look: a folder an ordinary user
        // made never passes the ownership check.
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Some(base.join("Chappa AI").join("gate-policy"))
    } else {
        None
    }
}

/// The administrator's command that writes the policy on this platform:
/// shown to the person, never run by the app.
pub fn admin_command() -> &'static str {
    if cfg!(target_os = "linux") {
        "sudo install -d -o root -g root -m 755 /etc/chappa-ai && echo 'unprotected = true' | sudo tee /etc/chappa-ai/gate-policy >/dev/null && sudo chown root:root /etc/chappa-ai/gate-policy && sudo chmod 644 /etc/chappa-ai/gate-policy"
    } else if cfg!(target_os = "macos") {
        "sudo mkdir -p '/Library/Application Support/Chappa AI' && echo 'unprotected = true' | sudo tee '/Library/Application Support/Chappa AI/gate-policy' >/dev/null && sudo chown -R root:wheel '/Library/Application Support/Chappa AI' && sudo chmod 755 '/Library/Application Support/Chappa AI' && sudo chmod 644 '/Library/Application Support/Chappa AI/gate-policy'"
    } else if cfg!(windows) {
        // In an elevated PowerShell. The folder keeps no inherited entries:
        // Administrators and SYSTEM full control, Users read only.
        "$d = Join-Path $env:ProgramData 'Chappa AI'; New-Item -ItemType Directory -Force $d | Out-Null; icacls $d /inheritance:r /grant:r '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null; Set-Content -Path (Join-Path $d 'gate-policy') -Value 'unprotected = true' -Encoding ascii"
    } else {
        ""
    }
}

/// Whether an administrator turned the gate off for this machine.
pub fn machine_unprotected() -> bool {
    machine_policy_path().is_some_and(|p| read_policy(&p, &SystemCheck) == Verdict::Unprotected)
}

// ---- The real check ---------------------------------------------------------

/// Unix: root-owned, and no group or other write bit (with those, someone
/// other than root — possibly the current user — could change it or what
/// is in it). Pure over the metadata.
pub fn unix_facts(uid: u32, mode: u32, is_link: bool) -> Facts {
    let others_write = mode & 0o022 != 0;
    Facts {
        admin_owned: uid == 0,
        user_can_write: others_write,
        user_can_replace: others_write,
        is_link,
    }
}

#[cfg(unix)]
impl OwnershipCheck for SystemCheck {
    fn facts(&self, path: &Path) -> io::Result<Facts> {
        use std::os::unix::fs::MetadataExt;
        let link = std::fs::symlink_metadata(path)?;
        let meta = std::fs::metadata(path)?;
        Ok(unix_facts(
            meta.uid(),
            meta.mode(),
            link.file_type().is_symlink(),
        ))
    }
}

/// One access-list entry as the Windows check sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AceFact {
    /// `ACCESS_ALLOWED_ACE_TYPE` (0), `ACCESS_DENIED_ACE_TYPE` (1), or
    /// another type.
    pub ace_type: u8,
    /// Applies to children only (`INHERIT_ONLY_ACE`), not to this object.
    pub inherit_only: bool,
    pub mask: u32,
    /// The entry's SID is in this process's token (and not deny-only).
    pub applies_to_me: bool,
}

const DELETE: u32 = 0x0001_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const WRITE_OWNER: u32 = 0x0008_0000;
const FILE_WRITE_DATA: u32 = 0x0002;
const FILE_APPEND_DATA: u32 = 0x0004;
const FILE_DELETE_CHILD: u32 = 0x0040;
const GENERIC_ALL: u32 = 0x1000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

/// Owners that are the machine's administrators: Administrators, SYSTEM,
/// TrustedInstaller.
pub const ADMIN_OWNERS: [&str; 3] = [
    "S-1-5-32-544",
    "S-1-5-18",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// Windows: the owner is an administrator, and what the access list grants
/// this process. Deny entries are ignored (which can only make the answer
/// stricter); an entry of any type other than allow or deny counts as
/// granting everything, and so does a missing access list. Pure.
pub fn windows_facts(owner_sid: &str, dacl: Option<&[AceFact]>, is_link: bool) -> Facts {
    let mut facts = Facts {
        admin_owned: ADMIN_OWNERS.contains(&owner_sid),
        is_link,
        ..Facts::default()
    };
    let Some(aces) = dacl else {
        facts.user_can_write = true;
        facts.user_can_replace = true;
        return facts;
    };
    for ace in aces {
        match ace.ace_type {
            0 if !ace.inherit_only && ace.applies_to_me => {
                if ace.mask & (FILE_WRITE_DATA | FILE_APPEND_DATA | GENERIC_WRITE | GENERIC_ALL)
                    != 0
                {
                    facts.user_can_write = true;
                }
                if ace.mask & (DELETE | WRITE_DAC | WRITE_OWNER | FILE_DELETE_CHILD | GENERIC_ALL)
                    != 0
                {
                    facts.user_can_replace = true;
                }
            }
            0 | 1 => {}
            _ => {
                facts.user_can_write = true;
                facts.user_can_replace = true;
            }
        }
    }
    facts
}

#[cfg(windows)]
impl OwnershipCheck for SystemCheck {
    fn facts(&self, path: &Path) -> io::Result<Facts> {
        let is_link = std::fs::symlink_metadata(path)?.file_type().is_symlink();
        let (owner, aces) = crate::owner_only::win::owner_and_aces(path)?;
        Ok(windows_facts(&owner, aces.as_deref(), is_link))
    }
}

#[cfg(not(any(unix, windows)))]
impl OwnershipCheck for SystemCheck {
    fn facts(&self, _path: &Path) -> io::Result<Facts> {
        Err(io::Error::other("no ownership check on this platform"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A stand-in for the file system's answers, per path.
    struct Fake(HashMap<PathBuf, Facts>);

    impl OwnershipCheck for Fake {
        fn facts(&self, path: &Path) -> io::Result<Facts> {
            self.0
                .get(path)
                .copied()
                .ok_or_else(|| io::Error::other("unknown path"))
        }
    }

    const ADMIN: Facts = Facts {
        admin_owned: true,
        user_can_write: false,
        user_can_replace: false,
        is_link: false,
    };

    /// A policy file in a temp folder, with every path on the way answered
    /// as administrator-owned and closed to the user; `tweak` changes one.
    fn setup(content: &str, tweak: impl Fn(&Path, &Path, &mut HashMap<PathBuf, Facts>)) -> Verdict {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Chappa AI");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("gate-policy");
        std::fs::write(&file, content).unwrap();
        let mut map = HashMap::new();
        let mut p: Option<&Path> = Some(&file);
        while let Some(x) = p {
            if x.as_os_str().is_empty() {
                break;
            }
            map.insert(x.to_path_buf(), ADMIN);
            p = x.parent();
        }
        tweak(&file, &folder, &mut map);
        read_policy(&file, &Fake(map))
    }

    #[test]
    fn a_root_or_admin_owned_policy_reads_as_unprotected() {
        assert_eq!(
            setup("unprotected = true\n", |_, _, _| {}),
            Verdict::Unprotected
        );
        assert_eq!(
            setup("# set by IT\n\n  unprotected=true  \n", |_, _, _| {}),
            Verdict::Unprotected
        );
    }

    #[test]
    fn a_policy_file_writable_by_the_current_user_is_ignored() {
        let v = setup("unprotected = true", |f, _, m| {
            m.get_mut(f).unwrap().user_can_write = true;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
        let v = setup("unprotected = true", |f, _, m| {
            m.get_mut(f).unwrap().user_can_replace = true;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
    }

    #[test]
    fn a_policy_file_owned_by_the_user_is_ignored() {
        let v = setup("unprotected = true", |f, _, m| {
            m.get_mut(f).unwrap().admin_owned = false;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
        let v = setup("unprotected = true", |_, d, m| {
            m.get_mut(d).unwrap().admin_owned = false;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
    }

    #[test]
    fn a_policy_under_a_writable_folder_is_ignored() {
        let v = setup("unprotected = true", |_, d, m| {
            m.get_mut(d).unwrap().user_can_write = true;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
        let v = setup("unprotected = true", |_, d, m| {
            m.get_mut(d.parent().unwrap()).unwrap().user_can_replace = true;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
        let v = setup("unprotected = true", |_, d, m| {
            m.get_mut(d.parent().unwrap()).unwrap().admin_owned = false;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
        // A folder further up that lets the user add files (but not
        // replace anything) is fine: what is below it cannot be swapped.
        let v = setup("unprotected = true", |_, d, m| {
            m.get_mut(d.parent().unwrap()).unwrap().user_can_write = true;
        });
        assert_eq!(v, Verdict::Unprotected);
    }

    #[test]
    fn a_linked_policy_file_is_ignored() {
        let v = setup("unprotected = true", |f, _, m| {
            m.get_mut(f).unwrap().is_link = true;
        });
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
    }

    #[test]
    fn a_policy_with_anything_but_the_one_line_is_not_unprotected() {
        for text in [
            "",
            "unprotected = false",
            "unprotected = true\nextra = 1",
            "unprotected = yes",
            "Unprotected = true",
            "unprotected",
        ] {
            assert!(!parse(text), "{text:?}");
            assert!(matches!(setup(text, |_, _, _| {}), Verdict::Ignored(_)));
        }
        let long = format!("unprotected = true\n{}", "#".repeat(5000));
        assert!(matches!(setup(&long, |_, _, _| {}), Verdict::Ignored(_)));
    }

    #[test]
    fn a_missing_policy_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_policy(&dir.path().join("none"), &Fake(HashMap::new())),
            Verdict::Absent
        );
    }

    /// The real check on a file the test user wrote: never honoured.
    #[test]
    fn a_policy_file_the_user_wrote_is_ignored_by_the_real_check() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gate-policy");
        std::fs::write(&file, "unprotected = true\n").unwrap();
        let v = read_policy(&file, &SystemCheck);
        assert!(matches!(v, Verdict::Ignored(_)), "{v:?}");
    }

    #[test]
    fn the_unix_ownership_decision_over_metadata() {
        assert_eq!(unix_facts(0, 0o100644, false), ADMIN);
        let mine = unix_facts(1000, 0o100600, false);
        assert!(!mine.admin_owned);
        let group_w = unix_facts(0, 0o100664, false);
        assert!(group_w.user_can_write && group_w.user_can_replace);
        let world_w = unix_facts(0, 0o040777, false);
        assert!(world_w.user_can_replace);
        assert!(unix_facts(0, 0o120777, true).is_link);
    }

    #[test]
    fn the_windows_ownership_decision_over_the_access_list() {
        let ace = |ace_type, inherit_only, mask, applies_to_me| AceFact {
            ace_type,
            inherit_only,
            mask,
            applies_to_me,
        };
        let users_rx = ace(0, false, 0x1200a9, true);
        let admins_full = ace(0, false, 0x1f01ff, false);
        let ok = windows_facts("S-1-5-32-544", Some(&[admins_full, users_rx]), false);
        assert_eq!(ok, ADMIN);
        // A user-owned file.
        assert!(!windows_facts("S-1-5-21-1-2-3-1001", Some(&[users_rx]), false).admin_owned);
        // Write data or delete granted to the user.
        assert!(
            windows_facts(
                "S-1-5-18",
                Some(&[ace(0, false, FILE_WRITE_DATA, true)]),
                false
            )
            .user_can_write
        );
        assert!(
            windows_facts("S-1-5-18", Some(&[ace(0, false, DELETE, true)]), false).user_can_replace
        );
        assert!(
            windows_facts("S-1-5-18", Some(&[ace(0, false, WRITE_DAC, true)]), false)
                .user_can_replace
        );
        assert!(
            windows_facts(
                "S-1-5-18",
                Some(&[ace(0, false, FILE_DELETE_CHILD, true)]),
                false
            )
            .user_can_replace
        );
        // An entry for children only does not grant this object anything.
        assert_eq!(
            windows_facts("S-1-5-18", Some(&[ace(0, true, GENERIC_ALL, true)]), false),
            ADMIN
        );
        // No access list, or an entry type it cannot read: everything.
        assert!(windows_facts("S-1-5-18", None, false).user_can_write);
        assert!(
            windows_facts("S-1-5-18", Some(&[ace(9, false, 0, false)]), false).user_can_replace
        );
    }
}
