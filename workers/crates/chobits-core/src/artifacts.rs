//! Pure-Rust SHA-256, POSIX ustar tar streaming (`zstd` piped), nested `.gitignore` matching,
//! single-file workspace validation, directory packaging, and safe archive extraction.

use std::collections::{BTreeMap, HashSet};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use uuid::Uuid;

pub const CHUNK_SIZE: usize = 64 * 1024;
pub const DEFAULT_MAX_EXTRACT_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
pub const DEFAULT_MAX_EXTRACT_ENTRIES: usize = 50_000;

// ---------------------------------------------------------------------------
// Pure-Rust streaming SHA-256 (FIPS 180-4)
// ---------------------------------------------------------------------------

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming pure-Rust SHA-256 hasher (zero external crate dependencies).
#[derive(Debug, Clone)]
pub struct Sha256Hasher {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256Hasher {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256Hasher {
    pub fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
                0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        let digest = self.finalize();
        let mut s = String::with_capacity(64);
        for b in digest {
            s.push(HEX_LOWER[(b >> 4) as usize] as char);
            s.push(HEX_LOWER[(b & 0x0f) as usize] as char);
        }
        s
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K256[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

// ---------------------------------------------------------------------------
// Path validation & O_NOFOLLOW workspace containment helpers
// ---------------------------------------------------------------------------

/// Validate a relative workspace path and return its normalized forward-slash components.
/// Rejects absolute paths, backslashes, NUL bytes, empty segments, `..`, `.git`, and `.chobits`.
pub fn validate_rel_components(raw: &str) -> io::Result<Vec<String>> {
    if raw.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path contains NUL byte",
        ));
    }
    if raw.contains('\\') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Path contains disallowed backslash: {raw:?}"),
        ));
    }
    if raw.starts_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Absolute path is not allowed: {raw:?}"),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path cannot be empty",
        ));
    }
    if trimmed == "." {
        return Ok(Vec::new());
    }
    // Strip trailing slashes for directories (reject empty interior segments like "a//b")
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid path: {raw:?}"),
        ));
    }
    let mut parts = Vec::new();
    for seg in stripped.split('/') {
        if seg.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Path contains empty segment: {raw:?}"),
            ));
        }
        if seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Path traversal ('..') is not allowed: {raw:?}"),
            ));
        }
        if seg == ".git" || seg == ".chobits" {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("Internal state directory '{seg}' is not allowed"),
            ));
        }
        parts.push(seg.to_owned());
    }
    Ok(parts)
}

fn is_forbidden_component(seg: &str) -> bool {
    seg == ".git" || seg == ".chobits" || seg == ".." || seg.is_empty()
}

