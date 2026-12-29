//! Thread workspace filesystem browser, editor CRUD, descriptor-relative `openat2` containment,
//! and non-executing Git status/HEAD baseline service (`docs/server-spec.md` §6, §7.1).

use chobits_protocol::blobs::{BLOB_STREAM_CHUNK_BYTES, sha256_hex};
use chobits_protocol::types::{FedError, FedResult, new_uuid_v4};
pub use chobits_protocol::workspace::*;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::CString;
#[cfg(test)]
use std::io::Write;
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Component, Path, PathBuf};
use tokio::fs;
use tokio::process::Command;

/// Maximum number of files and empty folders returned by [`list_workspace_tree`].
pub const MAX_WORKSPACE_TREE_ENTRIES: usize = 500;
/// Maximum UTF-8 text file size (512 KiB) read into memory for JSON editor reading and saving.
pub const MAX_WORKSPACE_FILE_BYTES: u64 = 512 * 1024;
/// Directory names skipped during workspace tree traversal.
const SKIPPED_DIR_NAMES: [&str; 3] = [".git", "node_modules", "target"];
/// Prefix and suffix for transient private binary upload temporary files.
const TEMP_UPLOAD_PREFIX: &str = ".chobits-upload-";
const TEMP_UPLOAD_SUFFIX: &str = ".part";

pub(crate) fn is_temp_upload_file(name: &str) -> bool {
    name.starts_with(TEMP_UPLOAD_PREFIX) && name.ends_with(TEMP_UPLOAD_SUFFIX)
}

/// Incremental UTF-8 + NUL detector across arbitrary chunk boundaries.
pub(crate) struct Utf8BinaryDetector {
    is_binary: bool,
    pending: [u8; 4],
    pending_len: usize,
}

impl Utf8BinaryDetector {
    pub fn new() -> Self {
        Self {
            is_binary: false,
            pending: [0; 4],
            pending_len: 0,
        }
    }

    pub fn update(&mut self, mut chunk: &[u8]) {
        if self.is_binary || chunk.is_empty() {
            return;
        }
        if chunk.contains(&0) {
            self.is_binary = true;
            self.pending_len = 0;
            return;
        }
        if self.pending_len > 0 {
            let take = (4 - self.pending_len).min(chunk.len());
            self.pending[self.pending_len..self.pending_len + take].copy_from_slice(&chunk[..take]);
            let combined_len = self.pending_len + take;
            match std::str::from_utf8(&self.pending[..combined_len]) {
                Ok(_) => {
                    self.pending_len = 0;
                    chunk = &chunk[take..];
                }
                Err(err) => {
                    let valid_up_to = err.valid_up_to();
                    if err.error_len().is_some() {
                        self.is_binary = true;
                        self.pending_len = 0;
                        return;
                    }
                    if valid_up_to > 0 {
                        if valid_up_to >= self.pending_len {
                            let consumed_from_chunk = valid_up_to - self.pending_len;
                            self.pending_len = 0;
                            chunk = &chunk[consumed_from_chunk..];
                        } else {
                            let rem = combined_len - valid_up_to;
                            self.pending.copy_within(valid_up_to..combined_len, 0);
                            self.pending_len = rem;
                            return;
                        }
                    } else {
                        self.pending_len = combined_len;
                        return;
                    }
                }
            }
        }

        match std::str::from_utf8(chunk) {
            Ok(_) => {}
            Err(err) => {
                let valid_up_to = err.valid_up_to();
                if err.error_len().is_some() {
                    self.is_binary = true;
                    return;
                }
                let rem = &chunk[valid_up_to..];
                if rem.len() > 3 {
                    self.is_binary = true;
                    return;
                }
                self.pending[..rem.len()].copy_from_slice(rem);
                self.pending_len = rem.len();
            }
        }
    }

    pub fn finish(self) -> bool {
        self.is_binary || self.pending_len > 0
    }
}

fn content_etag(content: &str) -> String {
    format!("\"{}\"", sha256_hex(content.as_bytes()))
}

/// Strictly validate and normalize a workspace-relative path (§6).
///
/// Rejects empty paths, leading `/`, `\`, NUL bytes, drive prefixes, `.` or `..` segments,
/// and `.git` components at any depth, and collapses redundant `/` separators.
pub fn sanitize_rel_path(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "Workspace path must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(FedError::BadRequest(
            "Workspace path must not contain NUL bytes".to_string(),
        ));
    }
    if trimmed.starts_with('/') {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must be relative"
        )));
    }
    if trimmed.contains('\\') {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must not contain '\\'"
        )));
    }
    // Reject drive prefixes like `C:...`
    if trimmed.as_bytes().get(1) == Some(&b':') && trimmed.as_bytes()[0].is_ascii_alphabetic() {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must not contain a drive prefix"
        )));
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must be relative"
        )));
    }

    let mut parts = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{trimmed}' must not contain empty path segments"
            )));
        }
        if segment == "." || segment == ".." {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{trimmed}' must not contain '.' or '..' components"
            )));
        }
        if segment == ".git" {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{trimmed}' cannot target '.git' internals"
            )));
        }
        parts.push(segment);
    }

    if parts.is_empty() {
        return Err(FedError::BadRequest(
            "Workspace path must not be empty".to_string(),
        ));
    }

    Ok(parts.join("/"))
}

/// Resolve `<workspaces_dir>/<slugify_workspace_key(workspace_key)>` without creating it.
pub fn thread_workspace_dir(workspaces_dir: &Path, workspace_key: &str) -> FedResult<PathBuf> {
    let trimmed = workspace_key.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "workspace_key must not be empty".to_string(),
        ));
    }
    let slug = slugify_workspace_key(trimmed)?;
    Ok(workspaces_dir.join(slug))
}

// ---------------------------------------------------------------------------
// Linux `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` descriptor containment
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod linux_openat2 {
    use super::*;
    use std::ffi::{CStr, c_int, c_long, c_uint};

    const SYS_OPENAT2: c_long = 437;
    #[cfg(target_arch = "x86_64")]
    const SYS_RENAMEAT2: c_long = 316;
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    const SYS_RENAMEAT2: c_long = 276;
    #[cfg(target_arch = "x86")]
    const SYS_RENAMEAT2: c_long = 353;
    #[cfg(target_arch = "arm")]
    const SYS_RENAMEAT2: c_long = 382;
    #[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
    const SYS_RENAMEAT2: c_long = 357;
    #[cfg(target_arch = "s390x")]
    const SYS_RENAMEAT2: c_long = 347;
    const RENAME_NOREPLACE: c_uint = 1;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;

    pub const O_RDONLY: u64 = 0x0;
    pub const O_WRONLY: u64 = 0x1;
    pub const O_CREAT: u64 = 0x40;
    pub const O_EXCL: u64 = 0x80;
    pub const O_TRUNC: u64 = 0x200;
    pub const O_NONBLOCK: u64 = 0x800;
    pub const O_CLOEXEC: u64 = 0x80000;

    #[cfg(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64",
        target_arch = "s390x"
    ))]
    pub const O_DIRECTORY: u64 = 0x10000;
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ))]
    pub const O_DIRECTORY: u64 = 0x4000;

    #[cfg(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "powerpc",
        target_arch = "powerpc64"
    ))]
    pub const O_NOFOLLOW: u64 = 0x20000;
    #[cfg(any(target_arch = "aarch64", target_arch = "arm"))]
    pub const O_NOFOLLOW: u64 = 0x8000;

    pub const AT_REMOVEDIR: c_int = 0x200;

    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
        fn openat(dirfd: c_int, pathname: *const std::ffi::c_char, flags: c_int, ...) -> c_int;
        fn mkdirat(dirfd: c_int, pathname: *const std::ffi::c_char, mode: c_uint) -> c_int;
        fn unlinkat(dirfd: c_int, pathname: *const std::ffi::c_char, flags: c_int) -> c_int;
        fn renameat(
            olddirfd: c_int,
            oldpath: *const std::ffi::c_char,
            newdirfd: c_int,
            newpath: *const std::ffi::c_char,
        ) -> c_int;
        fn linkat(
            olddirfd: c_int,
            oldpath: *const std::ffi::c_char,
            newdirfd: c_int,
            newpath: *const std::ffi::c_char,
            flags: c_int,
        ) -> c_int;
        fn geteuid() -> c_uint;
        fn getegid() -> c_uint;
        fn fchown(fd: c_int, owner: c_uint, group: c_uint) -> c_int;
        fn fchmod(fd: c_int, mode: c_uint) -> c_int;
        fn fsetxattr(
            fd: c_int,
            name: *const std::ffi::c_char,
            value: *const std::ffi::c_void,
            size: usize,
            flags: c_int,
        ) -> c_int;
        #[cfg(test)]
        fn fgetxattr(
            fd: c_int,
            name: *const std::ffi::c_char,
            value: *mut std::ffi::c_void,
            size: usize,
        ) -> isize;
    }

    pub(super) const DEFAULT_POSIX_ACL_RWX_RWX_NONE: [u8; 28] = [
        0x02, 0x00, 0x00, 0x00, // POSIX_ACL_XATTR_VERSION = 2
        0x01, 0x00, 0x07, 0x00, 0xff, 0xff, 0xff, 0xff, // ACL_USER_OBJ: rwx
        0x04, 0x00, 0x07, 0x00, 0xff, 0xff, 0xff, 0xff, // ACL_GROUP_OBJ: rwx
        0x20, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, // ACL_OTHER: ---
    ];

    pub fn current_euid() -> u32 {
        unsafe { geteuid() }
    }

    pub fn current_egid() -> u32 {
        unsafe { getegid() }
    }

    pub fn fchown_group(fd: RawFd, gid: u32) -> std::io::Result<()> {
        let ret = unsafe { fchown(fd as c_int, u32::MAX, gid) };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }

    pub fn fchmod_mode(fd: RawFd, mode: u32) -> std::io::Result<()> {
        let ret = unsafe { fchmod(fd as c_int, mode) };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }

    pub fn try_set_default_posix_acl_rwx_rwx_none(fd: RawFd) -> std::io::Result<()> {
        let ret = unsafe {
            fsetxattr(
                fd as c_int,
                c"system.posix_acl_default".as_ptr(),
                DEFAULT_POSIX_ACL_RWX_RWX_NONE.as_ptr().cast(),
                DEFAULT_POSIX_ACL_RWX_RWX_NONE.len(),
                0,
            )
        };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn get_default_posix_acl(fd: RawFd) -> std::io::Result<Vec<u8>> {
        let mut buf = vec![0u8; 64];
        let ret = unsafe {
            fgetxattr(
                fd as c_int,
                c"system.posix_acl_default".as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
            )
        };
        if ret < 0 {
            return Err(last_os_error());
        }
        buf.truncate(ret as usize);
        Ok(buf)
    }

    fn last_os_error() -> std::io::Error {
        std::io::Error::last_os_error()
    }

    pub fn open_root_dir_nofollow(path: &Path) -> std::io::Result<OwnedFd> {
        let cstr = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL byte in path")
        })?;
        const AT_FDCWD: c_int = -100;
        let flags = (O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC) as c_int;
        let fd = unsafe { openat(AT_FDCWD, cstr.as_ptr(), flags) };
        if fd < 0 {
            return Err(last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn openat2_beneath(
        dir_fd: RawFd,
        rel: &CStr,
        flags: u64,
        mode: u64,
    ) -> std::io::Result<OwnedFd> {
        let how = OpenHow {
            flags: flags | O_CLOEXEC,
            mode,
            resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS,
        };
        let ret = unsafe {
            syscall(
                SYS_OPENAT2,
                dir_fd as c_int,
                rel.as_ptr(),
                &how as *const OpenHow,
                std::mem::size_of::<OpenHow>(),
            )
        };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(ret as RawFd) })
    }

    pub fn mkdirat_rel(dir_fd: RawFd, name: &CStr, mode: u32) -> std::io::Result<()> {
        let ret = unsafe { mkdirat(dir_fd as c_int, name.as_ptr(), mode as c_uint) };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }

    pub fn unlinkat_rel(dir_fd: RawFd, name: &CStr, remove_dir: bool) -> std::io::Result<()> {
        let flags = if remove_dir { AT_REMOVEDIR } else { 0 };
        let ret = unsafe { unlinkat(dir_fd as c_int, name.as_ptr(), flags) };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }

    pub fn renameat_rel(
        old_dir_fd: RawFd,
        old_name: &CStr,
        new_dir_fd: RawFd,
        new_name: &CStr,
    ) -> std::io::Result<()> {
        let ret = unsafe {
            renameat(
                old_dir_fd as c_int,
                old_name.as_ptr(),
                new_dir_fd as c_int,
                new_name.as_ptr(),
            )
        };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }

    pub fn renameat2_noreplace(
        old_dir_fd: RawFd,
        old_name: &CStr,
        new_dir_fd: RawFd,
        new_name: &CStr,
    ) -> std::io::Result<()> {
        let ret = unsafe {
            syscall(
                SYS_RENAMEAT2,
                old_dir_fd as c_int,
                old_name.as_ptr(),
                new_dir_fd as c_int,
                new_name.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }

    pub fn linkat_rel(
        old_dir_fd: RawFd,
        old_name: &CStr,
        new_dir_fd: RawFd,
        new_name: &CStr,
    ) -> std::io::Result<()> {
        let ret = unsafe {
            linkat(
                old_dir_fd as c_int,
                old_name.as_ptr(),
                new_dir_fd as c_int,
                new_name.as_ptr(),
                0,
            )
        };
        if ret < 0 {
            return Err(last_os_error());
        }
        Ok(())
    }
}

fn cstr_from_str(s: &str) -> FedResult<CString> {
    CString::new(s).map_err(|_| FedError::BadRequest("Path segment contains NUL byte".into()))
}

fn map_openat2_err(err: std::io::Error, rel_display: &str) -> FedError {
    match err.raw_os_error() {
        Some(40 /* ELOOP */) | Some(18 /* EXDEV */) => FedError::BadRequest(format!(
            "Workspace path '{rel_display}' traverses symlink or escapes workspace"
        )),
        Some(21 /* EISDIR */) => FedError::Conflict {
            message: format!("Workspace path '{rel_display}' is a directory"),
            details: None,
        },
        _ => match err.kind() {
            std::io::ErrorKind::NotFound => {
                FedError::NotFound(format!("Workspace path '{rel_display}' not found"))
            }
            std::io::ErrorKind::NotADirectory => FedError::Conflict {
                message: format!("Parent component for '{rel_display}' is not a directory"),
                details: None,
            },
            std::io::ErrorKind::PermissionDenied => {
                FedError::Forbidden(format!("Permission denied accessing '{rel_display}'"))
            }
            _ => FedError::BadRequest(format!(
                "Cannot access workspace path '{rel_display}': {err}"
            )),
        },
    }
}

pub(crate) fn ensure_dir_0700(path: &Path) -> FedResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Failed to create workspace directory '{}': {e}",
                    path.display()
                ))
            })
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to create workspace directory '{}': {e}",
                path.display()
            ))
        })
    }
}

/// Create a single directory with mode `0700` without creating missing parent directories.
pub(crate) fn create_dir_0700_single(path: &Path) -> FedResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    FedError::workspace_unavailable("Workspace root directory is unavailable")
                } else if e.kind() == std::io::ErrorKind::AlreadyExists {
                    FedError::conflict(format!(
                        "Staging directory '{}' already exists",
                        path.display()
                    ))
                } else {
                    FedError::Internal(anyhow::anyhow!(
                        "Failed to create directory '{}': {e}",
                        path.display()
                    ))
                }
            })
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                FedError::workspace_unavailable("Workspace root directory is unavailable")
            } else if e.kind() == std::io::ErrorKind::AlreadyExists {
                FedError::conflict(format!(
                    "Staging directory '{}' already exists",
                    path.display()
                ))
            } else {
                FedError::Internal(anyhow::anyhow!(
                    "Failed to create directory '{}': {e}",
                    path.display()
                ))
            }
        })
    }
}

/// Inspect a directory's `(dev, ino)` identity without following symlinks (`docs/server-spec.md` §7.4).
/// Returns `Ok(None)` when absent, and `Err(Conflict)` when the path is a symlink or non-directory.
pub(crate) fn dir_identity(
    path: &Path,
) -> FedResult<Option<chobits_protocol::service_boundaries::DirIdentity>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(FedError::Internal(anyhow::anyhow!(
                "Inspecting directory '{}': {err}",
                path.display()
            )));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(FedError::conflict(format!(
            "Workspace path '{}' exists and is not a real directory",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(Some(chobits_protocol::service_boundaries::DirIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
        }))
    }
    #[cfg(not(unix))]
    {
        Ok(Some(chobits_protocol::service_boundaries::DirIdentity {
            dev: 0,
            ino: 0,
        }))
    }
}

/// Atomically publish a staged directory inside `parent_dir` without replacing any existing
/// destination entry (uses Linux `renameat2(..., RENAME_NOREPLACE)`).
pub(crate) fn rename_dir_noreplace(
    parent_dir: &Path,
    old_name: &str,
    new_name: &str,
) -> FedResult<()> {
    if old_name.is_empty()
        || new_name.is_empty()
        || old_name.contains(['/', '\\', '\0'])
        || new_name.contains(['/', '\\', '\0'])
        || matches!(old_name, "." | "..")
        || matches!(new_name, "." | "..")
    {
        return Err(FedError::BadRequest(
            "Directory rename requires single-segment names".into(),
        ));
    }
    #[cfg(target_os = "linux")]
    {
        let parent_fd = linux_openat2::open_root_dir_nofollow(parent_dir).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                FedError::workspace_unavailable("Workspace root directory is unavailable")
            } else {
                FedError::Internal(anyhow::anyhow!(
                    "Opening workspace root '{}' for publication: {err}",
                    parent_dir.display()
                ))
            }
        })?;
        let old_cstr = cstr_from_str(old_name)?;
        let new_cstr = cstr_from_str(new_name)?;
        match linux_openat2::renameat2_noreplace(
            parent_fd.as_raw_fd(),
            &old_cstr,
            parent_fd.as_raw_fd(),
            &new_cstr,
        ) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(FedError::conflict(
                format!("Destination workspace directory '{new_name}' already exists"),
            )),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(FedError::NotFound(
                format!("Staged directory '{old_name}' not found"),
            )),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(38 /* ENOSYS */) | Some(22 /* EINVAL */)
                ) =>
            {
                if parent_dir.join(new_name).symlink_metadata().is_ok() {
                    return Err(FedError::conflict(format!(
                        "Destination workspace directory '{new_name}' already exists"
                    )));
                }
                linux_openat2::renameat_rel(
                    parent_fd.as_raw_fd(),
                    &old_cstr,
                    parent_fd.as_raw_fd(),
                    &new_cstr,
                )
                .map_err(|e| {
                    FedError::Internal(anyhow::anyhow!(
                        "Failed publishing staged workspace '{old_name}' to '{new_name}': {e}"
                    ))
                })
            }
            Err(err) => Err(FedError::Internal(anyhow::anyhow!(
                "Failed publishing staged workspace '{old_name}' to '{new_name}': {err}"
            ))),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let old_path = parent_dir.join(old_name);
        let new_path = parent_dir.join(new_name);
        if new_path.symlink_metadata().is_ok() {
            return Err(FedError::conflict(format!(
                "Destination workspace directory '{new_name}' already exists"
            )));
        }
        std::fs::rename(&old_path, &new_path).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed publishing staged workspace '{old_name}' to '{new_name}': {e}"
            ))
        })
    }
}

/// Apply group ownership, mode `2770`, and minimal default POSIX ACLs (`d:u::rwx,d:g::rwx,d:o::---`)
/// to a published workspace tree when `workspaces_dir` grants group access (e.g. `0710 chobits-workspace:chobits-worktree`).
/// Leaves private single-user roots (such as `0700`) untouched. Never follows symlinks.
pub(crate) fn prepare_published_workspace_permissions(
    workspaces_dir: &Path,
    target_dir: &Path,
) -> FedResult<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;

        let root_meta = std::fs::symlink_metadata(workspaces_dir).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Inspecting workspaces root '{}': {e}",
                workspaces_dir.display()
            ))
        })?;
        if (root_meta.mode() & 0o070) == 0 {
            return Ok(());
        }
        let root_gid = root_meta.gid();
        let current_euid = linux_openat2::current_euid();
        let current_egid = linux_openat2::current_egid();

        let root_fd = linux_openat2::open_root_dir_nofollow(target_dir).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Opening workspace directory '{}' for publication: {e}",
                target_dir.display()
            ))
        })?;

        let mut queue: VecDeque<OwnedFd> = VecDeque::new();
        queue.push_back(root_fd);

        while let Some(dir_fd) = queue.pop_front() {
            let dir_file = std::fs::File::from(dir_fd);
            let dir_raw_fd = dir_file.as_raw_fd();
            let dir_meta = dir_file.metadata().map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Inspecting workspace directory '{}' metadata: {e}",
                    target_dir.display()
                ))
            })?;
            if dir_meta.gid() != root_gid {
                linux_openat2::fchown_group(dir_raw_fd, root_gid).map_err(|e| {
                    FedError::Internal(anyhow::anyhow!(
                        "Setting workspace directory group on '{}': {e}",
                        target_dir.display()
                    ))
                })?;
            }
            // Set mode 2770 AFTER fchown because Linux fchown clears setgid for non-root callers.
            // When `root_gid != current_egid` (multi-account shared group such as `chobits-worktree`),
            // setgid is mandatory and must fail loudly. Only when `root_gid == current_egid` (single-group
            // sandboxes such as Nix builders that forbid `S_ISGID` via seccomp) may we fall back to `0770`.
            match linux_openat2::fchmod_mode(dir_raw_fd, 0o2770) {
                Ok(()) => {}
                Err(err)
                    if root_gid == current_egid && err.raw_os_error() == Some(1 /* EPERM */) =>
                {
                    linux_openat2::fchmod_mode(dir_raw_fd, 0o0770).map_err(|e| {
                        FedError::Internal(anyhow::anyhow!(
                            "Setting workspace directory mode 0770 on '{}': {e}",
                            target_dir.display()
                        ))
                    })?;
                }
                Err(err) => {
                    return Err(FedError::Internal(anyhow::anyhow!(
                        "Setting workspace directory mode 2770 on '{}': {err}",
                        target_dir.display()
                    )));
                }
            }
            // In multi-account deployments (`root_gid != current_egid`), default POSIX ACLs are
            // mandatory and `EPERM` must fail loudly. Only when `root_gid == current_egid` and the
            // directory is owned by `current_euid` (single-group sandboxes with strict seccomp
            // profiles that return `EPERM` for `fsetxattr`) may we skip the ACL write.
            match linux_openat2::try_set_default_posix_acl_rwx_rwx_none(dir_raw_fd) {
                Ok(()) => {}
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(95 /* EOPNOTSUPP */ | 38 /* ENOSYS */)
                    ) => {}
                Err(err)
                    if root_gid == current_egid
                        && dir_meta.uid() == current_euid
                        && err.raw_os_error() == Some(1 /* EPERM */) => {}
                Err(err) => {
                    return Err(FedError::Internal(anyhow::anyhow!(
                        "Setting workspace default POSIX ACL on '{}': {err}",
                        target_dir.display()
                    )));
                }
            }

            let proc_dir = format!("/proc/self/fd/{dir_raw_fd}");
            let dir_iter = std::fs::read_dir(&proc_dir).map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Reading workspace directory '{}' during publication: {e}",
                    target_dir.display()
                ))
            })?;
            for entry_res in dir_iter {
                let entry = entry_res.map_err(|e| FedError::Internal(e.into()))?;
                let ft = entry
                    .file_type()
                    .map_err(|e| FedError::Internal(e.into()))?;
                if ft.is_symlink() {
                    continue;
                }
                let name = entry.file_name();
                let Ok(name_cstr) = CString::new(name.as_os_str().as_encoded_bytes()) else {
                    continue;
                };
                if ft.is_dir() {
                    let sub_fd = linux_openat2::openat2_beneath(
                        dir_raw_fd,
                        &name_cstr,
                        linux_openat2::O_RDONLY | linux_openat2::O_DIRECTORY,
                        0,
                    )
                    .map_err(|e| {
                        FedError::Internal(anyhow::anyhow!(
                            "Opening workspace subdirectory '{}' during publication: {e}",
                            name.to_string_lossy()
                        ))
                    })?;
                    queue.push_back(sub_fd);
                } else if ft.is_file() {
                    let file_fd = linux_openat2::openat2_beneath(
                        dir_raw_fd,
                        &name_cstr,
                        linux_openat2::O_RDONLY | linux_openat2::O_NONBLOCK,
                        0,
                    )
                    .map_err(|e| {
                        FedError::Internal(anyhow::anyhow!(
                            "Opening workspace file '{}' during publication: {e}",
                            name.to_string_lossy()
                        ))
                    })?;
                    let file = std::fs::File::from(file_fd);
                    let fmeta = file.metadata().map_err(|e| {
                        FedError::Internal(anyhow::anyhow!(
                            "Inspecting workspace file '{}' metadata: {e}",
                            name.to_string_lossy()
                        ))
                    })?;
                    if !fmeta.is_file() {
                        continue;
                    }
                    if fmeta.gid() != root_gid {
                        linux_openat2::fchown_group(file.as_raw_fd(), root_gid).map_err(|e| {
                            FedError::Internal(anyhow::anyhow!(
                                "Setting workspace file group on '{}': {e}",
                                name.to_string_lossy()
                            ))
                        })?;
                    }
                    let owner_bits = fmeta.mode() & 0o700;
                    let shared_mode = owner_bits | (owner_bits >> 3);
                    linux_openat2::fchmod_mode(file.as_raw_fd(), shared_mode).map_err(|e| {
                        FedError::Internal(anyhow::anyhow!(
                            "Setting workspace file mode {shared_mode:#o} on '{}': {e}",
                            name.to_string_lossy()
                        ))
                    })?;
                }
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (workspaces_dir, target_dir);
        Ok(())
    }
}

/// Open `<workspaces_dir>/<slugify_workspace_key(workspace_key)>` with `O_DIRECTORY | O_NOFOLLOW`.
pub fn open_contained_workspace_dir(
    workspaces_dir: &Path,
    workspace_key: &str,
    create: bool,
) -> FedResult<(PathBuf, OwnedFd)> {
    let ws_dir = thread_workspace_dir(workspaces_dir, workspace_key)?;
    if create && !ws_dir.exists() {
        ensure_dir_0700(&ws_dir)?;
        prepare_published_workspace_permissions(workspaces_dir, &ws_dir)?;
    }
    let fd = open_root_fd(&ws_dir)?;
    Ok((ws_dir, fd))
}

fn open_root_fd(ws_root: &Path) -> FedResult<OwnedFd> {
    #[cfg(target_os = "linux")]
    {
        linux_openat2::open_root_dir_nofollow(ws_root).map_err(|err| match err.kind() {
            std::io::ErrorKind::NotFound => {
                FedError::NotFound(format!("Workspace '{}' does not exist", ws_root.display()))
            }
            _ => FedError::BadRequest(format!(
                "Workspace '{}' cannot be opened safely: {err}",
                ws_root.display()
            )),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let meta = std::fs::symlink_metadata(ws_root).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                FedError::NotFound(format!("Workspace '{}' does not exist", ws_root.display()))
            } else {
                FedError::Internal(err.into())
            }
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(FedError::BadRequest(format!(
                "Workspace '{}' must be a real directory",
                ws_root.display()
            )));
        }
        let f = std::fs::File::open(ws_root).map_err(|e| FedError::Internal(e.into()))?;
        Ok(f.into())
    }
}