fn open_dir_nofollow(parent_fd: i32, name: &str) -> io::Result<OwnedFd> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path component"))?;
    let fd = unsafe {
        libc::openat(
            parent_fd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn fstatat_nofollow(parent_fd: i32, name: &str) -> io::Result<libc::stat> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path component"))?;
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    let rc = unsafe {
        libc::fstatat(
            parent_fd,
            c.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { st.assume_init() })
}

fn read_dir_names_fd(dir_fd: i32) -> io::Result<Vec<String>> {
    let dup_fd = unsafe { libc::fcntl(dir_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let dir = unsafe { libc::fdopendir(dup_fd) };
    if dir.is_null() {
        let err = io::Error::last_os_error();
        unsafe { libc::close(dup_fd) };
        return Err(err);
    }
    let mut names = Vec::new();
    let mut res = Ok(());
    loop {
        unsafe { *libc::__errno_location() = 0 };
        let ent = unsafe { libc::readdir(dir) };
        if ent.is_null() {
            let errno = unsafe { *libc::__errno_location() };
            if errno != 0 {
                res = Err(io::Error::from_raw_os_error(errno));
            }
            break;
        }
        let name_c = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = name_c.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let name = String::from_utf8_lossy(bytes).into_owned();
        names.push(name);
    }
    unsafe { libc::closedir(dir) };
    res?;
    names.sort();
    Ok(names)
}

fn mkdirat_checked(parent_fd: i32, name: &str, mode: libc::mode_t) -> io::Result<()> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in directory name"))?;
    let rc = unsafe { libc::mkdirat(parent_fd, c.as_ptr(), mode) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn ensure_subdir_fd_at(base_fd: &OwnedFd, parts: &[String]) -> io::Result<OwnedFd> {
    let dup_fd = unsafe { libc::fcntl(base_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut cur_fd = unsafe { OwnedFd::from_raw_fd(dup_fd) };
    for seg in parts {
        cur_fd = match open_dir_nofollow(cur_fd.as_raw_fd(), seg) {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match mkdirat_checked(cur_fd.as_raw_fd(), seg, 0o755) {
                    Ok(()) => {}
                    Err(me) if me.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(me) => return Err(me),
                }
                open_dir_nofollow(cur_fd.as_raw_fd(), seg)?
            }
            Err(e) => return Err(e),
        };
    }
    Ok(cur_fd)
}

fn create_file_excl_nofollow(parent_fd: i32, name: &str, mode: u32) -> io::Result<File> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in filename"))?;
    let fd = unsafe {
        libc::openat(
            parent_fd,
            c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn unlinkat_checked(parent_fd: i32, name: &str, flags: libc::c_int) -> io::Result<()> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path component"))?;
    let rc = unsafe { libc::unlinkat(parent_fd, c.as_ptr(), flags) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn renameat2_noreplace(
    old_dir_fd: i32,
    old_name: &str,
    new_dir_fd: i32,
    new_name: &str,
) -> io::Result<()> {
    let c_old = CString::new(old_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in source name"))?;
    let c_new = CString::new(new_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in destination name"))?;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            old_dir_fd,
            c_old.as_ptr(),
            new_dir_fd,
            c_new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn remove_dir_recursive_at(parent_fd: i32, name: &str) -> io::Result<()> {
    let dir_fd = match open_dir_nofollow(parent_fd, name) {
        Ok(fd) => fd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for child in read_dir_names_fd(dir_fd.as_raw_fd())? {
        let st = match fstatat_nofollow(dir_fd.as_raw_fd(), &child) {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
            remove_dir_recursive_at(dir_fd.as_raw_fd(), &child)?;
        } else {
            let _ = unlinkat_checked(dir_fd.as_raw_fd(), &child, 0);
        }
    }
    drop(dir_fd);
    unlinkat_checked(parent_fd, name, libc::AT_REMOVEDIR)
}

fn dup_owned_fd(fd: &OwnedFd) -> io::Result<OwnedFd> {
    let dup = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(dup) })
}

/// Safely write a staged temp file into `workspace_root/rel_path` without following symlinks
/// or overwriting an existing file (`openat(..., O_CREAT | O_EXCL | O_NOFOLLOW)`).
pub fn write_file_noreplace_in_workspace(
    workspace_root: &Path,
    rel_path: &str,
    src_tmp_path: &Path,
) -> io::Result<()> {
    let parts = validate_rel_components(rel_path)?;
    if parts.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Destination file path cannot be '.'",
        ));
    }
    let (mut dir_fd, _canon) = open_root_dir(workspace_root)?;
    let (file_name, parent_parts) = parts.split_last().unwrap();
    for seg in parent_parts {
        dir_fd = open_dir_nofollow(dir_fd.as_raw_fd(), seg)?;
    }
    let mut dest_file = create_file_excl_nofollow(dir_fd.as_raw_fd(), file_name, 0o644)?;
    let mut src_file = File::open(src_tmp_path)?;
    if let Err(e) = io::copy(&mut src_file, &mut dest_file).and_then(|_| dest_file.flush()) {
        drop(dest_file);
        let _ = unlinkat_checked(dir_fd.as_raw_fd(), file_name, 0);
        return Err(e);
    }
    Ok(())
}

fn open_root_dir(workspace_root: &Path) -> io::Result<(OwnedFd, PathBuf)> {
    let canon = fs::canonicalize(workspace_root)?;
    let c = CString::new(canon.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in workspace root"))?;
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((unsafe { OwnedFd::from_raw_fd(fd) }, canon))
}

fn open_regular_file_nofollow(parent_fd: i32, name: &str) -> io::Result<(File, u64)> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in filename"))?;
    let fd = unsafe {
        libc::openat(
            parent_fd,
            c.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("'{name}' is not a regular file (special files and directories rejected)"),
        ));
    }
    Ok((file, meta.len()))
}

pub fn guess_media_type(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "apng" => "image/apng",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "weba" => "audio/webm",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "csv" => "text/csv",
        "md" => "text/markdown",
        "patch" | "diff" => "text/x-diff",
        "zst" => "application/zstd",
        "txt" | "log" | "rs" | "py" | "ts" | "tsx" | "js" | "toml" | "yaml" | "yml" => {
            "text/plain"
        }
        _ => "application/octet-stream",
    }
}

/// Streamingly compute the exact byte length and lowercase 64-hex SHA-256 digest of `file`
/// in bounded 64 KiB (`CHUNK_SIZE`) chunks without loading the file into memory, then rewind
/// `file` back to offset 0 so the same open descriptor can be streamed directly to the Share Server.
pub fn hash_file_streaming(file: &mut File) -> io::Result<(u64, String)> {
    file.seek(SeekFrom::Start(0))?;
    let mut hasher = Sha256Hasher::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.checked_add(n as u64).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "File size overflow while hashing")
        })?;
    }
    file.seek(SeekFrom::Start(0))?;
    Ok((total, hasher.finalize_hex()))
}

/// Validated regular workspace file with precomputed streaming SHA-256 and exact byte length.
#[derive(Debug)]
pub struct ValidatedUploadFile {
    pub file: File,
    pub name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub media_type: &'static str,
}

/// Open and validate a single regular file strictly beneath `workspace_root` without following
/// symlinks, and precompute its exact `size_bytes` and lowercase 64-hex `sha256` digest in
/// bounded 64 KiB chunks with the returned descriptor rewound to byte 0.
pub fn validate_single_file_for_upload(
    workspace_root: &Path,
    rel_path: &str,
) -> io::Result<ValidatedUploadFile> {
    let (mut file, name, _stat_size, media_type) = validate_single_file(workspace_root, rel_path)?;
    let (size_bytes, sha256) = hash_file_streaming(&mut file)?;
    Ok(ValidatedUploadFile {
        file,
        name,
        size_bytes,
        sha256,
        media_type,
    })
}

/// Open and validate a single regular file strictly beneath `workspace_root` without following symlinks.
pub fn validate_single_file(
    workspace_root: &Path,
    rel_path: &str,
) -> io::Result<(File, String, u64, &'static str)> {
    let parts = validate_rel_components(rel_path)?;
    if parts.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "'.' is a directory, not a regular file",
        ));
    }
    let (mut dir_fd, _canon) = open_root_dir(workspace_root)?;
    let (file_name, parents) = parts.split_last().unwrap();
    for seg in parents {
        dir_fd = open_dir_nofollow(dir_fd.as_raw_fd(), seg).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("Cannot enter directory '{seg}' in '{rel_path}': {e}"),
            )
        })?;
    }
    let (file, size) = open_regular_file_nofollow(dir_fd.as_raw_fd(), file_name).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("Cannot open regular file '{rel_path}': {e}"),
        )
    })?;
    let media_type = guess_media_type(file_name);
    Ok((file, file_name.clone(), size, media_type))
}

// ---------------------------------------------------------------------------
// Nested .gitignore matcher (works with or without .git)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct GitignoreRule {
    base_dir: String, // "" for root, or "a/b" (no leading/trailing slash)
    pattern: String,
    negated: bool,
    dir_only: bool,
    anchored: bool,
}

#[derive(Debug, Default, Clone)]
struct GitignoreStack {
    rules: Vec<GitignoreRule>,
}

impl GitignoreStack {
    fn push_file(&mut self, base_dir: &str, content: &str) {
        for raw_line in content.lines() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let Some(rule) = parse_gitignore_line(base_dir, line) else {
                continue;
            };
            self.rules.push(rule);
        }
    }

    fn is_ignored(&self, rel_path: &str, is_dir: bool) -> bool {
        let mut ignored = false;
        for rule in &self.rules {
            if rule.dir_only && !is_dir {
                continue;
            }
            let sub = if rule.base_dir.is_empty() {
                rel_path
            } else if let Some(rest) = rel_path.strip_prefix(&rule.base_dir) {
                match rest.strip_prefix('/') {
                    Some(s) => s,
                    None => continue,
                }
            } else {
                continue;
            };
            if sub.is_empty() {
                continue;
            }
            let matched = if rule.anchored {
                glob_match(&rule.pattern, sub)
            } else {
                let basename = sub.rsplit('/').next().unwrap_or(sub);
                glob_match(&rule.pattern, basename) || glob_match(&rule.pattern, sub)
            };
            if matched {
                ignored = !rule.negated;
            }
        }
        ignored
    }
}