#[cfg(target_os = "linux")]
fn openat2_parent_dirs(
    ws_root_fd: RawFd,
    parent_components: &[&str],
    create_missing: bool,
    display_rel: &str,
) -> FedResult<OwnedFd> {
    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(ws_root_fd) };
    let mut cur_fd = borrowed
        .try_clone_to_owned()
        .map_err(|e| FedError::Internal(e.into()))?;
    for comp in parent_components {
        let comp_cstr = cstr_from_str(comp)?;
        let next = match linux_openat2::openat2_beneath(
            cur_fd.as_raw_fd(),
            &comp_cstr,
            linux_openat2::O_RDONLY | linux_openat2::O_DIRECTORY,
            0,
        ) {
            Ok(fd) => fd,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && create_missing => {
                match linux_openat2::mkdirat_rel(cur_fd.as_raw_fd(), &comp_cstr, 0o770) {
                    Ok(()) => {}
                    Err(mk_err) if mk_err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(mk_err) => return Err(map_openat2_err(mk_err, display_rel)),
                }
                linux_openat2::openat2_beneath(
                    cur_fd.as_raw_fd(),
                    &comp_cstr,
                    linux_openat2::O_RDONLY | linux_openat2::O_DIRECTORY,
                    0,
                )
                .map_err(|e| map_openat2_err(e, display_rel))?
            }
            Err(err) => return Err(map_openat2_err(err, display_rel)),
        };
        cur_fd = next;
    }
    Ok(cur_fd)
}

/// Open an existing regular file strictly inside `ws_root` via `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`.
pub fn open_contained_file_in_root_read(ws_root: &Path, raw_rel: &str) -> FedResult<std::fs::File> {
    let clean_rel = sanitize_rel_path(raw_rel)?;
    let root_fd = open_root_fd(ws_root)?;
    open_contained_fd_read(root_fd.as_raw_fd(), &clean_rel)
}

/// Open an existing regular file strictly inside `<workspaces_dir>/<slugify_workspace_key(workspace_key)>`.
pub fn open_contained_workspace_file_read(
    workspaces_dir: &Path,
    workspace_key: &str,
    rel_path: &str,
) -> FedResult<std::fs::File> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let (_ws_dir, root_fd) = open_contained_workspace_dir(workspaces_dir, workspace_key, false)?;
    open_contained_fd_read(root_fd.as_raw_fd(), &clean_rel)
}

fn open_contained_fd_read(root_fd: RawFd, clean_rel: &str) -> FedResult<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        let rel_cstr = cstr_from_str(clean_rel)?;
        let fd = linux_openat2::openat2_beneath(
            root_fd,
            &rel_cstr,
            linux_openat2::O_RDONLY | linux_openat2::O_NONBLOCK,
            0,
        )
        .map_err(|e| map_openat2_err(e, clean_rel))?;
        let file = std::fs::File::from(fd);
        let meta = file.metadata().map_err(|e| {
            FedError::BadRequest(format!("Cannot inspect workspace file '{clean_rel}': {e}"))
        })?;
        if !meta.is_file() {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{clean_rel}' is not a regular file"
            )));
        }
        Ok(file)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root_fd, clean_rel);
        Err(FedError::Unavailable(
            "openat2 workspace containment requires Linux".into(),
        ))
    }
}

/// Open (create/truncate) a regular file strictly inside `ws_root` via `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`.
pub fn open_contained_file_in_root_write(
    ws_root: &Path,
    raw_rel: &str,
) -> FedResult<std::fs::File> {
    let clean_rel = sanitize_rel_path(raw_rel)?;
    ensure_dir_0700(ws_root)?;
    let root_fd = open_root_fd(ws_root)?;
    open_contained_fd_write(root_fd.as_raw_fd(), &clean_rel, false)
}

/// Open (create/truncate) a regular file strictly inside `<workspaces_dir>/<slugify_workspace_key(workspace_key)>`.
pub fn open_contained_workspace_file_write(
    workspaces_dir: &Path,
    workspace_key: &str,
    rel_path: &str,
) -> FedResult<std::fs::File> {
    open_contained_workspace_file_write_with_mode(workspaces_dir, workspace_key, rel_path, false)
}

fn open_contained_workspace_file_write_with_mode(
    workspaces_dir: &Path,
    workspace_key: &str,
    rel_path: &str,
    create_only: bool,
) -> FedResult<std::fs::File> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let (_ws_dir, root_fd) = open_contained_workspace_dir(workspaces_dir, workspace_key, true)?;
    open_contained_fd_write(root_fd.as_raw_fd(), &clean_rel, create_only)
}

fn open_contained_fd_write(
    root_fd: RawFd,
    clean_rel: &str,
    create_only: bool,
) -> FedResult<std::fs::File> {
    #[cfg(target_os = "linux")]
    {
        let comps: Vec<&str> = clean_rel.split('/').collect();
        let (name, parent_comps) = comps.split_last().ok_or_else(|| {
            FedError::BadRequest("Workspace file path must include a filename".into())
        })?;
        let parent_fd = openat2_parent_dirs(root_fd, parent_comps, true, clean_rel)?;
        let name_cstr = cstr_from_str(name)?;
        let write_mode = if create_only {
            linux_openat2::O_EXCL
        } else {
            linux_openat2::O_TRUNC
        };
        let fd = linux_openat2::openat2_beneath(
            parent_fd.as_raw_fd(),
            &name_cstr,
            linux_openat2::O_WRONLY
                | linux_openat2::O_CREAT
                | write_mode
                | linux_openat2::O_NOFOLLOW,
            0o660,
        )
        .map_err(|e| {
            if create_only && e.kind() == std::io::ErrorKind::AlreadyExists {
                FedError::conflict(format!("Workspace path '{clean_rel}' already exists"))
            } else {
                map_openat2_err(e, clean_rel)
            }
        })?;
        let file = std::fs::File::from(fd);
        let meta = file.metadata().map_err(|e| {
            FedError::Internal(anyhow::anyhow!("Inspect written fd '{clean_rel}': {e}"))
        })?;
        if !meta.is_file() {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{clean_rel}' is not a regular file"
            )));
        }
        Ok(file)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (root_fd, clean_rel, create_only);
        Err(FedError::Unavailable(
            "openat2 workspace containment requires Linux".into(),
        ))
    }
}

fn mtime_to_rfc3339(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

/// Ensure `<workspaces_dir>/<slugify_workspace_key(thread_id)>` exists (`0700`), seeding
/// `NOTES.md` and `.chobits/thread.json` if the directory is currently empty.
pub async fn ensure_thread_workspace_dir(
    workspaces_dir: &Path,
    thread_id: &str,
    starter: Option<&str>,
    title: Option<&str>,
) -> FedResult<PathBuf> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let tid = thread_id.to_owned();
    let starter_owned = starter.map(str::to_owned);
    let title_owned = title.map(str::to_owned);
    let ws_clone = ws_dir.clone();
    let workspaces_dir_clone = workspaces_dir.to_path_buf();
    tokio::task::spawn_blocking(move || -> FedResult<()> {
        if !ws_clone.exists() {
            ensure_dir_0700(&ws_clone)?;
            prepare_published_workspace_permissions(&workspaces_dir_clone, &ws_clone)?;
        }
        let root_fd = open_root_fd(&ws_clone)?;
        let is_empty = std::fs::read_dir(&ws_clone)
            .map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Failed to read workspace directory '{}': {e}",
                    ws_clone.display()
                ))
            })?
            .next()
            .is_none();

        if is_empty {
            let heading = title_owned
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| tid.trim());
            let notes_body = match starter_owned
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(starter_text) => format!("# {heading}\n\n{starter_text}\n"),
                None => format!("# {heading}\n"),
            };
            use std::io::Write;
            let mut notes_file = open_contained_fd_write(root_fd.as_raw_fd(), "NOTES.md", false)?;
            notes_file
                .write_all(notes_body.as_bytes())
                .map_err(|e| FedError::Internal(anyhow::anyhow!("Failed to seed NOTES.md: {e}")))?;

            let thread_meta = serde_json::json!({
                "thread_id": tid,
                "title": title_owned,
                "starter": starter_owned,
                "created_at": Utc::now().to_rfc3339(),
            });
            let meta_json = serde_json::to_string_pretty(&thread_meta).map_err(|e| {
                FedError::Internal(anyhow::anyhow!("Failed to serialize thread.json: {e}"))
            })?;
            let mut meta_file =
                open_contained_fd_write(root_fd.as_raw_fd(), ".chobits/thread.json", false)?;
            meta_file.write_all(meta_json.as_bytes()).map_err(|e| {
                FedError::Internal(anyhow::anyhow!("Failed to seed .chobits/thread.json: {e}"))
            })?;
        }
        Ok(())
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))??;

    Ok(ws_dir)
}

/// Walk the thread workspace directory via descriptor-relative `openat2`, returning metadata
/// for all contained regular non-symlink files (including binary and oversized files) and empty folders.
pub async fn list_workspace_tree(
    workspaces_dir: &Path,
    thread_id: &str,
) -> FedResult<WorkspaceTreeDto> {
    walk_workspace_tree(workspaces_dir, thread_id, true).await
}

/// File selectors also need large and binary paths. Never load their bytes for the picker.
pub(crate) async fn list_workspace_paths(
    workspaces_dir: &Path,
    thread_id: &str,
) -> FedResult<Vec<String>> {
    let tree = walk_workspace_tree(workspaces_dir, thread_id, false).await?;
    Ok(tree.files.into_iter().map(|f| f.path).collect())
}

async fn walk_workspace_tree(
    workspaces_dir: &Path,
    thread_id: &str,
    read_metadata: bool,
) -> FedResult<WorkspaceTreeDto> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let ws_clone = ws_dir.clone();
    tokio::task::spawn_blocking(move || -> FedResult<WorkspaceTreeDto> {
        let root_fd = match open_root_fd(&ws_clone) {
            Ok(fd) => fd,
            Err(FedError::NotFound(_)) => {
                return Ok(WorkspaceTreeDto {
                    workspace_root: ws_clone.to_string_lossy().into_owned(),
                    files: Vec::new(),
                    folders: Vec::new(),
                });
            }
            Err(e) => return Err(e),
        };

        let canon_root = std::fs::canonicalize(&ws_clone).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to canonicalize workspace '{}': {e}",
                ws_clone.display()
            ))
        })?;

        let mut files = Vec::new();
        let mut folders = Vec::new();
        let mut queue: VecDeque<(OwnedFd, String)> = VecDeque::new();
        let mut buf = if read_metadata {
            vec![0u8; BLOB_STREAM_CHUNK_BYTES]
        } else {
            Vec::new()
        };
        queue.push_back((root_fd, String::new()));

        while let Some((dir_fd, dir_rel)) = queue.pop_front() {
            if files.len() + folders.len() >= MAX_WORKSPACE_TREE_ENTRIES {
                break;
            }

            let proc_dir = format!("/proc/self/fd/{}", dir_fd.as_raw_fd());
            let mut entries: Vec<(String, std::fs::FileType)> = Vec::new();
            let dir_iter = std::fs::read_dir(&proc_dir).map_err(|e| {
                FedError::Internal(anyhow::anyhow!("Failed to read workspace dir: {e}"))
            })?;
            for entry_res in dir_iter {
                let entry = entry_res.map_err(|e| FedError::Internal(e.into()))?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let ft = entry
                    .file_type()
                    .map_err(|e| FedError::Internal(e.into()))?;
                entries.push((name, ft));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));

            let mut has_visible_child = false;
            for (name, ft) in entries {
                if files.len() + folders.len() >= MAX_WORKSPACE_TREE_ENTRIES {
                    break;
                }
                if ft.is_symlink() {
                    continue;
                }
                if is_temp_upload_file(&name) {
                    continue;
                }
                let child_rel = if dir_rel.is_empty() {
                    name.clone()
                } else {
                    format!("{dir_rel}/{name}")
                };

                #[cfg(target_os = "linux")]
                {
                    let Ok(name_cstr) = CString::new(name.as_str()) else {
                        continue;
                    };
                    if ft.is_dir() {
                        if SKIPPED_DIR_NAMES.contains(&name.as_str()) {
                            continue;
                        }
                        if let Ok(sub_fd) = linux_openat2::openat2_beneath(
                            dir_fd.as_raw_fd(),
                            &name_cstr,
                            linux_openat2::O_RDONLY | linux_openat2::O_DIRECTORY,
                            0,
                        ) {
                            has_visible_child = true;
                            queue.push_back((sub_fd, child_rel));
                        }
                    } else if ft.is_file() {
                        let Ok(fd) = linux_openat2::openat2_beneath(
                            dir_fd.as_raw_fd(),
                            &name_cstr,
                            linux_openat2::O_RDONLY | linux_openat2::O_NONBLOCK,
                            0,
                        ) else {
                            continue;
                        };
                        let mut file = std::fs::File::from(fd);
                        let Ok(meta) = file.metadata() else {
                            continue;
                        };
                        if !meta.is_file() {
                            continue;
                        }
                        has_visible_child = true;
                        let size_bytes = meta.len();
                        let too_large = size_bytes > MAX_WORKSPACE_FILE_BYTES;
                        if !read_metadata {
                            files.push(WorkspaceFileDto {
                                path: child_rel,
                                content: None,
                                saved_content: None,
                                size_bytes,
                                is_binary: false,
                                too_large,
                                etag: String::new(),
                                updated_at: String::new(),
                            });
                            continue;
                        }
                        let mut hasher = Sha256::new();
                        let mut detector = Utf8BinaryDetector::new();
                        let mut read_ok = true;
                        loop {
                            match file.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    hasher.update(&buf[..n]);
                                    detector.update(&buf[..n]);
                                }
                                Err(_) => {
                                    read_ok = false;
                                    break;
                                }
                            }
                        }
                        if !read_ok {
                            continue;
                        }
                        let etag = format!("\"{}\"", hex::encode(hasher.finalize()));
                        files.push(WorkspaceFileDto {
                            path: child_rel,
                            content: None,
                            saved_content: None,
                            size_bytes,
                            is_binary: detector.finish(),
                            too_large,
                            etag,
                            updated_at: mtime_to_rfc3339(&meta),
                        });
                    }
                }
            }

            if !dir_rel.is_empty()
                && !has_visible_child
                && files.len() + folders.len() < MAX_WORKSPACE_TREE_ENTRIES
            {
                folders.push(dir_rel);
            }
        }

        files.sort_by(|a, b| a.path.cmp(&b.path));
        folders.sort();

        Ok(WorkspaceTreeDto {
            workspace_root: canon_root.to_string_lossy().into_owned(),
            files,
            folders,
        })
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