fn parse_gitignore_line(base_dir: &str, line: &str) -> Option<GitignoreRule> {
    if line.is_empty() {
        return None;
    }
    // Strip unescaped trailing spaces
    let bytes = line.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b' ' {
        let mut bs = 0usize;
        let mut j = end - 1;
        while j > 0 && bytes[j - 1] == b'\\' {
            bs += 1;
            j -= 1;
        }
        if bs % 2 == 1 {
            break;
        }
        end -= 1;
    }
    let mut s = &line[..end];
    if s.is_empty() || s.starts_with('#') {
        return None;
    }
    let mut negated = false;
    if let Some(rest) = s.strip_prefix('!') {
        negated = true;
        s = rest;
    } else if let Some(rest) = s.strip_prefix("\\#").or_else(|| s.strip_prefix("\\!")) {
        // Keep escaped leading '#' or '!'
        let prefix = &s[1..2];
        let owned = format!("{prefix}{rest}");
        let mut pat = owned;
        let dir_only = if pat.ends_with('/') {
            pat.pop();
            true
        } else {
            false
        };
        let anchored = pat.contains('/');
        let pat = pat.trim_start_matches('/').to_owned();
        if pat.is_empty() {
            return None;
        }
        return Some(GitignoreRule {
            base_dir: base_dir.to_owned(),
            pattern: pat,
            negated,
            dir_only,
            anchored,
        });
    }
    if s.is_empty() {
        return None;
    }
    let dir_only = s.ends_with('/');
    if dir_only {
        s = &s[..s.len() - 1];
    }
    if s.is_empty() {
        return None;
    }
    let anchored = s.contains('/');
    let pattern = s.trim_start_matches('/').to_owned();
    if pattern.is_empty() {
        return None;
    }
    Some(GitignoreRule {
        base_dir: base_dir.to_owned(),
        pattern,
        negated,
        dir_only,
        anchored,
    })
}

/// Gitignore-style glob matcher supporting `*`, `?`, `**/`, `/**`, `/**/`, and `[...]`.
fn glob_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_inner(&p, &t)
}

fn glob_match_inner(p: &[char], t: &[char]) -> bool {
    let mut pi = 0usize;
    let mut ti = 0usize;
    while pi < p.len() {
        if p[pi] == '\\' && pi + 1 < p.len() {
            if ti < t.len() && t[ti] == p[pi + 1] {
                pi += 2;
                ti += 1;
                continue;
            }
            return false;
        }
        if p[pi] == '*' {
            if pi + 1 < p.len() && p[pi + 1] == '*' {
                let mut next = pi + 2;
                if next < p.len() && p[next] == '/' {
                    next += 1;
                }
                for skip in ti..=t.len() {
                    if glob_match_inner(&p[next..], &t[skip..]) {
                        return true;
                    }
                }
                return false;
            }
            let next = pi + 1;
            for skip in ti..=t.len() {
                if skip > ti && t[skip - 1] == '/' {
                    break;
                }
                if glob_match_inner(&p[next..], &t[skip..]) {
                    return true;
                }
            }
            return false;
        }
        if ti >= t.len() {
            return false;
        }
        if p[pi] == '?' {
            if t[ti] == '/' {
                return false;
            }
            pi += 1;
            ti += 1;
            continue;
        }
        if p[pi] == '['
            && let Some((matched, next_pi)) = match_char_class(&p[pi + 1..], t[ti])
        {
            if !matched || t[ti] == '/' {
                return false;
            }
            pi = pi + 1 + next_pi;
            ti += 1;
            continue;
        }
        if p[pi] != t[ti] {
            return false;
        }
        pi += 1;
        ti += 1;
    }
    ti == t.len()
}