/// Read a single UTF-8 text file inside the thread workspace using `openat2` containment.
pub async fn read_workspace_file(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
) -> FedResult<WorkspaceFileDto> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let ws_root_base = workspaces_dir.to_path_buf();
    let tid = thread_id.to_owned();
    tokio::task::spawn_blocking(move || -> FedResult<WorkspaceFileDto> {
        let mut file = open_contained_workspace_file_read(&ws_root_base, &tid, &clean_rel)?;
        let meta = file.metadata().map_err(|e| {
            FedError::BadRequest(format!("Cannot inspect workspace file '{clean_rel}': {e}"))
        })?;
        if meta.len() > MAX_WORKSPACE_FILE_BYTES {
            return Err(FedError::PayloadTooLarge(format!(
                "Workspace file '{clean_rel}' exceeds maximum size of {MAX_WORKSPACE_FILE_BYTES} bytes"
            )));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        file.read_to_end(&mut bytes).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to read workspace file '{clean_rel}': {e}"
            ))
        })?;
        if bytes.len() as u64 > MAX_WORKSPACE_FILE_BYTES {
            return Err(FedError::PayloadTooLarge(format!(
                "Workspace file '{clean_rel}' exceeds maximum size of {MAX_WORKSPACE_FILE_BYTES} bytes"
            )));
        }
        if is_binary_bytes(&bytes) {
            return Err(FedError::BadRequest(format!(
                "Workspace file '{clean_rel}' is binary or not valid UTF-8"
            )));
        }
        let text = String::from_utf8(bytes).map_err(|_| {
            FedError::BadRequest(format!(
                "Workspace file '{clean_rel}' is not valid UTF-8"
            ))
        })?;
        let size_bytes = text.len() as u64;
        let etag = content_etag(&text);
        Ok(WorkspaceFileDto {
            path: clean_rel,
            content: Some(text.clone()),
            saved_content: Some(text),
            size_bytes,
            is_binary: false,
            too_large: false,
            etag,
            updated_at: mtime_to_rfc3339(&meta),
        })
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

/// Create or overwrite a UTF-8 text file inside the thread workspace using `openat2` containment.
#[cfg(test)]
pub async fn write_workspace_file(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
    content: &str,
) -> FedResult<WorkspaceFileDto> {
    write_workspace_file_with_mode(workspaces_dir, thread_id, rel_path, content, false).await
}

/// Write a workspace file, optionally requiring the path to be absent.
#[cfg(test)]
pub async fn write_workspace_file_with_mode(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
    content: &str,
    create_only: bool,
) -> FedResult<WorkspaceFileDto> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    if content.len() as u64 > MAX_WORKSPACE_FILE_BYTES {
        return Err(FedError::PayloadTooLarge(format!(
            "Workspace file '{clean_rel}' exceeds maximum size of {MAX_WORKSPACE_FILE_BYTES} bytes"
        )));
    }
    let ws_root_base = workspaces_dir.to_path_buf();
    let tid = thread_id.to_owned();
    let owned_content = content.to_owned();

    tokio::task::spawn_blocking(move || -> FedResult<WorkspaceFileDto> {
        let mut file = open_contained_workspace_file_write_with_mode(
            &ws_root_base,
            &tid,
            &clean_rel,
            create_only,
        )?;
        file.write_all(owned_content.as_bytes()).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to write workspace file '{clean_rel}': {e}"
            ))
        })?;
        file.flush().map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to flush workspace file '{clean_rel}': {e}"
            ))
        })?;
        let meta = file.metadata().map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to inspect written file '{clean_rel}': {e}"
            ))
        })?;
        let size_bytes = owned_content.len() as u64;
        let etag = content_etag(&owned_content);
        Ok(WorkspaceFileDto {
            path: clean_rel,
            content: Some(owned_content.clone()),
            saved_content: Some(owned_content),
            size_bytes,
            is_binary: false,
            too_large: false,
            etag,
            updated_at: mtime_to_rfc3339(&meta),
        })
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

// ---------------------------------------------------------------------------
// Streaming binary workspace read, atomic write, and explicit Share Server import
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn fstat_dev_ino(fd: RawFd) -> FedResult<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
    let owned = borrowed
        .try_clone_to_owned()
        .map_err(|e| FedError::Internal(e.into()))?;
    let meta = std::fs::File::from(owned)
        .metadata()
        .map_err(|e| FedError::Internal(e.into()))?;
    Ok((meta.dev(), meta.ino()))
}

fn stream_hash_file(file: &mut std::fs::File, display_rel: &str) -> FedResult<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;
    let mut buf = vec![0u8; BLOB_STREAM_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to read workspace file '{display_rel}': {e}"
            ))
        })?;
        if n == 0 {
            break;
        }
        total_bytes = total_bytes.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    Ok((hex::encode(hasher.finalize()), total_bytes))
}

/// Opened regular workspace file positioned at offset 0 with verified size and SHA-256 ETag.
pub struct OpenedWorkspaceBinaryFile {
    pub file: std::fs::File,
    pub clean_rel: String,
    pub size_bytes: u64,
    pub etag: String,
}

/// Open any contained regular workspace file (binary or oversized) via `openat2`,
/// stream-compute its SHA-256 ETag in 64 KiB chunks, and rewind to byte 0.
pub async fn open_workspace_file_binary_read(
    workspaces_dir: &Path,
    workspace_key: &str,
    rel_path: &str,
) -> FedResult<OpenedWorkspaceBinaryFile> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let ws_root_base = workspaces_dir.to_path_buf();
    let ws_key = workspace_key.to_owned();
    tokio::task::spawn_blocking(move || -> FedResult<OpenedWorkspaceBinaryFile> {
        let mut file = open_contained_workspace_file_read(&ws_root_base, &ws_key, &clean_rel)?;
        let (sha, size_bytes) = stream_hash_file(&mut file, &clean_rel)?;
        file.seek(SeekFrom::Start(0)).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to rewind workspace file '{clean_rel}': {e}"
            ))
        })?;
        Ok(OpenedWorkspaceBinaryFile {
            file,
            clean_rel,
            size_bytes,
            etag: format!("\"{sha}\""),
        })
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryWritePrecondition {
    IfNoneMatchAny,
}

/// RAII handle to a private temporary file (`.chobits-upload-<uuid>.part`) inside the target's
/// `openat2`-contained parent directory. Unlinks automatically on drop unless committed/disarmed.
pub struct StagedWorkspaceUpload {
    workspaces_dir: PathBuf,
    workspace_key: String,
    clean_rel: String,
    parent_comps: Vec<String>,
    target_name: CString,
    temp_name: CString,
    parent_fd: OwnedFd,
    parent_dev_ino: (u64, u64),
    disarmed: bool,
}

impl Drop for StagedWorkspaceUpload {
    fn drop(&mut self) {
        if !self.disarmed {
            #[cfg(target_os = "linux")]
            {
                let _ =
                    linux_openat2::unlinkat_rel(self.parent_fd.as_raw_fd(), &self.temp_name, false);
            }
        }
    }
}

/// Create missing parent directories (`0755`) via `mkdirat` + `openat2` and open a private
/// temporary file (`.chobits-upload-<uuid>.part`, mode `0600`) in the target parent directory.
pub fn begin_staged_workspace_upload(
    workspaces_dir: &Path,
    workspace_key: &str,
    rel_path: &str,
) -> FedResult<(StagedWorkspaceUpload, std::fs::File)> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    #[cfg(target_os = "linux")]
    {
        let comps: Vec<&str> = clean_rel.split('/').collect();
        let (name, parent_comps) = comps.split_last().ok_or_else(|| {
            FedError::BadRequest("Workspace file path must include a filename".into())
        })?;
        if is_temp_upload_file(name) {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{clean_rel}' uses a reserved temporary upload filename"
            )));
        }
        let (_ws_dir, root_fd) = open_contained_workspace_dir(workspaces_dir, workspace_key, true)?;
        let parent_fd = openat2_parent_dirs(root_fd.as_raw_fd(), parent_comps, true, &clean_rel)?;
        let parent_dev_ino = fstat_dev_ino(parent_fd.as_raw_fd())?;
        let target_name = cstr_from_str(name)?;
        let parent_comps_owned: Vec<String> =
            parent_comps.iter().map(|s| (*s).to_owned()).collect();
        let temp_file_str = format!(
            "{TEMP_UPLOAD_PREFIX}{}{TEMP_UPLOAD_SUFFIX}",
            new_uuid_v4().hyphenated()
        );
        let temp_name = cstr_from_str(&temp_file_str)?;
        let fd = linux_openat2::openat2_beneath(
            parent_fd.as_raw_fd(),
            &temp_name,
            linux_openat2::O_WRONLY
                | linux_openat2::O_CREAT
                | linux_openat2::O_EXCL
                | linux_openat2::O_NOFOLLOW,
            0o600,
        )
        .map_err(|e| map_openat2_err(e, &clean_rel))?;
        let file = std::fs::File::from(fd);
        let stage = StagedWorkspaceUpload {
            workspaces_dir: workspaces_dir.to_path_buf(),
            workspace_key: workspace_key.to_owned(),
            clean_rel,
            parent_comps: parent_comps_owned,
            target_name,
            temp_name,
            parent_fd,
            parent_dev_ino,
            disarmed: false,
        };
        Ok((stage, file))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (workspaces_dir, workspace_key, clean_rel);
        Err(FedError::Unavailable(
            "openat2 workspace containment requires Linux".into(),
        ))
    }
}

impl StagedWorkspaceUpload {
    pub fn clean_rel(&self) -> &str {
        &self.clean_rel
    }

    /// Recheck containment and preconditions, then atomically install the staged file.
    /// Call under `engine.workspace_lock(&ws_key)`.
    pub fn commit(
        mut self,
        precondition: BinaryWritePrecondition,
        size_bytes: u64,
        sha256: &str,
        is_binary: bool,
        updated_at: String,
    ) -> FedResult<WorkspaceFileDto> {
        #[cfg(target_os = "linux")]
        {
            let (_ws_dir, root_fd) =
                open_contained_workspace_dir(&self.workspaces_dir, &self.workspace_key, false)?;
            let parent_refs: Vec<&str> = self.parent_comps.iter().map(String::as_str).collect();
            let rechecked_parent_fd =
                openat2_parent_dirs(root_fd.as_raw_fd(), &parent_refs, false, &self.clean_rel)?;
            let rechecked_dev_ino = fstat_dev_ino(rechecked_parent_fd.as_raw_fd())?;
            if rechecked_dev_ino != self.parent_dev_ino {
                return Err(FedError::conflict(format!(
                    "Workspace parent directory for '{}' changed during upload",
                    self.clean_rel
                )));
            }

            match precondition {
                BinaryWritePrecondition::IfNoneMatchAny => {
                    linux_openat2::linkat_rel(
                        self.parent_fd.as_raw_fd(),
                        &self.temp_name,
                        rechecked_parent_fd.as_raw_fd(),
                        &self.target_name,
                    )
                    .map_err(|e| {
                        if e.kind() == std::io::ErrorKind::AlreadyExists {
                            FedError::conflict(format!(
                                "Workspace path '{}' already exists",
                                self.clean_rel
                            ))
                        } else {
                            map_openat2_err(e, &self.clean_rel)
                        }
                    })?;
                    let _ = linux_openat2::unlinkat_rel(
                        self.parent_fd.as_raw_fd(),
                        &self.temp_name,
                        false,
                    );
                    self.disarmed = true;
                }
            }

            Ok(WorkspaceFileDto {
                path: self.clean_rel.clone(),
                content: None,
                saved_content: None,
                size_bytes,
                is_binary,
                too_large: size_bytes > MAX_WORKSPACE_FILE_BYTES,
                updated_at,
                etag: format!("\"{}\"", sha256.to_ascii_lowercase()),
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (precondition, size_bytes, sha256, is_binary, updated_at);
            Err(FedError::Unavailable(
                "openat2 workspace containment requires Linux".into(),
            ))
        }
    }
}

/// Create a folder (and any missing ancestors) inside the thread workspace using `openat2`.
pub async fn create_workspace_folder(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
) -> FedResult<()> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let ws_root_base = workspaces_dir.to_path_buf();
    let tid = thread_id.to_owned();
    tokio::task::spawn_blocking(move || -> FedResult<()> {
        let (_ws_dir, root_fd) = open_contained_workspace_dir(&ws_root_base, &tid, true)?;
        #[cfg(target_os = "linux")]
        {
            let comps: Vec<&str> = clean_rel.split('/').collect();
            let _ = openat2_parent_dirs(root_fd.as_raw_fd(), &comps, true, &clean_rel)?;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root_fd;
            Err(FedError::Unavailable(
                "openat2 workspace containment requires Linux".into(),
            ))
        }
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

/// Rename or move a file or folder within the thread workspace using `openat2` + `renameat`.
pub async fn rename_workspace_entry(
    workspaces_dir: &Path,
    thread_id: &str,
    from_path: &str,
    to_path: &str,
) -> FedResult<()> {
    let clean_from = sanitize_rel_path(from_path)?;
    let clean_to = sanitize_rel_path(to_path)?;
    if clean_to.starts_with(&format!("{clean_from}/")) {
        return Err(FedError::BadRequest(format!(
            "Cannot move directory '{clean_from}' into its own subdirectory '{clean_to}'"
        )));
    }
    let ws_root_base = workspaces_dir.to_path_buf();
    let tid = thread_id.to_owned();

    tokio::task::spawn_blocking(move || -> FedResult<()> {
        let (_ws_dir, root_fd) = open_contained_workspace_dir(&ws_root_base, &tid, false)?;
        #[cfg(target_os = "linux")]
        {
            let from_comps: Vec<&str> = clean_from.split('/').collect();
            let (from_name, from_parent_comps) = from_comps
                .split_last()
                .ok_or_else(|| FedError::BadRequest("Source path must include a name".into()))?;
            let from_parent_fd =
                openat2_parent_dirs(root_fd.as_raw_fd(), from_parent_comps, false, &clean_from)?;
            let from_name_cstr = cstr_from_str(from_name)?;
            // Verify source exists inside from_parent_fd without following symlinks
            let _ = linux_openat2::openat2_beneath(
                from_parent_fd.as_raw_fd(),
                &from_name_cstr,
                linux_openat2::O_RDONLY | linux_openat2::O_NONBLOCK,
                0,
            )
            .map_err(|e| map_openat2_err(e, &clean_from))?;

            if clean_from == clean_to {
                return Ok(());
            }

            let to_comps: Vec<&str> = clean_to.split('/').collect();
            let (to_name, to_parent_comps) = to_comps.split_last().ok_or_else(|| {
                FedError::BadRequest("Destination path must include a name".into())
            })?;
            let to_parent_fd =
                openat2_parent_dirs(root_fd.as_raw_fd(), to_parent_comps, true, &clean_to)?;
            let to_name_cstr = cstr_from_str(to_name)?;

            // Reject if destination already exists (including symlink via ELOOP)
            match linux_openat2::openat2_beneath(
                to_parent_fd.as_raw_fd(),
                &to_name_cstr,
                linux_openat2::O_RDONLY | linux_openat2::O_NONBLOCK,
                0,
            ) {
                Ok(_) => {
                    return Err(FedError::Conflict {
                        message: format!("Destination '{clean_to}' already exists"),
                        details: None,
                    });
                }
                Err(e) if e.raw_os_error() == Some(40 /* ELOOP */) => {
                    return Err(FedError::Conflict {
                        message: format!("Destination '{clean_to}' already exists"),
                        details: None,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(map_openat2_err(e, &clean_to)),
            }

            linux_openat2::renameat_rel(
                from_parent_fd.as_raw_fd(),
                &from_name_cstr,
                to_parent_fd.as_raw_fd(),
                &to_name_cstr,
            )
            .map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Failed to rename '{clean_from}' to '{clean_to}': {e}"
                ))
            })?;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root_fd;
            Err(FedError::Unavailable(
                "openat2 workspace containment requires Linux".into(),
            ))
        }
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

#[cfg(target_os = "linux")]
fn remove_dir_recursive_fd(dir_fd: RawFd, display_rel: &str) -> FedResult<()> {
    let proc_dir = format!("/proc/self/fd/{dir_fd}");
    let entries = std::fs::read_dir(&proc_dir).map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to read directory '{display_rel}' for deletion: {e}"
        ))
    })?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| FedError::Internal(e.into()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let name_cstr = cstr_from_str(&name)?;
        let ft = entry
            .file_type()
            .map_err(|e| FedError::Internal(e.into()))?;
        if ft.is_dir() && !ft.is_symlink() {
            let sub_fd = linux_openat2::openat2_beneath(
                dir_fd,
                &name_cstr,
                linux_openat2::O_RDONLY | linux_openat2::O_DIRECTORY,
                0,
            )
            .map_err(|e| map_openat2_err(e, display_rel))?;
            remove_dir_recursive_fd(sub_fd.as_raw_fd(), display_rel)?;
            linux_openat2::unlinkat_rel(dir_fd, &name_cstr, true).map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Failed to delete directory '{display_rel}/{name}': {e}"
                ))
            })?;
        } else {
            linux_openat2::unlinkat_rel(dir_fd, &name_cstr, false).map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Failed to delete '{display_rel}/{name}': {e}"
                ))
            })?;
        }
    }
    Ok(())
}

/// Delete one or more files or folders inside the thread workspace using `openat2` + `unlinkat`.
pub async fn delete_workspace_entries(
    workspaces_dir: &Path,
    thread_id: &str,
    paths: &[String],
) -> FedResult<()> {
    let mut clean_paths = Vec::with_capacity(paths.len());
    for raw in paths {
        clean_paths.push(sanitize_rel_path(raw)?);
    }
    if clean_paths.is_empty() {
        return Ok(());
    }
    let ws_root_base = workspaces_dir.to_path_buf();
    let tid = thread_id.to_owned();

    tokio::task::spawn_blocking(move || -> FedResult<()> {
        let root_fd = match open_contained_workspace_dir(&ws_root_base, &tid, false) {
            Ok((_, fd)) => fd,
            Err(FedError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        #[cfg(target_os = "linux")]
        {
            for clean_rel in clean_paths {
                let comps: Vec<&str> = clean_rel.split('/').collect();
                let (entry_name, parent_comps) = comps.split_last().ok_or_else(|| {
                    FedError::BadRequest("Delete path must include a name".into())
                })?;
                let parent_fd =
                    match openat2_parent_dirs(root_fd.as_raw_fd(), parent_comps, false, &clean_rel)
                    {
                        Ok(fd) => fd,
                        Err(FedError::NotFound(_)) => continue,
                        Err(e) => return Err(e),
                    };
                let name_cstr = cstr_from_str(entry_name)?;
                match linux_openat2::openat2_beneath(
                    parent_fd.as_raw_fd(),
                    &name_cstr,
                    linux_openat2::O_RDONLY | linux_openat2::O_NONBLOCK,
                    0,
                ) {
                    Ok(target_fd) => {
                        let meta = std::fs::File::from(target_fd)
                            .metadata()
                            .map_err(|e| FedError::Internal(e.into()))?;
                        if meta.is_dir() {
                            let dir_fd = linux_openat2::openat2_beneath(
                                parent_fd.as_raw_fd(),
                                &name_cstr,
                                linux_openat2::O_RDONLY | linux_openat2::O_DIRECTORY,
                                0,
                            )
                            .map_err(|e| map_openat2_err(e, &clean_rel))?;
                            remove_dir_recursive_fd(dir_fd.as_raw_fd(), &clean_rel)?;
                            linux_openat2::unlinkat_rel(parent_fd.as_raw_fd(), &name_cstr, true)
                                .map_err(|e| {
                                    FedError::Internal(anyhow::anyhow!(
                                        "Failed to delete directory '{clean_rel}': {e}"
                                    ))
                                })?;
                        } else {
                            linux_openat2::unlinkat_rel(parent_fd.as_raw_fd(), &name_cstr, false)
                                .map_err(|e| {
                                FedError::Internal(anyhow::anyhow!(
                                    "Failed to delete '{clean_rel}': {e}"
                                ))
                            })?;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) if e.raw_os_error() == Some(40 /* ELOOP */) => {
                        // Symlink inside workspace: unlink the symlink itself without following it.
                        linux_openat2::unlinkat_rel(parent_fd.as_raw_fd(), &name_cstr, false)
                            .map_err(|err| {
                                FedError::Internal(anyhow::anyhow!(
                                    "Failed to unlink symlink '{clean_rel}': {err}"
                                ))
                            })?;
                    }
                    Err(e) => return Err(map_openat2_err(e, &clean_rel)),
                }
            }
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root_fd;
            Err(FedError::Unavailable(
                "openat2 workspace containment requires Linux".into(),
            ))
        }
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

fn fallback_git_repo() -> WorkspaceGitRepoDto {
    WorkspaceGitRepoDto {
        is_git_repo: false,
        branch: String::new(),
        commit: String::new(),
        upstream: None,
        ahead: None,
        behind: None,
        head_files: BTreeMap::new(),
        renamed_from: BTreeMap::new(),
        status_by_path: BTreeMap::new(),
        line_stats_by_path: BTreeMap::new(),
        ignored_paths: Vec::new(),
        staged_added: Vec::new(),
        repos: Vec::new(),
    }
}

/// Discover real `.git` repositories inside `canon_root` (bounded depth/entries, no symlink traversal).
async fn discover_git_repo_roots(canon_root: &Path) -> Vec<(String, PathBuf)> {
    const MAX_DEPTH: usize = 5;
    const MAX_DIRS: usize = 2000;
    const SKIP_DIRS: &[&str] = &[".git", ".chobits", "node_modules", "target", ".direnv"];

    let mut repos = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((String::new(), canon_root.to_path_buf(), 0usize));
    let mut visited = 0usize;

    while let Some((rel, abs, depth)) = queue.pop_front() {
        if visited >= MAX_DIRS {
            break;
        }
        visited += 1;

        if verify_real_git_dir(&abs).await {
            repos.push((rel.clone(), abs.clone()));
        }

        if depth >= MAX_DEPTH {
            continue;
        }
        let Ok(mut rd) = fs::read_dir(&abs).await else {
            continue;
        };
        let mut children = Vec::new();
        while let Ok(Some(entry)) = rd.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let Ok(ft) = entry.file_type().await else {
                continue;
            };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            children.push((name, entry.path()));
        }
        children.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, child_abs) in children {
            let child_rel = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            queue.push_back((child_rel, child_abs, depth + 1));
        }
    }

    repos.sort_by(|a, b| a.0.cmp(&b.0));
    repos
}

fn porcelain_kind(xy: &str) -> &'static str {
    let bytes = xy.as_bytes();
    let x = bytes.first().copied().unwrap_or(b'.');
    let y = bytes.get(1).copied().unwrap_or(b'.');
    if x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D') {
        "conflicted"
    } else if x == b'R' || y == b'R' {
        "renamed"
    } else if x == b'C' || y == b'C' {
        "added"
    } else if x == b'D' || y == b'D' {
        "deleted"
    } else if x == b'A' || y == b'A' {
        "added"
    } else {
        "modified"
    }
}

async fn count_untracked_lines(repo_dir: &Path, rel_path: &str) -> Option<u32> {
    let full = repo_dir.join(rel_path);
    let meta = fs::symlink_metadata(&full).await.ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_WORKSPACE_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(&full).await.ok()?;
    if is_binary_bytes(&bytes) {
        return None;
    }
    if bytes.is_empty() {
        return Some(0);
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    let lines = if bytes.last() == Some(&b'\n') {
        newlines
    } else {
        newlines + 1
    };
    Some(lines.min(u32::MAX as usize) as u32)
}

async fn inspect_single_git_repo(
    workspaces_dir: &Path,
    repo_dir: &Path,
    rel_root: &str,
) -> Option<WorkspaceGitRepoEntryDto> {
    if !is_inside_git_work_tree(workspaces_dir, repo_dir).await {
        return None;
    }

    let status_out = run_git_non_executing(
        workspaces_dir,
        repo_dir,
        &["status", "--porcelain=v2", "-b", "-uall", "-z"],
    )
    .await?;
    if !status_out.status.success() {
        return None;
    }

    let mut branch = String::new();
    let mut commit = String::new();
    let mut has_head = false;
    let mut upstream: Option<String> = None;
    let mut ahead: Option<u32> = None;
    let mut behind: Option<u32> = None;
    let mut renamed_from: BTreeMap<String, String> = BTreeMap::new();
    let mut status_by_path: BTreeMap<String, String> = BTreeMap::new();
    let mut line_stats_by_path: BTreeMap<String, WorkspaceGitLineStatsDto> = BTreeMap::new();
    let mut staged_added: Vec<String> = Vec::new();
    let mut head_candidate_paths: Vec<String> = Vec::new();
    let mut untracked_paths: Vec<String> = Vec::new();

    let status_text = String::from_utf8_lossy(&status_out.stdout);
    let mut tokens = status_text.split('\0').filter(|s| !s.is_empty());
    while let Some(token) = tokens.next() {
        if let Some(oid) = token.strip_prefix("# branch.oid ") {
            if oid == "(initial)" {
                has_head = false;
                commit = "unborn".to_string();
            } else {
                has_head = true;
                commit = oid.to_string();
            }
        } else if let Some(head_name) = token.strip_prefix("# branch.head ") {
            branch = if head_name == "(detached)" {
                "HEAD".to_string()
            } else {
                head_name.to_string()
            };
        } else if let Some(up) = token.strip_prefix("# branch.upstream ") {
            upstream = Some(up.to_string());
        } else if let Some(ab) = token.strip_prefix("# branch.ab ") {
            for part in ab.split_whitespace() {
                if let Some(val) = part.strip_prefix('+') {
                    ahead = val.parse::<u32>().ok();
                } else if let Some(val) = part.strip_prefix('-') {
                    behind = val.parse::<u32>().ok();
                }
            }
        } else if token.starts_with("1 ") {
            let parts: Vec<&str> = token.splitn(9, ' ').collect();
            if parts.len() == 9 {
                let xy = parts[1];
                let path = parts[8];
                status_by_path.insert(path.to_string(), porcelain_kind(xy).to_string());
                if xy.starts_with('A') {
                    staged_added.push(path.to_string());
                } else {
                    head_candidate_paths.push(path.to_string());
                }
            }
        } else if token.starts_with("2 ") {
            let parts: Vec<&str> = token.splitn(10, ' ').collect();
            if parts.len() == 10 {
                let xy = parts[1];
                let new_path = parts[9];
                if let Some(orig_path) = tokens.next() {
                    status_by_path.insert(new_path.to_string(), porcelain_kind(xy).to_string());
                    if xy.contains('R') {
                        renamed_from.insert(new_path.to_string(), orig_path.to_string());
                        head_candidate_paths.push(orig_path.to_string());
                    } else if xy.starts_with('C') {
                        staged_added.push(new_path.to_string());
                        head_candidate_paths.push(orig_path.to_string());
                    }
                }
            }
        } else if token.starts_with("u ") {
            let parts: Vec<&str> = token.splitn(11, ' ').collect();
            if parts.len() == 11 {
                let path = parts[10];
                status_by_path.insert(path.to_string(), "conflicted".to_string());
                head_candidate_paths.push(path.to_string());
            }
        } else if let Some(path) = token.strip_prefix("? ") {
            status_by_path.insert(path.to_string(), "untracked".to_string());
            untracked_paths.push(path.to_string());
        }
    }

    let too_many = status_by_path.len() > MAX_WORKSPACE_TREE_ENTRIES;

    // Real diff line counts via `git diff --numstat -z HEAD --` (or cached when unborn).
    let diff_args: &[&str] = if has_head {
        &["diff", "--numstat", "-z", "HEAD", "--"]
    } else {
        &["diff", "--numstat", "-z", "--cached", "--"]
    };
    if let Some(diff_out) = run_git_non_executing(workspaces_dir, repo_dir, diff_args).await
        && diff_out.status.success()
    {
        let diff_text = String::from_utf8_lossy(&diff_out.stdout);
        let mut dtokens = diff_text.split('\0').filter(|s| !s.is_empty());
        while let Some(tok) = dtokens.next() {
            let parts: Vec<&str> = tok.splitn(3, '\t').collect();
            if parts.len() != 3 {
                continue;
            }
            let added = parts[0].parse::<u32>().ok();
            let removed = parts[1].parse::<u32>().ok();
            let path = if parts[2].is_empty() {
                // Rename entry: `<add>\t<del>\t\0<old>\0<new>\0`
                let _old = dtokens.next();
                dtokens.next()
            } else {
                Some(parts[2])
            };
            if let (Some(a), Some(r), Some(p)) = (added, removed, path) {
                line_stats_by_path.insert(
                    p.to_string(),
                    WorkspaceGitLineStatsDto {
                        added: a,
                        removed: r,
                    },
                );
            }
        }
    }

    for rel_path in untracked_paths.into_iter().take(200) {
        if let Some(lines) = count_untracked_lines(repo_dir, &rel_path).await {
            line_stats_by_path.insert(
                rel_path,
                WorkspaceGitLineStatsDto {
                    added: lines,
                    removed: 0,
                },
            );
        }
    }

    let mut ignored_paths = Vec::new();
    if let Some(ignored_out) = run_git_non_executing(
        workspaces_dir,
        repo_dir,
        &["status", "--ignored", "--porcelain", "-z"],
    )
    .await
        && ignored_out.status.success()
    {
        let ignored_text = String::from_utf8_lossy(&ignored_out.stdout);
        for token in ignored_text.split('\0').filter(|s| !s.is_empty()) {
            if let Some(path) = token.strip_prefix("!! ") {
                ignored_paths.push(path.to_string());
            }
        }
    }

    let mut head_files = BTreeMap::new();
    if has_head {
        if let Some(ls_out) = run_git_non_executing(
            workspaces_dir,
            repo_dir,
            &["ls-tree", "-r", "--name-only", "-z", "HEAD"],
        )
        .await
            && ls_out.status.success()
        {
            let ls_text = String::from_utf8_lossy(&ls_out.stdout);
            for path in ls_text.split('\0').filter(|s| !s.is_empty()) {
                if !head_candidate_paths.iter().any(|p| p == path) {
                    head_candidate_paths.push(path.to_string());
                }
            }
        }

        head_candidate_paths.sort();
        head_candidate_paths.dedup();
        for rel_path in head_candidate_paths
            .into_iter()
            .take(MAX_WORKSPACE_TREE_ENTRIES)
        {
            if let Some(text) = git_show_head_text(workspaces_dir, repo_dir, &rel_path).await {
                head_files.insert(rel_path, text);
            }
        }
    }

    staged_added.sort();
    staged_added.dedup();
    ignored_paths.sort();
    ignored_paths.dedup();

    Some(WorkspaceGitRepoEntryDto {
        root: rel_root.to_string(),
        branch,
        commit,
        upstream,
        ahead,
        behind,
        too_many,
        head_files,
        renamed_from,
        status_by_path,
        line_stats_by_path,
        ignored_paths,
        staged_added,
    })
}

/// Verify `lstat(<ws_root>)` and `lstat(<ws_root>/.git)` are real directories (not symlinks, §7.1).
async fn verify_real_git_dir(ws_root: &Path) -> bool {
    let Ok(ws_meta) = fs::symlink_metadata(ws_root).await else {
        return false;
    };
    if ws_meta.file_type().is_symlink() || !ws_meta.is_dir() {
        return false;
    }
    let Ok(git_meta) = fs::symlink_metadata(ws_root.join(".git")).await else {
        return false;
    };
    !git_meta.file_type().is_symlink() && git_meta.is_dir()
}

/// Execute `git` strictly in non-executing mode (§7.1).
async fn run_git_non_executing(
    workspaces_dir: &Path,
    root: &Path,
    args: &[&str],
) -> Option<std::process::Output> {
    let ceiling =
        std::fs::canonicalize(workspaces_dir).unwrap_or_else(|_| workspaces_dir.to_path_buf());
    Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
            "-c",
            "protocol.ext.allow=never",
            "-C",
        ])
        .arg(root)
        .args(args)
        .output()
        .await
        .ok()
}

async fn is_inside_git_work_tree(workspaces_dir: &Path, root: &Path) -> bool {
    if !verify_real_git_dir(root).await {
        return false;
    }
    let Some(out) = run_git_non_executing(
        workspaces_dir,
        root,
        &["rev-parse", "--is-inside-work-tree"],
    )
    .await
    else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
}

async fn git_show_head_text(workspaces_dir: &Path, root: &Path, rel_path: &str) -> Option<String> {
    let spec = format!("HEAD:{rel_path}");
    let out = run_git_non_executing(workspaces_dir, root, &["show", &spec]).await?;
    if !out.status.success() {
        return None;
    }
    if out.stdout.len() as u64 > MAX_WORKSPACE_FILE_BYTES || is_binary_bytes(&out.stdout) {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// Inspect Git repository status in non-executing mode for each real repo in the workspace (§7.1).
pub async fn get_workspace_git_repo(
    workspaces_dir: &Path,
    thread_id: &str,
) -> FedResult<WorkspaceGitRepoDto> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let Ok(ws_meta) = fs::symlink_metadata(&ws_dir).await else {
        return Ok(fallback_git_repo());
    };
    if ws_meta.file_type().is_symlink() || !ws_meta.is_dir() {
        return Ok(fallback_git_repo());
    }
    let Ok(canon_root) = fs::canonicalize(&ws_dir).await else {
        return Ok(fallback_git_repo());
    };

    let discovered = discover_git_repo_roots(&canon_root).await;
    if discovered.is_empty() {
        return Ok(fallback_git_repo());
    }

    let mut repos = Vec::with_capacity(discovered.len());
    for (rel_root, abs_dir) in discovered {
        if let Some(entry) = inspect_single_git_repo(workspaces_dir, &abs_dir, &rel_root).await {
            repos.push(entry);
        }
    }
    if repos.is_empty() {
        return Ok(fallback_git_repo());
    }

    if let Some(root_entry) = repos.iter().find(|r| r.root.is_empty()).cloned() {
        Ok(WorkspaceGitRepoDto {
            is_git_repo: true,
            branch: root_entry.branch,
            commit: root_entry.commit,
            upstream: root_entry.upstream,
            ahead: root_entry.ahead,
            behind: root_entry.behind,
            head_files: root_entry.head_files,
            renamed_from: root_entry.renamed_from,
            status_by_path: root_entry.status_by_path,
            line_stats_by_path: root_entry.line_stats_by_path,
            ignored_paths: root_entry.ignored_paths,
            staged_added: root_entry.staged_added,
            repos,
        })
    } else {
        let mut dto = fallback_git_repo();
        dto.repos = repos;
        Ok(dto)
    }
}

/// Find the deepest enclosing real git repository inside `canon_root` for `clean_rel`.
async fn find_enclosing_git_repo(
    workspaces_dir: &Path,
    canon_root: &Path,
    clean_rel: &str,
) -> Option<(PathBuf, String)> {
    let parts: Vec<&str> = clean_rel.split('/').collect();
    if parts.is_empty() {
        return None;
    }
    // Check deepest ancestor directory first down to workspace root.
    for dir_depth in (0..parts.len()).rev() {
        let mut candidate = canon_root.to_path_buf();
        for seg in &parts[..dir_depth] {
            candidate.push(seg);
        }
        if is_inside_git_work_tree(workspaces_dir, &candidate).await {
            let inner_rel = parts[dir_depth..].join("/");
            return Some((candidate, inner_rel));
        }
    }
    None
}

/// Read the `HEAD` committed content of a single workspace-relative file in non-executing mode.
pub async fn read_workspace_git_head_file(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
) -> FedResult<GitHeadFileDto> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let Ok(ws_meta) = fs::symlink_metadata(&ws_dir).await else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };
    if ws_meta.file_type().is_symlink() || !ws_meta.is_dir() {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    }
    let Ok(canon_root) = fs::canonicalize(&ws_dir).await else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };

    let Some((repo_dir, inner_rel)) =
        find_enclosing_git_repo(workspaces_dir, &canon_root, &clean_rel).await
    else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };

    let Some(head_ok) = run_git_non_executing(
        workspaces_dir,
        &repo_dir,
        &["rev-parse", "--verify", "HEAD"],
    )
    .await
    else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };
    if !head_ok.status.success() {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    }

    let spec = format!("HEAD:{inner_rel}");
    let Some(out) = run_git_non_executing(workspaces_dir, &repo_dir, &["show", &spec]).await else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };
    if !out.status.success() {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    }
    if out.stdout.len() as u64 > MAX_WORKSPACE_FILE_BYTES {
        return Err(FedError::PayloadTooLarge(format!(
            "HEAD file '{clean_rel}' exceeds maximum size of {MAX_WORKSPACE_FILE_BYTES} bytes"
        )));
    }
    if is_binary_bytes(&out.stdout) {
        return Err(FedError::BadRequest(format!(
            "HEAD file '{clean_rel}' is binary or not valid UTF-8"
        )));
    }
    let text = String::from_utf8(out.stdout)
        .map_err(|_| FedError::BadRequest(format!("HEAD file '{clean_rel}' is not valid UTF-8")))?;

    Ok(GitHeadFileDto {
        path: clean_rel,
        exists: true,
        content: Some(text),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;
    use tempfile::tempdir;

    fn git_sync(dir: &Path, args: &[&str]) {
        let out = StdCommand::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn sanitize_rel_path_rejects_traversal_drive_and_git_internals() {
        for bad in [
            "",
            "   ",
            "../etc/passwd",
            "a/../../etc/passwd",
            "/abs/path.txt",
            "/",
            "C:foo.txt",
            "foo\\bar.txt",
            "foo\0bar.txt",
            ".",
            "./NOTES.md",
            "src/./main.rs",
            "..",
            ".git",
            ".git/config",
            "sub/.git/config",
            ".git/hooks/pre-commit",
        ] {
            assert!(
                sanitize_rel_path(bad).is_err(),
                "expected sanitize_rel_path({bad:?}) to fail"
            );
        }

        assert_eq!(sanitize_rel_path("NOTES.md").unwrap(), "NOTES.md");
        assert!(sanitize_rel_path("rtl//cache_ctrl.sv/").is_err());
        assert_eq!(
            sanitize_rel_path("rtl/cache_ctrl.sv").unwrap(),
            "rtl/cache_ctrl.sv"
        );
        assert_eq!(
            sanitize_rel_path(" .chobits/thread.json ").unwrap(),
            ".chobits/thread.json"
        );
    }

    #[test]
    fn dtos_serialize_as_camel_case() {
        let file = WorkspaceFileDto {
            path: "NOTES.md".into(),
            content: Some("hi".into()),
            saved_content: Some("hi".into()),
            size_bytes: 2,
            is_binary: false,
            too_large: false,
            updated_at: "2026-01-01T00:00:00Z".into(),
            etag: content_etag("hi"),
        };
        let v = serde_json::to_value(&file).unwrap();
        assert!(v.get("savedContent").is_some());
        assert!(v.get("sizeBytes").is_some());
        assert!(v.get("isBinary").is_some());
        assert!(v.get("tooLarge").is_some());
        assert!(v.get("updatedAt").is_some());
        assert!(v.get("saved_content").is_none());

        let meta_only = WorkspaceFileDto {
            path: "blob.bin".into(),
            content: None,
            saved_content: None,
            size_bytes: 4,
            is_binary: true,
            too_large: false,
            updated_at: "2026-01-01T00:00:00Z".into(),
            etag: format!("\"{}\"", sha256_hex(b"\x00\x01\x02\xff")),
        };
        let mv = serde_json::to_value(&meta_only).unwrap();
        assert!(mv.get("content").is_none());
        assert!(mv.get("savedContent").is_none());
        assert_eq!(mv.get("sizeBytes").and_then(|x| x.as_u64()), Some(4));
        assert_eq!(mv.get("isBinary").and_then(|x| x.as_bool()), Some(true));
        assert_eq!(mv.get("tooLarge").and_then(|x| x.as_bool()), Some(false));

        let repo = fallback_git_repo();
        let rv = serde_json::to_value(&repo).unwrap();
        assert_eq!(rv.get("isGitRepo").and_then(|x| x.as_bool()), Some(false));
        assert!(rv.get("headFiles").is_some());
        assert!(rv.get("renamedFrom").is_some());
        assert!(rv.get("ignoredPaths").is_some());
        assert!(rv.get("stagedAdded").is_some());
    }

    #[test]
    fn utf8_binary_detector_handles_multibyte_chunk_boundaries() {
        let sample = "hello é 世界 😀 end".as_bytes();
        // Split 1 byte at a time
        let mut d1 = Utf8BinaryDetector::new();
        for b in sample {
            d1.update(std::slice::from_ref(b));
        }
        assert!(!d1.finish());

        // Split 2 bytes at a time
        let mut d2 = Utf8BinaryDetector::new();
        for chunk in sample.chunks(2) {
            d2.update(chunk);
        }
        assert!(!d2.finish());

        // NUL byte
        let mut d_nul = Utf8BinaryDetector::new();
        d_nul.update(b"abc");
        d_nul.update(b"\x00def");
        assert!(d_nul.finish());

        // Truncated multibyte at EOF
        let mut d_trunc = Utf8BinaryDetector::new();
        d_trunc.update(b"abc\xE4\xB8");
        assert!(d_trunc.finish());

        // Invalid continuation byte across chunk boundary
        let mut d_bad = Utf8BinaryDetector::new();
        d_bad.update(b"abc\xF0\x9F");
        d_bad.update(b"!!");
        assert!(d_bad.finish());
    }

    #[tokio::test]
    async fn workspace_crud_tree_rename_and_batch_delete() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let tid = "thread@site-a";

        let ws = ensure_thread_workspace_dir(root, tid, Some("Investigate AXI bug"), Some("AXI4"))
            .await
            .unwrap();
        assert!(ws.ends_with("thread_at_site-a"));
        assert!(ws.join("NOTES.md").is_file());
        assert!(ws.join(".chobits/thread.json").is_file());

        write_workspace_file(root, tid, "NOTES.md", "edited notes")
            .await
            .unwrap();
        ensure_thread_workspace_dir(root, tid, Some("Overwrite"), Some("Other"))
            .await
            .unwrap();
        let notes = read_workspace_file(root, tid, "NOTES.md").await.unwrap();
        assert_eq!(notes.content.as_deref(), Some("edited notes"));
        assert_eq!(notes.saved_content.as_deref(), Some("edited notes"));
        assert_eq!(notes.size_bytes, "edited notes".len() as u64);
        assert!(!notes.is_binary);
        assert!(!notes.too_large);

        create_workspace_folder(root, tid, "empty/nested")
            .await
            .unwrap();
        write_workspace_file(root, tid, "src/lib.rs", "pub fn hi() {}\n")
            .await
            .unwrap();
        tokio::fs::create_dir_all(ws.join("node_modules/pkg"))
            .await
            .unwrap();
        tokio::fs::write(ws.join("node_modules/pkg/index.js"), b"module.exports = 1;")
            .await
            .unwrap();
        tokio::fs::write(ws.join("blob.bin"), b"\x00\x01\x02\xff")
            .await
            .unwrap();
        // Hidden temporary upload files must be excluded from listings.
        tokio::fs::write(ws.join(".chobits-upload-1234.part"), b"partial")
            .await
            .unwrap();

        let tree = list_workspace_tree(root, tid).await.unwrap();
        let file_paths: Vec<&str> = tree.files.iter().map(|f| f.path.as_str()).collect();
        assert!(file_paths.contains(&"NOTES.md"));
        assert!(file_paths.contains(&".chobits/thread.json"));
        assert!(file_paths.contains(&"src/lib.rs"));
        assert!(!file_paths.iter().any(|p| p.contains("node_modules")));
        assert!(!file_paths.contains(&".chobits-upload-1234.part"));
        assert!(file_paths.contains(&"blob.bin"));
        let blob_entry = tree.files.iter().find(|f| f.path == "blob.bin").unwrap();
        assert!(blob_entry.is_binary);
        assert!(!blob_entry.too_large);
        assert_eq!(blob_entry.size_bytes, 4);
        assert!(blob_entry.content.is_none());
        assert!(blob_entry.saved_content.is_none());
        assert_eq!(
            blob_entry.etag,
            format!("\"{}\"", sha256_hex(b"\x00\x01\x02\xff"))
        );
        let notes_entry = tree.files.iter().find(|f| f.path == "NOTES.md").unwrap();
        assert!(!notes_entry.is_binary);
        assert!(notes_entry.content.is_none());
        assert_eq!(notes_entry.etag, content_etag("edited notes"));
        assert_eq!(tree.folders, vec!["empty/nested".to_string()]);

        rename_workspace_entry(root, tid, "src/lib.rs", "src/mod.rs")
            .await
            .unwrap();
        assert!(read_workspace_file(root, tid, "src/lib.rs").await.is_err());
        assert_eq!(
            read_workspace_file(root, tid, "src/mod.rs")
                .await
                .unwrap()
                .content
                .as_deref(),
            Some("pub fn hi() {}\n")
        );
        assert!(matches!(
            rename_workspace_entry(root, tid, "src/mod.rs", "NOTES.md").await,
            Err(FedError::Conflict { .. })
        ));
        assert!(
            rename_workspace_entry(root, tid, "src", "src/sub")
                .await
                .is_err()
        );

        assert!(
            delete_workspace_entries(root, tid, &["NOTES.md".into(), "../escape".into()])
                .await
                .is_err()
        );
        assert!(read_workspace_file(root, tid, "NOTES.md").await.is_ok());

        delete_workspace_entries(
            root,
            tid,
            &[
                "src".into(),
                "src/mod.rs".into(),
                "empty".into(),
                "blob.bin".into(),
            ],
        )
        .await
        .unwrap();
        let tree_after = list_workspace_tree(root, tid).await.unwrap();
        let after_paths: Vec<&str> = tree_after.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(after_paths, vec![".chobits/thread.json", "NOTES.md"]);
        assert!(tree_after.folders.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_escape_and_symlink_git_dir_are_rejected() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside.txt");
        tokio::fs::write(&outside, "secret").await.unwrap();
        let outside_dir = tmp.path().join("outside_dir");
        tokio::fs::create_dir_all(&outside_dir).await.unwrap();

        let workspaces_dir = tmp.path().join("workspaces");
        let ws = ensure_thread_workspace_dir(&workspaces_dir, "th-sym", None, None)
            .await
            .unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("leak.txt")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, ws.join("link_dir")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, ws.join(".git")).unwrap();

        // Even internal symlinks are rejected by RESOLVE_NO_SYMLINKS
        std::os::unix::fs::symlink(ws.join("NOTES.md"), ws.join("internal_sym.md")).unwrap();

        assert!(
            read_workspace_file(&workspaces_dir, "th-sym", "leak.txt")
                .await
                .is_err()
        );
        assert!(
            read_workspace_file(&workspaces_dir, "th-sym", "internal_sym.md")
                .await
                .is_err()
        );
        assert!(
            write_workspace_file(&workspaces_dir, "th-sym", "leak.txt", "overwrite")
                .await
                .is_err()
        );
        assert!(
            write_workspace_file(&workspaces_dir, "th-sym", "link_dir/pwn.txt", "overwrite")
                .await
                .is_err()
        );
        let tree = list_workspace_tree(&workspaces_dir, "th-sym")
            .await
            .unwrap();
        assert!(!tree.files.iter().any(|f| f.path == "leak.txt"));

        // Symlinked .git must return is_git_repo: false
        let repo = get_workspace_git_repo(&workspaces_dir, "th-sym")
            .await
            .unwrap();
        assert!(!repo.is_git_repo);
    }

    #[tokio::test]
    async fn git_repo_status_renames_ignored_and_head_files() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let tid = "th-git";
        let ws = ensure_thread_workspace_dir(root, tid, Some("Initial"), Some("Git Test"))
            .await
            .unwrap();

        git_sync(&ws, &["init", "-b", "main"]);
        git_sync(&ws, &["config", "user.email", "test@chobits.local"]);
        git_sync(&ws, &["config", "user.name", "Chobits Test"]);

        tokio::fs::write(ws.join(".gitignore"), ".chobits/\n*.log\n")
            .await
            .unwrap();
        tokio::fs::write(ws.join("keep.txt"), "v1 keep\n")
            .await
            .unwrap();
        tokio::fs::write(ws.join("old_name.txt"), "rename me\n")
            .await
            .unwrap();
        tokio::fs::write(ws.join("remove_me.txt"), "gone soon\n")
            .await
            .unwrap();
        git_sync(
            &ws,
            &[
                "add",
                ".gitignore",
                "NOTES.md",
                "keep.txt",
                "old_name.txt",
                "remove_me.txt",
            ],
        );
        git_sync(&ws, &["commit", "-m", "initial commit"]);

        tokio::fs::write(ws.join("keep.txt"), "v2 modified\n")
            .await
            .unwrap();
        git_sync(&ws, &["mv", "old_name.txt", "new_name.txt"]);
        tokio::fs::write(ws.join("added.txt"), "staged new file\n")
            .await
            .unwrap();
        git_sync(&ws, &["add", "added.txt"]);
        tokio::fs::remove_file(ws.join("remove_me.txt"))
            .await
            .unwrap();
        tokio::fs::write(ws.join("run.log"), "ignored output\n")
            .await
            .unwrap();

        let repo = get_workspace_git_repo(root, tid).await.unwrap();
        assert!(repo.is_git_repo);
        assert_eq!(repo.branch, "main");
        assert_ne!(repo.commit, "untracked");
        assert_ne!(repo.commit, "unborn");
        assert_eq!(
            repo.head_files.get("keep.txt").map(String::as_str),
            Some("v1 keep\n")
        );
        assert_eq!(
            repo.renamed_from.get("new_name.txt").map(String::as_str),
            Some("old_name.txt")
        );
        assert_eq!(repo.staged_added, vec!["added.txt".to_string()]);
        assert!(repo.ignored_paths.contains(&".chobits/".to_string()));
        assert!(repo.ignored_paths.contains(&"run.log".to_string()));

        let head_keep = read_workspace_git_head_file(root, tid, "keep.txt")
            .await
            .unwrap();
        assert!(head_keep.exists);
        assert_eq!(head_keep.content.as_deref(), Some("v1 keep\n"));

        assert!(
            read_workspace_git_head_file(root, tid, ".git/config")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn non_git_and_multi_nested_git_repos_are_isolated() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let tid = "multi-repo";
        let ws = ensure_thread_workspace_dir(root, tid, Some("Multi repo"), None)
            .await
            .unwrap();

        // Non-git workspace returns empty branch/commit/repos/status.
        let empty = get_workspace_git_repo(root, tid).await.unwrap();
        assert!(!empty.is_git_repo);
        assert!(empty.branch.is_empty());
        assert!(empty.commit.is_empty());
        assert!(empty.repos.is_empty());
        assert!(empty.status_by_path.is_empty());

        // Create two independent nested git repos plus a non-git sibling.
        let repo_a = ws.join("repo-a");
        let repo_b = ws.join("repo-b");
        let plain_dir = ws.join("notes-dir");
        tokio::fs::create_dir_all(&repo_a).await.unwrap();
        tokio::fs::create_dir_all(&repo_b).await.unwrap();
        tokio::fs::create_dir_all(&plain_dir).await.unwrap();
        tokio::fs::write(plain_dir.join("note.txt"), "not tracked by git\n")
            .await
            .unwrap();

        for (dir, branch, file, v1, v2) in [
            (&repo_a, "main", "a.txt", "line1\n", "line1\nline2\n"),
            (&repo_b, "feat", "b.txt", "x\ny\n", "x\nz\n"),
        ] {
            let init = |args: &[&str]| {
                std::process::Command::new("git")
                    .current_dir(dir)
                    .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                    .args(args)
                    .output()
                    .unwrap()
            };
            assert!(init(&["init", "-b", branch]).status.success());
            tokio::fs::write(dir.join(file), v1).await.unwrap();
            assert!(init(&["add", file]).status.success());
            assert!(init(&["commit", "-m", "init"]).status.success());
            tokio::fs::write(dir.join(file), v2).await.unwrap();
        }

        let dto = get_workspace_git_repo(root, tid).await.unwrap();
        assert!(!dto.is_git_repo);
        assert!(dto.branch.is_empty());
        assert!(dto.status_by_path.is_empty());
        assert_eq!(dto.repos.len(), 2);

        let ra = dto.repos.iter().find(|r| r.root == "repo-a").unwrap();
        assert_eq!(ra.branch, "main");
        assert_eq!(
            ra.status_by_path.get("a.txt").map(String::as_str),
            Some("modified")
        );
        assert_eq!(
            ra.line_stats_by_path
                .get("a.txt")
                .map(|s| (s.added, s.removed)),
            Some((1, 0))
        );

        let rb = dto.repos.iter().find(|r| r.root == "repo-b").unwrap();
        assert_eq!(rb.branch, "feat");
        assert_eq!(
            rb.status_by_path.get("b.txt").map(String::as_str),
            Some("modified")
        );
        assert_eq!(
            rb.line_stats_by_path
                .get("b.txt")
                .map(|s| (s.added, s.removed)),
            Some((1, 1))
        );

        let head_a = read_workspace_git_head_file(root, tid, "repo-a/a.txt")
            .await
            .unwrap();
        assert!(head_a.exists);
        assert_eq!(head_a.content.as_deref(), Some("line1\n"));

        let head_plain = read_workspace_git_head_file(root, tid, "notes-dir/note.txt")
            .await
            .unwrap();
        assert!(!head_plain.exists);
    }

    #[tokio::test]
    async fn large_file_listing_and_binary_streaming_write_read_and_import() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspaces");
        let stage_dir = tmp.path().join("staging");
        std::fs::create_dir_all(&stage_dir).unwrap();
        let tid = "th-large-bin";
        let ws = ensure_thread_workspace_dir(&root, tid, None, None)
            .await
            .unwrap();

        // Create a > 512 KiB UTF-8 text file with multi-byte characters spanning 64 KiB boundaries.
        let mut large_text = String::with_capacity((MAX_WORKSPACE_FILE_BYTES as usize) + 4096);
        let chunk = "0123456789abcdef😀世界\n";
        while (large_text.len() as u64) <= MAX_WORKSPACE_FILE_BYTES + 1024 {
            large_text.push_str(chunk);
        }
        tokio::fs::write(ws.join("big.txt"), large_text.as_bytes())
            .await
            .unwrap();

        // List tree includes big.txt with too_large = true, is_binary = false, content = None, valid ETag.
        let tree = list_workspace_tree(&root, tid).await.unwrap();
        let big = tree.files.iter().find(|f| f.path == "big.txt").unwrap();
        assert!(big.too_large);
        assert!(!big.is_binary);
        assert_eq!(big.size_bytes, large_text.len() as u64);
        assert!(big.content.is_none());
        assert_eq!(
            big.etag,
            format!("\"{}\"", sha256_hex(large_text.as_bytes()))
        );

        // JSON editor read rejects > 512 KiB with 413 PayloadTooLarge, while binary read streams it.
        assert!(matches!(
            read_workspace_file(&root, tid, "big.txt").await,
            Err(FedError::PayloadTooLarge(_))
        ));
        let mut opened_big = open_workspace_file_binary_read(&root, tid, "big.txt")
            .await
            .unwrap();
        assert_eq!(opened_big.etag, big.etag);
        assert_eq!(opened_big.size_bytes, large_text.len() as u64);
        let mut read_back = Vec::new();
        opened_big.file.read_to_end(&mut read_back).unwrap();
        assert_eq!(read_back, large_text.as_bytes());

        // Binary streaming write with If-None-Match: * into nested dir
        let bin_payload: Vec<u8> = (0..(150 * 1024 + 13)).map(|i| (i % 256) as u8).collect();
        let bin_sha = sha256_hex(&bin_payload);
        let (stage, mut f) =
            begin_staged_workspace_upload(&root, tid, "uploads/sample.bin").unwrap();
        f.write_all(&bin_payload).unwrap();
        f.flush().unwrap();
        drop(f);
        let created = stage
            .commit(
                BinaryWritePrecondition::IfNoneMatchAny,
                bin_payload.len() as u64,
                &bin_sha,
                true,
                "2026-12-29T00:00:00Z".into(),
            )
            .unwrap();
        assert_eq!(created.path, "uploads/sample.bin");
        assert!(created.is_binary);
        assert!(!created.too_large);
        assert_eq!(created.size_bytes, bin_payload.len() as u64);
        assert_eq!(created.etag, format!("\"{bin_sha}\""));

        // Second If-None-Match: * returns 409 Conflict and cleans up temp file
        let (stage_dup, mut f_dup) =
            begin_staged_workspace_upload(&root, tid, "uploads/sample.bin").unwrap();
        f_dup.write_all(b"other").unwrap();
        drop(f_dup);
        let dup_sha = sha256_hex(b"other");
        assert!(matches!(
            stage_dup.commit(
                BinaryWritePrecondition::IfNoneMatchAny,
                5,
                &dup_sha,
                false,
                "2026-12-29T00:00:00Z".into(),
            ),
            Err(FedError::Conflict { .. })
        ));
        // Confirm no leftover .chobits-upload-*.part files exist
        for entry in std::fs::read_dir(ws.join("uploads")).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!is_temp_upload_file(&name), "leftover temp file: {name}");
        }

        // Confirm existing file content was left intact after 409 Conflict
        assert_eq!(
            std::fs::read(ws.join("uploads/sample.bin")).unwrap(),
            bin_payload
        );
    }
}