fn match_char_class(rest: &[char], ch: char) -> Option<(bool, usize)> {
    if rest.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let negated = if matches!(rest[0], '!' | '^') {
        i = 1;
        true
    } else {
        false
    };
    let mut matched = false;
    let start = i;
    while i < rest.len() {
        if rest[i] == ']' && i > start {
            return Some((matched ^ negated, i + 1));
        }
        if i + 2 < rest.len() && rest[i + 1] == '-' && rest[i + 2] != ']' {
            if ch >= rest[i] && ch <= rest[i + 2] {
                matched = true;
            }
            i += 3;
        } else {
            if ch == rest[i] {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Non-executing Git helpers
// ---------------------------------------------------------------------------

fn git_cmd(repo_root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "--no-optional-locks",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

fn real_git_dir_exists(root: &Path) -> bool {
    fs::symlink_metadata(root.join(".git"))
        .map(|m| m.file_type().is_dir() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn git_base_commit(workspace_root: &Path) -> Option<String> {
    if !real_git_dir_exists(workspace_root) {
        return None;
    }
    let out = git_cmd(workspace_root)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn git_tracked_files(workspace_root: &Path, sub_rel: &str) -> HashSet<String> {
    if !real_git_dir_exists(workspace_root) {
        return HashSet::new();
    }
    let mut cmd = git_cmd(workspace_root);
    cmd.arg("ls-files").arg("-z");
    if !sub_rel.is_empty() {
        cmd.arg("--").arg(sub_rel);
    }
    let Ok(out) = cmd.output() else {
        return HashSet::new();
    };
    if !out.status.success() {
        return HashSet::new();
    }
    let prefix = if sub_rel.is_empty() {
        String::new()
    } else {
        format!("{sub_rel}/")
    };
    let mut tracked = HashSet::new();
    for item in out.stdout.split(|&b| b == 0) {
        if item.is_empty() {
            continue;
        }
        let s = String::from_utf8_lossy(item);
        let rel = if prefix.is_empty() {
            s.as_ref()
        } else if let Some(r) = s.strip_prefix(&prefix) {
            r
        } else {
            continue;
        };
        if !rel.is_empty() {
            tracked.insert(rel.to_owned());
        }
    }
    tracked
}

fn has_tracked_descendant(tracked: &HashSet<String>, dir_rel: &str) -> bool {
    let prefix = format!("{dir_rel}/");
    tracked.iter().any(|p| p.starts_with(&prefix))
}

// ---------------------------------------------------------------------------
// POSIX ustar tar writer helpers
// ---------------------------------------------------------------------------

fn write_octal(field: &mut [u8], val: u64) {
    let width = field.len();
    let s = format!("{val:0width$o}", width = width.saturating_sub(1));
    let bytes = s.as_bytes();
    let start = width.saturating_sub(1).saturating_sub(bytes.len());
    field.fill(b'0');
    let copy_len = bytes.len().min(width - 1);
    field[start..start + copy_len].copy_from_slice(&bytes[bytes.len() - copy_len..]);
    field[width - 1] = 0;
}

fn finalize_tar_checksum(hdr: &mut [u8; 512]) {
    hdr[148..156].fill(b' ');
    let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
    let s = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(s.as_bytes());
}

fn write_pax_path_header(out: &mut impl Write, rel_path: &str) -> io::Result<()> {
    // PAX record format: "<len> path=<value>\n"
    let base_len = " path=\n".len() + rel_path.len();
    let mut total = base_len + 1;
    loop {
        let digits = total.to_string().len();
        if digits + base_len == total {
            break;
        }
        total = digits + base_len;
    }
    let record = format!("{total} path={rel_path}\n");
    let rec_bytes = record.as_bytes();

    let mut hdr = [0u8; 512];
    let p_name = b"PaxHeaders.0/path";
    hdr[..p_name.len()].copy_from_slice(p_name);
    write_octal(&mut hdr[100..108], 0o644);
    write_octal(&mut hdr[108..116], 0);
    write_octal(&mut hdr[116..124], 0);
    write_octal(&mut hdr[124..136], rec_bytes.len() as u64);
    write_octal(&mut hdr[136..148], 0);
    hdr[156] = b'x';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    finalize_tar_checksum(&mut hdr);

    out.write_all(&hdr)?;
    out.write_all(rec_bytes)?;
    let rem = rec_bytes.len() % 512;
    if rem != 0 {
        let pad = [0u8; 512];
        out.write_all(&pad[..512 - rem])?;
    }
    Ok(())
}

fn write_tar_file_entry(
    out: &mut impl Write,
    rel_path: &str,
    size: u64,
    mode: u32,
    mtime: u64,
    file: &mut File,
) -> io::Result<()> {
    let bytes = rel_path.as_bytes();
    let mut hdr = [0u8; 512];
    if bytes.len() <= 100 && bytes.is_ascii() {
        hdr[..bytes.len()].copy_from_slice(bytes);
    } else if bytes.is_ascii()
        && let Some(split) = rel_path.rfind('/')
        && split > 0
        && split <= 155
        && bytes.len() - split - 1 <= 100
    {
        hdr[..bytes.len() - split - 1].copy_from_slice(&bytes[split + 1..]);
        hdr[345..345 + split].copy_from_slice(&bytes[..split]);
    } else {
        write_pax_path_header(out, rel_path)?;
        let truncated = &bytes[..bytes.len().min(100)];
        hdr[..truncated.len()].copy_from_slice(truncated);
    }

    write_octal(&mut hdr[100..108], (mode & 0o777) as u64);
    write_octal(&mut hdr[108..116], 0);
    write_octal(&mut hdr[116..124], 0);
    write_octal(&mut hdr[124..136], size);
    write_octal(&mut hdr[136..148], mtime);
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    finalize_tar_checksum(&mut hdr);
    out.write_all(&hdr)?;

    let mut written = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        written += n as u64;
    }
    if written != size {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("File '{rel_path}' changed size while packaging ({written} != {size})"),
        ));
    }
    let rem = (written as usize) % 512;
    if rem != 0 {
        let pad = [0u8; 512];
        out.write_all(&pad[..512 - rem])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Directory packaging (`package_directory_tar_zst`)
// ---------------------------------------------------------------------------

/// Result of packaging a workspace directory as `.tar.zst`.
/// Removes `temp_path` automatically on drop.
#[derive(Debug)]
pub struct PackagedArchive {
    pub temp_path: PathBuf,
    pub name: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub file_count: u64,
    pub base_commit: Option<String>,
    pub skipped_symlinks: Vec<String>,
}

impl Drop for PackagedArchive {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temp_path);
    }
}

fn collect_selected_files_fd(
    dir_fd: &OwnedFd,
    rel_dir: &str,
    tracked: &HashSet<String>,
    mut ignores: GitignoreStack,
    selected: &mut BTreeMap<String, Vec<String>>,
    skipped_symlinks: &mut Vec<String>,
) -> io::Result<()> {
    if let Ok((mut gi_file, gi_size)) = open_regular_file_nofollow(dir_fd.as_raw_fd(), ".gitignore")
        && gi_size <= 4 * 1024 * 1024
    {
        let mut content = String::new();
        gi_file.read_to_string(&mut content)?;
        ignores.push_file(rel_dir, &content);
    }

    let names = read_dir_names_fd(dir_fd.as_raw_fd())?;
    for name in names {
        if name == ".git" || name == ".chobits" {
            continue;
        }
        let child_rel = if rel_dir.is_empty() {
            name.clone()
        } else {
            format!("{rel_dir}/{name}")
        };

        let st = fstatat_nofollow(dir_fd.as_raw_fd(), &name)?;
        let ftype = st.st_mode & libc::S_IFMT;
        if ftype == libc::S_IFLNK {
            skipped_symlinks.push(child_rel);
            continue;
        }
        if ftype == libc::S_IFDIR {
            if ignores.is_ignored(&child_rel, true) && !has_tracked_descendant(tracked, &child_rel) {
                continue;
            }
            let child_fd = open_dir_nofollow(dir_fd.as_raw_fd(), &name)?;
            collect_selected_files_fd(
                &child_fd,
                &child_rel,
                tracked,
                ignores.clone(),
                selected,
                skipped_symlinks,
            )?;
            continue;
        }
        if ftype != libc::S_IFREG {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Unsupported special file in directory snapshot: '{child_rel}'"),
            ));
        }
        if tracked.contains(&child_rel) || !ignores.is_ignored(&child_rel, false) {
            let comps = child_rel.split('/').map(ToOwned::to_owned).collect();
            selected.insert(child_rel, comps);
        }
    }
    Ok(())
}

/// Package `.` (`workspace.tar.zst`) or a subdirectory (`<basename>.tar.zst`) beneath `workspace_root`
/// into a temporary `0600` `.tar.zst` archive (`worker-spec.md` §4.6).
pub fn package_directory_tar_zst(
    workspace_root: &Path,
    rel_path: &str,
) -> io::Result<PackagedArchive> {
    let parts = validate_rel_components(rel_path)?;
    let (mut dir_fd, canon_root) = open_root_dir(workspace_root)?;
    let mut initial_ignores = GitignoreStack::default();

    // Walk from root fd using open_dir_nofollow, preloading parent .gitignore files via fd
    for (idx, seg) in parts.iter().enumerate() {
        let cur_rel = if idx == 0 {
            String::new()
        } else {
            parts[..idx].join("/")
        };
        if let Ok((mut gi_file, gi_size)) =
            open_regular_file_nofollow(dir_fd.as_raw_fd(), ".gitignore")
            && gi_size <= 4 * 1024 * 1024
        {
            let mut content = String::new();
            gi_file.read_to_string(&mut content)?;
            // Preload relative to root so parent ignores apply inside target_dir
            let _ = cur_rel;
            initial_ignores.push_file("", &content);
        }
        dir_fd = open_dir_nofollow(dir_fd.as_raw_fd(), seg).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("Cannot open directory '{rel_path}': {e}"),
            )
        })?;
    }

    let sub_rel = parts.join("/");
    let archive_name = match parts.last() {
        None => "workspace.tar.zst".to_owned(),
        Some(base) => format!("{base}.tar.zst"),
    };

    let target_abs = if sub_rel.is_empty() {
        canon_root.clone()
    } else {
        canon_root.join(&sub_rel)
    };
    let (base_commit, tracked) = if !sub_rel.is_empty() && real_git_dir_exists(&target_abs) {
        (git_base_commit(&target_abs), git_tracked_files(&target_abs, ""))
    } else {
        (
            git_base_commit(&canon_root),
            git_tracked_files(&canon_root, &sub_rel),
        )
    };

    let mut selected = BTreeMap::new();
    let mut skipped_symlinks = Vec::new();
    collect_selected_files_fd(
        &dir_fd,
        "",
        &tracked,
        initial_ignores,
        &mut selected,
        &mut skipped_symlinks,
    )?;

    let temp_path = std::env::temp_dir().join(format!("chobits-stage-{}.tar.zst", Uuid::new_v4()));
    let mut out_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp_path)?;

    let mut zstd = Command::new("zstd")
        .args(["-q", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            let _ = fs::remove_file(&temp_path);
            io::Error::new(
                e.kind(),
                format!("Failed to launch 'zstd' for directory packaging: {e}"),
            )
        })?;

    let mut zstd_stdin = zstd.stdin.take().unwrap();
    let mut zstd_stdout = zstd.stdout.take().unwrap();

    let reader_handle = thread::spawn(move || -> io::Result<(u64, String)> {
        let mut hasher = Sha256Hasher::new();
        let mut total = 0u64;
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            let n = zstd_stdout.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            out_file.write_all(&buf[..n])?;
            total += n as u64;
        }
        out_file.flush()?;
        Ok((total, hasher.finalize_hex()))
    });

    let mut file_count = 0u64;
    let write_res: io::Result<()> = (|| {
        for (rel, comps) in &selected {
            let (leaf, parents) = comps.split_last().ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, format!("Invalid path '{rel}'"))
            })?;
            let mut cur_fd = dup_owned_fd(&dir_fd)?;
            for seg in parents {
                cur_fd = open_dir_nofollow(cur_fd.as_raw_fd(), seg).map_err(|e| {
                    io::Error::new(
                        e.kind(),
                        format!("Failed entering directory '{seg}' for '{rel}': {e}"),
                    )
                })?;
            }
            let (mut f, _size) = open_regular_file_nofollow(cur_fd.as_raw_fd(), leaf).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("Failed reading selected file '{rel}': {e}"),
                )
            })?;
            let meta = f.metadata()?;
            if !meta.file_type().is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("Selected entry '{rel}' is no longer a regular file"),
                ));
            }
            let mtime = meta.mtime().max(0) as u64;
            let mode = meta.mode() & 0o777;
            write_tar_file_entry(&mut zstd_stdin, rel, meta.len(), mode, mtime, &mut f)?;
            file_count += 1;
        }
        // End-of-archive: two 512-byte zero blocks
        let eof = [0u8; 1024];
        zstd_stdin.write_all(&eof)?;
        zstd_stdin.flush()?;
        Ok(())
    })();
    drop(zstd_stdin);

    let read_res = reader_handle
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("zstd reader thread panicked")));
    let status = zstd.wait();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&temp_path);
        return Err(e);
    }
    let (size_bytes, sha256) = match read_res {
        Ok(pair) => pair,
        Err(e) => {
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }
    };
    match status {
        Ok(st) if st.success() => {}
        Ok(st) => {
            let _ = fs::remove_file(&temp_path);
            return Err(io::Error::other(format!("zstd exited with status {st}")));
        }
        Err(e) => {
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }
    }

    Ok(PackagedArchive {
        temp_path,
        name: archive_name,
        size_bytes,
        sha256,
        file_count,
        base_commit,
        skipped_symlinks,
    })
}