/// Resolve `<workspaces_dir>/<workspace_id>` validating `workspace_id` is a canonical lowercase UUIDv4.
pub fn thread_workspace_dir_by_uuid(workspaces_dir: &Path, workspace_id: uuid::Uuid) -> PathBuf {
    workspaces_dir.join(workspace_id.hyphenated().to_string())
}

/// Ensure `<workspaces_dir>/<workspace_id>` exists with mode `0700`.
pub fn ensure_workspace_uuid_dir_on_disk(
    workspaces_dir: &Path,
    workspace_id: uuid::Uuid,
) -> FedResult<PathBuf> {
    let dir = thread_workspace_dir_by_uuid(workspaces_dir, workspace_id);
    ensure_dir_0700(&dir)?;
    Ok(dir)
}

/// RAII guard that cleans up only the per-attempt staging directory on failure/drop.
struct StageCleanupGuard {
    path: PathBuf,
    disarmed: bool,
}

impl StageCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for StageCleanupGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

async fn verify_git_head(dir: &Path) -> FedResult<String> {
    let wt = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["rev-parse", "--is-inside-work-tree"])
            .output(),
    )
    .await
    .map_err(|_| FedError::Unavailable("git rev-parse timed out".into()))?
    .map_err(|e| FedError::Internal(e.into()))?;
    if !wt.status.success() || String::from_utf8_lossy(&wt.stdout).trim() != "true" {
        let stderr = String::from_utf8_lossy(&wt.stderr);
        return Err(FedError::BadRequest(format!(
            "Workspace is not a valid git work tree: {}",
            stderr.trim()
        )));
    }

    let head = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["rev-parse", "HEAD"])
            .output(),
    )
    .await
    .map_err(|_| FedError::Unavailable("git rev-parse timed out".into()))?
    .map_err(|e| FedError::Internal(e.into()))?;
    if !head.status.success() {
        let stderr = String::from_utf8_lossy(&head.stderr);
        return Err(FedError::BadRequest(format!(
            "git rev-parse HEAD failed: {}",
            stderr.trim()
        )));
    }
    let commit = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    if commit.is_empty() {
        return Err(FedError::BadRequest(
            "git rev-parse HEAD returned empty commit".into(),
        ));
    }
    Ok(commit)
}

async fn resolve_git_head_ref(dir: &Path) -> Option<String> {
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["symbolic-ref", "--short", "HEAD"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if name.is_empty() || validate_git_ref(&name).is_err() {
        return None;
    }
    Some(name)
}

/// Clone a safe remote Git URL into a caller-supplied private staging directory (`0700`)
/// and verify its `HEAD` commit and resolved branch ref (`docs/server-spec.md` §7.1, §7.4).
/// Cleans up `stage_dir` on failure; leaves `stage_dir` intact on success for atomic publication.
pub(crate) async fn init_staged_workspace_git(
    stage_dir: &Path,
    repo_url: &str,
    requested_ref: Option<&str>,
    shallow: bool,
    credential: super::repositories::Credential,
) -> FedResult<(Option<String>, String)> {
    let url = validate_git_repo_url(repo_url)?;
    let clean_ref = requested_ref.map(str::trim).filter(|s| !s.is_empty());
    if let Some(branch) = clean_ref {
        validate_git_ref(branch)?;
    }

    create_dir_0700_single(stage_dir)?;
    let mut stage_guard = StageCleanupGuard::new(stage_dir.to_path_buf());

    let mut git = super::repositories::RemoteGit::new(credential)?;
    git.command.arg("clone");
    if shallow {
        git.command.args(["--depth", "1"]);
    }
    if let Some(branch) = clean_ref {
        git.command.args(["--branch", branch]);
    }
    // RemoteGit runs from a private directory, independent of the server cwd.
    let destination = std::path::absolute(stage_dir).map_err(|e| FedError::Internal(e.into()))?;
    git.command.arg("--").arg(&url).arg(destination);
    git.run(120).await?;
    drop(git);

    let commit = verify_git_head(stage_dir).await?;
    let resolved_ref = match clean_ref {
        Some(branch) => Some(branch.to_owned()),
        None => resolve_git_head_ref(stage_dir).await,
    };

    stage_guard.disarm();
    Ok((resolved_ref, commit))
}
/// Deterministic workspace directory slug matching `server-spec.md` §6 and `worker-spec.md` §4.1:
/// keeps ASCII `[A-Za-z0-9._-]`, maps `'@'` -> `"_at_"`, maps all other characters -> `'_'`,
/// and rejects `""`, `"."`, `".."`.
pub fn slugify_workspace_key(key: &str) -> FedResult<String> {
    let mut out = String::with_capacity(key.len() + 8);
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if ch == '@' {
            out.push_str("_at_");
        } else {
            out.push('_');
        }
    }
    if matches!(out.as_str(), "" | "." | "..") {
        return Err(FedError::BadRequest(format!(
            "Invalid workspace key: '{key}'"
        )));
    }
    Ok(out)
}