// ---------------------------------------------------------------------------
// Safe POSIX ustar tar.zst extraction (`extract_tar_zst_safe`)
// ---------------------------------------------------------------------------

struct CleanupDirAt {
    parent_fd: Option<OwnedFd>,
    name: String,
}

impl Drop for CleanupDirAt {
    fn drop(&mut self) {
        if let Some(pfd) = self.parent_fd.take() {
            let _ = remove_dir_recursive_at(pfd.as_raw_fd(), &self.name);
        }
    }
}

fn parse_octal(field: &[u8]) -> io::Result<u64> {
    let nul_pos = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let s = std::str::from_utf8(&field[..nul_pos])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid UTF-8 in tar octal field"))?
        .trim();
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid octal number in tar header: {s:?}"),
        )
    })
}

fn verify_tar_checksum(hdr: &[u8; 512]) -> io::Result<()> {
    let expected = parse_octal(&hdr[148..156])?;
    let mut sum_unsigned: u64 = 0;
    for (i, &b) in hdr.iter().enumerate() {
        let v = if (148..156).contains(&i) { b' ' } else { b };
        sum_unsigned += v as u64;
    }
    if sum_unsigned == expected {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("Invalid tar header checksum (expected {expected}, got {sum_unsigned})"),
    ))
}

fn header_cstr(field: &[u8]) -> io::Result<&str> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end])
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Non-UTF-8 tar path"))
}

fn parse_pax_path(data: &[u8]) -> io::Result<Option<String>> {
    let text = std::str::from_utf8(data)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Invalid UTF-8 in PAX header"))?;
    for line in text.lines() {
        if let Some((_len, rest)) = line.split_once(' ')
            && let Some(val) = rest.strip_prefix("path=")
        {
            return Ok(Some(val.to_owned()));
        }
    }
    Ok(None)
}

fn read_exact_or_eof(r: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut off = 0usize;
    while off < buf.len() {
        let n = r.read(&mut buf[off..])?;
        if n == 0 {
            if off == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Truncated tar archive stream",
            ));
        }
        off += n;
    }
    Ok(true)
}

fn skip_padding(r: &mut impl Read, size: u64) -> io::Result<()> {
    let rem = (size % 512) as usize;
    if rem == 0 {
        return Ok(());
    }
    let mut pad = vec![0u8; 512 - rem];
    if !read_exact_or_eof(r, &mut pad)? {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Truncated tar padding",
        ));
    }
    Ok(())
}

/// Safely extract a `.tar.zst` archive into a new or empty destination directory inside `workspace_root`.
///
/// Validates every header before writing, rejects traversal, symlinks, hardlinks, special files,
/// duplicate targets, `.git`/`.chobits`, and enforces byte & entry limits. Stages privately and
/// cleans up on any failure.
pub fn extract_tar_zst_safe<R: Read + Send + 'static>(
    mut archive_reader: R,
    workspace_root: &Path,
    dest_rel: &str,
    max_unpacked_bytes: u64,
    max_entries: usize,
) -> io::Result<(u64, u64)> {
    let dest_parts = validate_rel_components(dest_rel)?;
    if dest_parts.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Refusing to extract directly over workspace root '.'",
        ));
    }
    let (mut parent_fd, _canon_root) = open_root_dir(workspace_root)?;
    let (dest_name, parent_parts) = dest_parts.split_last().unwrap();
    for seg in parent_parts {
        parent_fd = match open_dir_nofollow(parent_fd.as_raw_fd(), seg) {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match mkdirat_checked(parent_fd.as_raw_fd(), seg, 0o755) {
                    Ok(()) => {}
                    Err(me) if me.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(me) => return Err(me),
                }
                open_dir_nofollow(parent_fd.as_raw_fd(), seg)?
            }
            Err(e) => return Err(e),
        };
    }

    let dest_existed_empty = match fstatat_nofollow(parent_fd.as_raw_fd(), dest_name) {
        Ok(st) => {
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFLNK {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("Destination '{dest_rel}' is a symlink"),
                ));
            }
            if ftype != libc::S_IFDIR {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Destination '{dest_rel}' already exists and is not a directory"),
                ));
            }
            let dest_fd = open_dir_nofollow(parent_fd.as_raw_fd(), dest_name)?;
            if !read_dir_names_fd(dest_fd.as_raw_fd())?.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("Destination directory '{dest_rel}' is not empty"),
                ));
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    };

    let stage_name = format!(".extract-stage-{}", Uuid::new_v4());
    mkdirat_checked(parent_fd.as_raw_fd(), &stage_name, 0o700)?;
    let stage_fd = open_dir_nofollow(parent_fd.as_raw_fd(), &stage_name)?;
    let mut stage_guard = CleanupDirAt {
        parent_fd: Some(dup_owned_fd(&parent_fd)?),
        name: stage_name.clone(),
    };

    let mut zstd = Command::new("zstd")
        .args(["-d", "-q", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("Failed to launch 'zstd' for archive extraction: {e}"),
            )
        })?;

    let mut zstd_stdin = zstd.stdin.take().unwrap();
    let mut zstd_stdout = zstd.stdout.take().unwrap();

    let writer_handle = thread::spawn(move || -> io::Result<()> {
        let mut buf = vec![0u8; CHUNK_SIZE];
        loop {
            let n = archive_reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            zstd_stdin.write_all(&buf[..n])?;
        }
        zstd_stdin.flush()?;
        Ok(())
    });

    let extract_res: io::Result<(u64, u64)> = (|| {
        let mut hdr = [0u8; 512];
        let mut pax_path: Option<String> = None;
        let mut gnu_long_name: Option<String> = None;
        let mut seen_targets: HashSet<String> = HashSet::new();
        let mut seen_files: HashSet<String> = HashSet::new();
        let mut seen_dirs: HashSet<String> = HashSet::new();
        let mut entries = 0usize;
        let mut files_written = 0u64;
        let mut total_bytes = 0u64;

        loop {
            if !read_exact_or_eof(&mut zstd_stdout, &mut hdr)? {
                break;
            }
            if hdr.iter().all(|&b| b == 0) {
                break;
            }
            verify_tar_checksum(&hdr)?;
            let size = parse_octal(&hdr[124..136])?;
            let mode = (parse_octal(&hdr[100..108])? & 0o777) as u32;
            let typeflag = hdr[156];

            if typeflag == b'x' {
                if size > 1024 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "PAX header exceeds 1 MiB limit",
                    ));
                }
                let mut data = vec![0u8; size as usize];
                read_exact_or_eof(&mut zstd_stdout, &mut data)?;
                skip_padding(&mut zstd_stdout, size)?;
                pax_path = parse_pax_path(&data)?;
                continue;
            }
            if typeflag == b'L' {
                if size > 64 * 1024 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "GNU long name exceeds 64 KiB limit",
                    ));
                }
                let mut data = vec![0u8; size as usize];
                read_exact_or_eof(&mut zstd_stdout, &mut data)?;
                skip_padding(&mut zstd_stdout, size)?;
                let trimmed = data.split(|&b| b == 0).next().unwrap_or(&data);
                gnu_long_name = Some(
                    std::str::from_utf8(trimmed)
                        .map_err(|_| {
                            io::Error::new(io::ErrorKind::InvalidData, "Invalid UTF-8 in GNU long name")
                        })?
                        .to_owned(),
                );
                continue;
            }

            let raw_path = if let Some(p) = pax_path.take() {
                p
            } else if let Some(p) = gnu_long_name.take() {
                p
            } else {
                let name = header_cstr(&hdr[..100])?;
                let prefix = if &hdr[257..262] == b"ustar" {
                    header_cstr(&hdr[345..500])?
                } else {
                    ""
                };
                if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix}/{name}")
                }
            };

            let parts = validate_rel_components(&raw_path).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("Rejected archive entry '{raw_path}': {e}"),
                )
            })?;
            for seg in &parts {
                if is_forbidden_component(seg) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("Rejected forbidden archive entry '{raw_path}'"),
                    ));
                }
            }

            match typeflag {
                b'0' | 0 => {
                    if parts.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Archive file entry has empty path",
                        ));
                    }
                    entries += 1;
                    if entries > max_entries {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("Archive exceeds maximum entry limit ({max_entries})"),
                        ));
                    }
                    total_bytes = total_bytes.checked_add(size).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "Archive byte size overflow")
                    })?;
                    if total_bytes > max_unpacked_bytes {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "Archive exceeds maximum unpacked byte limit ({max_unpacked_bytes})"
                            ),
                        ));
                    }
                    let norm = parts.join("/");
                    if !seen_targets.insert(norm.clone()) || seen_dirs.contains(&norm) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("Duplicate or conflicting archive entry '{norm}'"),
                        ));
                    }
                    // Reject parent path previously created as a regular file
                    let mut prefix_buf = String::new();
                    for seg in &parts[..parts.len() - 1] {
                        if !prefix_buf.is_empty() {
                            prefix_buf.push('/');
                        }
                        prefix_buf.push_str(seg);
                        if seen_files.contains(&prefix_buf) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("Path collision in archive at '{prefix_buf}'"),
                            ));
                        }
                        seen_dirs.insert(prefix_buf.clone());
                    }
                    seen_files.insert(norm.clone());

                    let (file_name, file_parents) = parts.split_last().unwrap();
                    let file_parent_fd = ensure_subdir_fd_at(&stage_fd, file_parents)?;
                    let mut out_f = create_file_excl_nofollow(
                        file_parent_fd.as_raw_fd(),
                        file_name,
                        (mode | 0o600) & 0o777,
                    )?;
                    let mut remaining = size;
                    let mut buf = vec![0u8; CHUNK_SIZE];
                    while remaining > 0 {
                        let want = (remaining as usize).min(buf.len());
                        let n = zstd_stdout.read(&mut buf[..want])?;
                        if n == 0 {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                format!("Truncated data for archive entry '{norm}'"),
                            ));
                        }
                        out_f.write_all(&buf[..n])?;
                        remaining -= n as u64;
                    }
                    out_f.flush()?;
                    skip_padding(&mut zstd_stdout, size)?;
                    files_written += 1;
                }
                b'5' => {
                    entries += 1;
                    if entries > max_entries {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("Archive exceeds maximum entry limit ({max_entries})"),
                        ));
                    }
                    if !parts.is_empty() {
                        let norm = parts.join("/");
                        if seen_files.contains(&norm) {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!("Path collision in archive at '{norm}'"),
                            ));
                        }
                        seen_dirs.insert(norm.clone());
                        let _ = ensure_subdir_fd_at(&stage_fd, &parts)?;
                    }
                    skip_padding(&mut zstd_stdout, size)?;
                }
                b'1' => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("Hardlink entry rejected: '{raw_path}'"),
                    ));
                }
                b'2' => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("Symlink entry rejected: '{raw_path}'"),
                    ));
                }
                b'3' | b'4' | b'6' => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("Special file entry rejected: '{raw_path}'"),
                    ));
                }
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Unsupported tar entry typeflag {other:?} for '{raw_path}'"),
                    ));
                }
            }
        }
        Ok((files_written, total_bytes))
    })();

    // Drain/finish writer thread and zstd child
    drop(zstd_stdout);
    let _ = writer_handle.join();
    let zstd_status = zstd.wait();

    let (files_written, total_bytes) = extract_res?;
    match zstd_status {
        Ok(st) if st.success() => {}
        Ok(st) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("zstd decompression failed with status {st}"),
            ));
        }
        Err(e) => return Err(e),
    }

    if dest_existed_empty {
        let dest_fd = open_dir_nofollow(parent_fd.as_raw_fd(), dest_name)?;
        if !read_dir_names_fd(dest_fd.as_raw_fd())?.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("Destination directory '{dest_rel}' became non-empty during extraction"),
            ));
        }
        for name in read_dir_names_fd(stage_fd.as_raw_fd())? {
            renameat2_noreplace(
                stage_fd.as_raw_fd(),
                &name,
                dest_fd.as_raw_fd(),
                &name,
            )?;
        }
        drop(dest_fd);
        drop(stage_fd);
        unlinkat_checked(parent_fd.as_raw_fd(), &stage_name, libc::AT_REMOVEDIR)?;
    } else {
        drop(stage_fd);
        renameat2_noreplace(
            parent_fd.as_raw_fd(),
            &stage_name,
            parent_fd.as_raw_fd(),
            dest_name,
        )?;
    }
    stage_guard.parent_fd = None;

    Ok((files_written, total_bytes))
}