/// Compatibility helper wrapping [`slugify_workspace_key`].
pub fn conversation_workspace_slug(address: &str) -> String {
    slugify_workspace_key(address).unwrap_or_else(|_| "conversation".to_string())
}

fn validate_relative_workspace_components(raw_rel: &str) -> FedResult<PathBuf> {
    let clean = sanitize_rel_path(raw_rel)?;
    let mut clean_rel = PathBuf::new();
    for comp in Path::new(&clean).components() {
        if let Component::Normal(part) = comp {
            clean_rel.push(part);
        }
    }
    Ok(clean_rel)
}

/// Resolve an existing regular file strictly inside `workspace_root` using `openat2` containment.
pub fn resolve_workspace_file(workspace_root: &Path, raw_rel: &str) -> FedResult<PathBuf> {
    let rel = validate_relative_workspace_components(raw_rel)?;
    let _file = open_contained_file_in_root_read(workspace_root, &rel.to_string_lossy())?;
    let canon_root = std::fs::canonicalize(workspace_root).map_err(|_| {
        FedError::BadRequest(format!(
            "Workspace file '{}' cannot be resolved because conversation workspace does not exist",
            rel.display()
        ))
    })?;
    let canon_file = std::fs::canonicalize(canon_root.join(&rel)).map_err(|e| {
        FedError::BadRequest(format!(
            "Workspace file '{}' is unreadable: {e}",
            rel.display()
        ))
    })?;
    Ok(canon_file)
}

/// Resolve and prepare a destination file path strictly inside `workspace_root` for attachment fetch.
pub fn resolve_workspace_dest(workspace_root: &Path, raw_rel: &str) -> FedResult<PathBuf> {
    let rel = validate_relative_workspace_components(raw_rel)?;
    std::fs::create_dir_all(workspace_root).map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to create conversation workspace '{}': {e}",
            workspace_root.display()
        ))
    })?;
    let canon_root = std::fs::canonicalize(workspace_root).map_err(|e| {
        FedError::Internal(anyhow::anyhow!("Failed to canonicalize workspace: {e}"))
    })?;

    let parent_rel = rel.parent().unwrap_or_else(|| Path::new(""));
    let file_name = rel
        .file_name()
        .ok_or_else(|| FedError::BadRequest("Destination path must include a filename".into()))?;
    let mut cur = canon_root.clone();
    for comp in parent_rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(FedError::BadRequest(format!(
                            "Destination path '{}' traverses a symlink",
                            rel.display()
                        )));
                    }
                    if !meta.is_dir() {
                        return Err(FedError::BadRequest(format!(
                            "Destination parent '{}' is not a directory",
                            cur.display()
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&cur).map_err(|e| FedError::Internal(e.into()))?;
                }
                Err(err) => return Err(FedError::Internal(err.into())),
            }
        }
    }
    let dest = cur.join(file_name);
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return Err(FedError::BadRequest(format!(
                "Refusing to overwrite symlink destination '{}'",
                rel.display()
            )));
        }
        if meta.is_dir() {
            return Err(FedError::BadRequest(format!(
                "Destination '{}' is a directory",
                rel.display()
            )));
        }
    }
    Ok(dest)
}
#[cfg(test)]
mod slug_tests {
    use super::*;
    #[test]
    fn slugify_workspace_key_validation() {
        assert_eq!(
            slugify_workspace_key("coder@site-a").unwrap(),
            "coder_at_site-a"
        );
        assert!(slugify_workspace_key("").is_err());
        assert!(slugify_workspace_key(".").is_err());
        assert!(slugify_workspace_key("..").is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn prepare_published_workspace_permissions_sets_2770_acl_and_skips_symlinks_and_private_roots() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let outside_file = outside.join("secret.txt");
        std::fs::write(&outside_file, b"keep-private").unwrap();
        std::fs::set_permissions(&outside_file, std::fs::Permissions::from_mode(0o600)).unwrap();

        // Group-traversable root (0710) -> stage published as 2770 + group mirrors + default ACL
        let shared_root = dir.path().join("shared-ws");
        std::fs::create_dir_all(&shared_root).unwrap();
        std::fs::set_permissions(&shared_root, std::fs::Permissions::from_mode(0o710)).unwrap();

        let stage_dir = shared_root.join(".stage-test");
        let nested_dir = stage_dir.join("sub");
        std::fs::create_dir_all(&nested_dir).unwrap();
        std::fs::set_permissions(&stage_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&nested_dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        let f_priv = stage_dir.join("priv.txt");
        let f_exec = nested_dir.join("run.sh");
        let f_ro = nested_dir.join("pack.idx");
        std::fs::write(&f_priv, b"a").unwrap();
        std::fs::write(&f_exec, b"#!/bin/sh\n").unwrap();
        std::fs::write(&f_ro, b"ro").unwrap();
        std::fs::set_permissions(&f_priv, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::set_permissions(&f_exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&f_ro, std::fs::Permissions::from_mode(0o444)).unwrap();

        std::os::unix::fs::symlink(&outside_file, stage_dir.join("escape.txt")).unwrap();

        let setgid_probe = dir.path().join("setgid-probe");
        std::fs::create_dir(&setgid_probe).unwrap();
        let probe_fd = linux_openat2::open_root_dir_nofollow(&setgid_probe).unwrap();
        let expected_dir_mode = match linux_openat2::fchmod_mode(probe_fd.as_raw_fd(), 0o2770) {
            Ok(()) => {
                std::fs::symlink_metadata(&setgid_probe)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o7777
            }
            Err(err) if err.raw_os_error() == Some(1 /* EPERM */) => 0o0770,
            Err(err) => panic!("unexpected setgid probe error: {err}"),
        };
        let default_acl_supported =
            match linux_openat2::try_set_default_posix_acl_rwx_rwx_none(probe_fd.as_raw_fd()) {
                Ok(()) => true,
                Err(err)
                    if matches!(
                        err.raw_os_error(),
                        Some(95 /* EOPNOTSUPP */ | 38 /* ENOSYS */ | 1 /* EPERM */)
                    ) =>
                {
                    false
                }
                Err(err) => panic!("unexpected default POSIX ACL probe error: {err}"),
            };

        prepare_published_workspace_permissions(&shared_root, &stage_dir).unwrap();

        assert_eq!(
            std::fs::symlink_metadata(&stage_dir).unwrap().permissions().mode() & 0o7777,
            expected_dir_mode
        );
        assert_eq!(
            std::fs::symlink_metadata(&nested_dir).unwrap().permissions().mode() & 0o7777,
            expected_dir_mode
        );
        assert_eq!(
            std::fs::symlink_metadata(&f_priv).unwrap().permissions().mode() & 0o7777,
            0o660
        );
        assert_eq!(
            std::fs::symlink_metadata(&f_exec).unwrap().permissions().mode() & 0o7777,
            0o770
        );
        assert_eq!(
            std::fs::symlink_metadata(&f_ro).unwrap().permissions().mode() & 0o7777,
            0o440
        );
        assert_eq!(
            std::fs::symlink_metadata(&outside_file).unwrap().permissions().mode() & 0o7777,
            0o600
        );

        for dir_path in [&stage_dir, &nested_dir] {
            let dir_fd = linux_openat2::open_root_dir_nofollow(dir_path).unwrap();
            if default_acl_supported {
                assert_eq!(
                    linux_openat2::get_default_posix_acl(dir_fd.as_raw_fd()).unwrap(),
                    linux_openat2::DEFAULT_POSIX_ACL_RWX_RWX_NONE
                );
            } else {
                match linux_openat2::get_default_posix_acl(dir_fd.as_raw_fd()) {
                    Err(err)
                        if matches!(
                            err.raw_os_error(),
                            Some(95 /* EOPNOTSUPP */ | 38 /* ENOSYS */ | 61 /* ENODATA */)
                        ) => {}
                    other => panic!(
                        "expected fgetxattr EOPNOTSUPP/ENOSYS/ENODATA when ACLs are unavailable, got {other:?}"
                    ),
                }
            }
        }

        // Private root (0700) -> stage stays 0700
        let private_root = dir.path().join("private-ws");
        std::fs::create_dir_all(&private_root).unwrap();
        std::fs::set_permissions(&private_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let private_stage = private_root.join(".stage-private");
        std::fs::create_dir(&private_stage).unwrap();
        std::fs::set_permissions(&private_stage, std::fs::Permissions::from_mode(0o700)).unwrap();

        prepare_published_workspace_permissions(&private_root, &private_stage).unwrap();
        assert_eq!(
            std::fs::symlink_metadata(&private_stage).unwrap().permissions().mode() & 0o7777,
            0o700
        );
    }
}