#[allow(dead_code)]
fn _check_component(p: &Path) -> bool {
    p.components().all(|c| !matches!(c, Component::ParentDir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        let mut h = Sha256Hasher::new();
        assert_eq!(
            h.clone().finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn single_file_validation_rejects_traversal_symlinks_and_git() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(ws.join(".git")).unwrap();
        fs::create_dir_all(ws.join(".chobits")).unwrap();
        fs::write(ws.join("ok.patch"), b"diff --git a b\n").unwrap();
        fs::write(ws.join(".git/config"), b"x").unwrap();
        let outside = dir.path().join("secret.txt");
        fs::write(&outside, b"secret").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("escape.txt")).unwrap();

        let (mut f, name, size, media) = validate_single_file(&ws, "ok.patch").unwrap();
        assert_eq!(name, "ok.patch");
        assert_eq!(size, 15);
        assert_eq!(media, "text/x-diff");
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).unwrap();
        assert_eq!(buf, b"diff --git a b\n");

        assert!(validate_single_file(&ws, "/etc/passwd").is_err());
        assert!(validate_single_file(&ws, "../secret.txt").is_err());
        assert!(validate_single_file(&ws, "escape.txt").is_err());
        assert!(validate_single_file(&ws, ".git/config").is_err());
        assert!(validate_single_file(&ws, ".chobits/state").is_err());
        assert!(validate_single_file(&ws, ".").is_err());
    }

    #[test]
    fn streaming_sha256_precomputation_handles_empty_and_multichunk_files() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        // Empty file
        fs::write(ws.join("empty.txt"), b"").unwrap();
        let mut validated_empty = validate_single_file_for_upload(&ws, "empty.txt").unwrap();
        assert_eq!(validated_empty.name, "empty.txt");
        assert_eq!(validated_empty.size_bytes, 0);
        assert_eq!(
            validated_empty.sha256,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut empty_read = Vec::new();
        validated_empty.file.read_to_end(&mut empty_read).unwrap();
        assert!(empty_read.is_empty());

        // Multi-chunk file (> 3 * 64 KiB) verifies bounded chunking and rewind to byte 0
        let big_len = CHUNK_SIZE * 3 + 12345;
        let big_bytes: Vec<u8> = (0..big_len).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
        let mut expected_hasher = Sha256Hasher::new();
        expected_hasher.update(&big_bytes);
        let expected_sha = expected_hasher.finalize_hex();
        fs::write(ws.join("large.bin"), &big_bytes).unwrap();

        let mut validated_big = validate_single_file_for_upload(&ws, "large.bin").unwrap();
        assert_eq!(validated_big.name, "large.bin");
        assert_eq!(validated_big.media_type, "application/octet-stream");
        assert_eq!(validated_big.size_bytes, big_bytes.len() as u64);
        assert_eq!(validated_big.sha256, expected_sha);

        // File descriptor must be rewound to offset 0 for streaming upload
        let mut reread = Vec::new();
        validated_big.file.read_to_end(&mut reread).unwrap();
        assert_eq!(reread, big_bytes);
    }

    #[test]
    fn package_and_extract_handles_tracked_ignored_nested_gitignore_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("repo");
        fs::create_dir_all(ws.join("src/sub")).unwrap();
        fs::create_dir_all(ws.join("target/debug")).unwrap();
        fs::create_dir_all(ws.join(".chobits")).unwrap();

        // Initialize a real git repo and track a file that matches .gitignore
        let run_git = |args: &[&str]| {
            let st = Command::new("git")
                .current_dir(&ws)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .status()
                .unwrap();
            assert!(st.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q"]);
        fs::write(ws.join(".gitignore"), "target/\n*.log\ntracked.log\n").unwrap();
        fs::write(ws.join("tracked.log"), b"tracked-but-ignored-bytes").unwrap();
        fs::write(ws.join("ignored.log"), b"should-skip").unwrap();
        fs::write(ws.join("target/debug/bin"), b"build-artifact").unwrap();
        fs::write(ws.join("src/main.rs"), b"fn main() {}\n").unwrap();
        fs::write(ws.join("src/sub/.gitignore"), "*.tmp\n").unwrap();
        fs::write(ws.join("src/sub/keep.rs"), b"// keep").unwrap();
        fs::write(ws.join("src/sub/drop.tmp"), b"drop").unwrap();
        fs::write(ws.join(".chobits/internal.db"), b"secret").unwrap();
        let outside = dir.path().join("outside.txt");
        fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("escape_link")).unwrap();

        run_git(&["add", "-f", "tracked.log"]);
        run_git(&["add", ".gitignore", "src/main.rs"]);
        run_git(&["commit", "-q", "-m", "init"]);

        let pkg = package_directory_tar_zst(&ws, ".").unwrap();
        assert_eq!(pkg.name, "workspace.tar.zst");
        assert!(pkg.base_commit.is_some());
        assert_eq!(pkg.skipped_symlinks, vec!["escape_link"]);
        assert!(pkg.file_count >= 5);

        // Extract into a fresh workspace directory
        let dest_ws = dir.path().join("dest");
        fs::create_dir_all(&dest_ws).unwrap();
        let archive_file = File::open(&pkg.temp_path).unwrap();
        let (extracted_files, _) = extract_tar_zst_safe(
            archive_file,
            &dest_ws,
            "review",
            DEFAULT_MAX_EXTRACT_BYTES,
            DEFAULT_MAX_EXTRACT_ENTRIES,
        )
        .unwrap();
        assert_eq!(extracted_files, pkg.file_count);

        let rev = dest_ws.join("review");
        assert_eq!(
            fs::read(rev.join("tracked.log")).unwrap(),
            b"tracked-but-ignored-bytes"
        );
        assert_eq!(fs::read(rev.join("src/sub/keep.rs")).unwrap(), b"// keep");
        assert!(!rev.join("ignored.log").exists());
        assert!(!rev.join("target/debug/bin").exists());
        assert!(!rev.join("src/sub/drop.tmp").exists());
        assert!(!rev.join(".git").exists());
        assert!(!rev.join(".chobits").exists());
        assert!(!rev.join("escape_link").exists());

        // Refuses to extract into non-empty destination
        let archive_file2 = File::open(&pkg.temp_path).unwrap();
        assert!(
            extract_tar_zst_safe(
                archive_file2,
                &dest_ws,
                "review",
                DEFAULT_MAX_EXTRACT_BYTES,
                DEFAULT_MAX_EXTRACT_ENTRIES,
            )
            .is_err()
        );
    }

    #[test]
    fn extract_rejects_traversal_symlink_and_git_entries() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        fs::create_dir_all(&ws).unwrap();

        let make_tar_zst = |entry_name: &str, typeflag: u8, body: &[u8]| -> Vec<u8> {
            let mut hdr = [0u8; 512];
            let nb = entry_name.as_bytes();
            hdr[..nb.len()].copy_from_slice(nb);
            write_octal(&mut hdr[100..108], 0o644);
            write_octal(&mut hdr[108..116], 0);
            write_octal(&mut hdr[116..124], 0);
            write_octal(&mut hdr[124..136], body.len() as u64);
            write_octal(&mut hdr[136..148], 0);
            hdr[156] = typeflag;
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            finalize_tar_checksum(&mut hdr);

            let mut tar = Vec::new();
            tar.extend_from_slice(&hdr);
            tar.extend_from_slice(body);
            if body.len() % 512 != 0 {
                tar.resize(tar.len() + (512 - body.len() % 512), 0);
            }
            tar.extend_from_slice(&[0u8; 1024]);

            let mut zstd = Command::new("zstd")
                .args(["-q", "-c"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            zstd.stdin.as_mut().unwrap().write_all(&tar).unwrap();
            drop(zstd.stdin.take());
            let mut out = Vec::new();
            zstd.stdout.as_mut().unwrap().read_to_end(&mut out).unwrap();
            assert!(zstd.wait().unwrap().success());
            out
        };

        for (name, flag, body) in [
            ("../evil.txt", b'0', &b"x"[..]),
            ("/abs/evil.txt", b'0', &b"x"[..]),
            ("link", b'2', &b""[..]),
            ("hard", b'1', &b""[..]),
            (".git/config", b'0', &b"x"[..]),
            (".chobits/db", b'0', &b"x"[..]),
        ] {
            let compressed = make_tar_zst(name, flag, body);
            let res = extract_tar_zst_safe(
                io::Cursor::new(compressed),
                &ws,
                "out",
                DEFAULT_MAX_EXTRACT_BYTES,
                DEFAULT_MAX_EXTRACT_ENTRIES,
            );
            assert!(res.is_err(), "expected rejection for {name:?} flag={flag}");
            assert!(!ws.join("out").exists());
        }
    }

    #[test]
    fn scratch_dir_nested_gitignore_without_git() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("scratch");
        fs::create_dir_all(ws.join("a/b")).unwrap();
        fs::write(ws.join(".gitignore"), "*.log\n").unwrap();
        fs::write(ws.join("keep.txt"), b"ok").unwrap();
        fs::write(ws.join("drop.log"), b"no").unwrap();
        fs::write(ws.join("a/b/.gitignore"), "secret.env\n").unwrap();
        fs::write(ws.join("a/b/secret.env"), b"no").unwrap();
        fs::write(ws.join("a/b/src.txt"), b"yes").unwrap();

        let pkg = package_directory_tar_zst(&ws, "a").unwrap();
        assert_eq!(pkg.name, "a.tar.zst");
        assert!(pkg.base_commit.is_none());
        let dest = dir.path().join("extract_ws");
        fs::create_dir_all(&dest).unwrap();
        extract_tar_zst_safe(
            File::open(&pkg.temp_path).unwrap(),
            &dest,
            "unpacked",
            DEFAULT_MAX_EXTRACT_BYTES,
            DEFAULT_MAX_EXTRACT_ENTRIES,
        )
        .unwrap();
        assert!(dest.join("unpacked/b/src.txt").exists());
        assert!(!dest.join("unpacked/b/secret.env").exists());
    }
}
