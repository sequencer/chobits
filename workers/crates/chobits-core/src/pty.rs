//! `alacritty_terminal`-backed PTY terminal emulator and interactive session driver.
//!
//! Harness workers interact with CLIs through [`PtySession`] and [`ScreenSnapshot`]
//! instead of parsing raw ANSI escape sequences, cursor motion, or alt-screen transitions.

use std::collections::{HashMap, VecDeque};
use std::io::{self, ErrorKind};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::{Dimensions, Row};
use alacritty_terminal::index::Line;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config as TermConfig, Term, TermMode};
use alacritty_terminal::vte::ansi::Processor;
use regex::Regex;
use thiserror::Error;

const MIN_PTY_COLS: u16 = 2;
const MIN_PTY_ROWS: u16 = 1;
const IO_BUF_SIZE: usize = 4096;
const MAX_READ_CHUNKS_PER_ITER: usize = 16;
const MAX_WRITE_BYTES_PER_ITER: usize = 64 * 1024;
const DEFAULT_DROP_GRACE: Duration = Duration::from_millis(500);
const IO_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Error)]
pub enum PtyError {
    #[error("PTY I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("PTY spawn error: {0}")]
    Spawn(String),
    #[error("PTY wait timed out: {0}")]
    Timeout(String),
    #[error("PTY process exited ({0:?}) before condition matched")]
    Exited(Option<i32>),
    #[error("PTY invalid state: {0}")]
    InvalidState(String),
}

#[derive(Debug, Clone)]
pub struct PtyConfig {
    pub cols: u16,
    pub rows: u16,
    pub scrollback: usize,
    pub working_dir: Option<PathBuf>,
    pub env: HashMap<String, String>,
    pub scrub_env: bool,
    /// When `true`, replace the entire child environment with `env` (adding `TERM`/`COLORTERM`
    /// only if absent) instead of inheriting the parent process environment.
    pub replace_env: bool,
    pub term: String,
}

impl Default for PtyConfig {
    fn default() -> Self {
        Self {
            cols: 120,
            rows: 40,
            scrollback: 1000,
            working_dir: None,
            env: HashMap::new(),
            scrub_env: true,
            replace_env: false,
            term: "xterm-256color".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKey {
    Enter,
    Tab,
    BackTab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    CtrlC,
    CtrlD,
    CtrlZ,
    Char(char),
}

impl TerminalKey {
    pub fn as_bytes(&self) -> Vec<u8> {
        match *self {
            Self::Enter => b"\r".to_vec(),
            Self::Tab => b"\t".to_vec(),
            Self::BackTab => b"\x1b[Z".to_vec(),
            Self::Backspace => b"\x7f".to_vec(),
            Self::Escape => b"\x1b".to_vec(),
            Self::Up => b"\x1b[A".to_vec(),
            Self::Down => b"\x1b[B".to_vec(),
            Self::Right => b"\x1b[C".to_vec(),
            Self::Left => b"\x1b[D".to_vec(),
            Self::Home => b"\x1b[H".to_vec(),
            Self::End => b"\x1b[F".to_vec(),
            Self::PageUp => b"\x1b[5~".to_vec(),
            Self::PageDown => b"\x1b[6~".to_vec(),
            Self::Delete => b"\x1b[3~".to_vec(),
            Self::CtrlC => b"\x03".to_vec(),
            Self::CtrlD => b"\x04".to_vec(),
            Self::CtrlZ => b"\x1a".to_vec(),
            Self::Char(ch) => {
                let mut buf = [0u8; 4];
                ch.encode_utf8(&mut buf).as_bytes().to_vec()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub visible_lines: Vec<String>,
    pub visible_text: String,
    pub full_text: String,
    pub cursor_row: usize,
    pub cursor_col: usize,
    pub title: Option<String>,
    pub alt_screen: bool,
    pub exited: Option<i32>,
}

#[derive(Debug, Clone, Copy)]
struct PtyDimensions {
    columns: usize,
    screen_lines: usize,
    total_lines: usize,
}

impl PtyDimensions {
    fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
        let columns = usize::from(cols.max(MIN_PTY_COLS));
        let screen_lines = usize::from(rows.max(MIN_PTY_ROWS));
        let total_lines = screen_lines.saturating_add(scrollback);
        Self {
            columns,
            screen_lines,
            total_lines,
        }
    }
}

impl Dimensions for PtyDimensions {
    fn total_lines(&self) -> usize {
        self.total_lines
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

#[derive(Default)]
struct PtyEventState {
    pty_writes: VecDeque<String>,
    title: Option<String>,
}

#[derive(Clone, Default)]
struct PtyEventListener {
    state: Arc<Mutex<PtyEventState>>,
}

impl EventListener for PtyEventListener {
    fn send_event(&self, event: Event) {
        match event {
            Event::PtyWrite(text) => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.pty_writes.push_back(text);
            }
            Event::Title(title) => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.title = Some(title);
            }
            Event::ResetTitle => {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.title = None;
            }
            _ => {}
        }
    }
}

fn render_row_raw(row: &Row<Cell>) -> String {
    let mut line = String::with_capacity(row.len());
    for cell in row {
        if cell
            .flags
            .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
        {
            continue;
        }
        line.push(cell.c);
        if let Some(zerowidth) = cell.zerowidth() {
            for &zw in zerowidth {
                line.push(zw);
            }
        }
    }
    line
}

fn row_is_wrapped(row: &Row<Cell>) -> bool {
    row.last().is_some_and(|c| c.flags.contains(Flags::WRAPLINE))
}

fn render_row(row: &Row<Cell>) -> String {
    let mut line = render_row_raw(row);
    let trimmed_len = line.trim_end().len();
    line.truncate(trimmed_len);
    line
}

fn render_grid_text(rows: impl Iterator<Item = (String, bool)>) -> String {
    let mut logical_lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut continuing = false;

    for (raw, wrapped) in rows {
        if continuing {
            current.push_str(&raw);
        } else {
            current = raw;
        }

        if wrapped {
            continuing = true;
        } else {
            let trimmed_len = current.trim_end().len();
            current.truncate(trimmed_len);
            logical_lines.push(std::mem::take(&mut current));
            continuing = false;
        }
    }

    if continuing {
        let trimmed_len = current.trim_end().len();
        current.truncate(trimmed_len);
        logical_lines.push(current);
    }

    join_lines_trimmed(&logical_lines)
}

fn join_lines_trimmed(lines: &[String]) -> String {
    match lines.iter().rposition(|line| !line.is_empty()) {
        Some(idx) => lines[..=idx].join("\n"),
        None => String::new(),
    }
}

/// Pure in-memory terminal emulator backed by `alacritty_terminal`.
pub struct VirtualTerminal {
    term: Term<PtyEventListener>,
    parser: Processor,
    events: PtyEventListener,
    scrollback: usize,
    cols: u16,
    rows: u16,
}

impl VirtualTerminal {
    pub fn new(cols: u16, rows: u16, scrollback: usize) -> Self {
        let dims = PtyDimensions::new(cols, rows, scrollback);
        let events = PtyEventListener::default();
        let config = TermConfig {
            scrolling_history: scrollback,
            ..TermConfig::default()
        };
        let term = Term::new(config, &dims, events.clone());
        Self {
            term,
            parser: Processor::default(),
            events,
            scrollback,
            cols: dims.columns as u16,
            rows: dims.screen_lines as u16,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parser.advance(&mut self.term, bytes);
        }
    }

    pub fn drain_pty_writes(&mut self) -> Vec<String> {
        let mut guard = self.events.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.pty_writes.drain(..).collect()
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let dims = PtyDimensions::new(cols, rows, self.scrollback);
        self.cols = dims.columns as u16;
        self.rows = dims.screen_lines as u16;
        self.term.resize(dims);
    }

    pub fn snapshot(&self, exited: Option<i32>) -> ScreenSnapshot {
        let visible_lines = self.visible_lines();
        let visible_text = self.visible_text();
        let full_text = self.full_text();
        let (cursor_row, cursor_col) = self.cursor();
        ScreenSnapshot {
            cols: self.cols,
            rows: self.rows,
            visible_lines,
            visible_text,
            full_text,
            cursor_row,
            cursor_col,
            title: self.title(),
            alt_screen: self.is_alt_screen(),
            exited,
        }
    }

    pub fn visible_lines(&self) -> Vec<String> {
        let grid = self.term.grid();
        let screen_lines = grid.screen_lines();
        let mut lines = Vec::with_capacity(screen_lines);
        for row_idx in 0..screen_lines {
            lines.push(render_row(&grid[Line(row_idx as i32)]));
        }
        lines
    }

    pub fn visible_text(&self) -> String {
        let grid = self.term.grid();
        let screen_lines = grid.screen_lines().min(i32::MAX as usize) as i32;
        render_grid_text((0..screen_lines).map(|row_idx| {
            let row = &grid[Line(row_idx)];
            (render_row_raw(row), row_is_wrapped(row))
        }))
    }

    pub fn full_text(&self) -> String {
        let grid = self.term.grid();
        let history = grid.history_size().min(i32::MAX as usize) as i32;
        let screen_lines = grid.screen_lines().min(i32::MAX as usize) as i32;
        render_grid_text((-history..screen_lines).map(|line_idx| {
            let row = &grid[Line(line_idx)];
            (render_row_raw(row), row_is_wrapped(row))
        }))
    }

    pub fn cursor(&self) -> (usize, usize) {
        let point = self.term.grid().cursor.point;
        (point.line.0.max(0) as usize, point.column.0)
    }

    pub fn title(&self) -> Option<String> {
        let guard = self.events.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.title.clone()
    }

    pub fn is_alt_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }
}

struct SharedState {
    term: VirtualTerminal,
    screen_gen: u64,
    reader_done: bool,
    exited: Option<i32>,
}

struct ResizeRequest {
    seq: u64,
    cols: u16,
    rows: u16,
}

#[derive(Default)]
struct OutboundState {
    queue: VecDeque<u8>,
    stop: bool,
    closed: bool,
    resize_seq: u64,
    resize_req: Option<ResizeRequest>,
    resize_ack: Option<(u64, Result<(), i32>)>,
}

struct IoDoneGuard {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    outbound: Arc<(Mutex<OutboundState>, Condvar)>,
}

impl Drop for IoDoneGuard {
    fn drop(&mut self) {
        // Lock outbound and shared separately so the two mutexes are never nested.
        {
            let mut ob = self.outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            ob.closed = true;
        }
        self.outbound.1.notify_all();
        {
            let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            state.reader_done = true;
        }
        self.shared.1.notify_all();
    }
}

/// Interactive child process attached to a pseudoterminal with a live [`VirtualTerminal`].
pub struct PtySession {
    child: Mutex<Child>,
    outbound: Arc<(Mutex<OutboundState>, Condvar)>,
    wake_write_fd: OwnedFd,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    io_thread: Mutex<Option<JoinHandle<()>>>,
}

#[cfg(not(target_os = "linux"))]
fn set_cloexec(fd: RawFd) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            let _ = libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn create_wake_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1 as libc::c_int; 2];
    #[cfg(target_os = "linux")]
    {
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        Ok((read_fd, write_fd))
    }
    #[cfg(not(target_os = "linux"))]
    {
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        set_cloexec(read_fd.as_raw_fd());
        set_cloexec(write_fd.as_raw_fd());
        set_nonblocking(read_fd.as_raw_fd())?;
        set_nonblocking(write_fd.as_raw_fd())?;
        Ok((read_fd, write_fd))
    }
}

fn wake_io_thread(fd: RawFd) {
    let byte: [u8; 1] = [1];
    loop {
        let rc = unsafe { libc::write(fd, byte.as_ptr().cast::<libc::c_void>(), 1) };
        if rc >= 0 {
            return;
        }
        let err = io::Error::last_os_error();
        if err.kind() == ErrorKind::Interrupted {
            continue;
        }
        // WouldBlock means unread wake bytes are already queued; EPIPE means the I/O thread exited.
        return;
    }
}

fn drain_wake_pipe(fd: RawFd) {
    let mut buf = [0u8; 256];
    loop {
        let rc = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
        if rc > 0 {
            if (rc as usize) < buf.len() {
                break;
            }
            continue;
        }
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() == ErrorKind::Interrupted {
            continue;
        }
        break;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn enable_iutf8(fd: RawFd) {
    unsafe {
        let mut termios = std::mem::MaybeUninit::<libc::termios>::uninit();
        if libc::tcgetattr(fd, termios.as_mut_ptr()) == 0 {
            let mut termios = termios.assume_init();
            termios.c_iflag |= libc::IUTF8;
            let _ = libc::tcsetattr(fd, libc::TCSANOW, &termios);
        }
    }
}

fn open_pty_pair(program: &str, cols: u16, rows: u16) -> Result<(OwnedFd, OwnedFd), PtyError> {
    let ws = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };

    #[cfg(target_os = "linux")]
    let (master_fd, slave_fd) = {
        let master_raw =
            unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        if master_raw < 0 {
            return Err(PtyError::Spawn(format!(
                "posix_openpt failed for {program:?}: {}",
                io::Error::last_os_error()
            )));
        }
        // Wrap immediately in OwnedFd so error paths never leak descriptors.
        let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };

        if unsafe { libc::grantpt(master_fd.as_raw_fd()) } != 0 {
            return Err(PtyError::Spawn(format!(
                "grantpt failed for {program:?}: {}",
                io::Error::last_os_error()
            )));
        }
        if unsafe { libc::unlockpt(master_fd.as_raw_fd()) } != 0 {
            return Err(PtyError::Spawn(format!(
                "unlockpt failed for {program:?}: {}",
                io::Error::last_os_error()
            )));
        }

        let mut pts_buf = [0 as libc::c_char; 128];
        let rc =
            unsafe { libc::ptsname_r(master_fd.as_raw_fd(), pts_buf.as_mut_ptr(), pts_buf.len()) };
        if rc != 0 {
            let err = if rc > 0 {
                io::Error::from_raw_os_error(rc)
            } else {
                io::Error::last_os_error()
            };
            return Err(PtyError::Spawn(format!(
                "ptsname_r failed for {program:?}: {err}"
            )));
        }

        let slave_raw = unsafe {
            libc::open(
                pts_buf.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            )
        };
        if slave_raw < 0 {
            return Err(PtyError::Spawn(format!(
                "open slave PTY failed for {program:?}: {}",
                io::Error::last_os_error()
            )));
        }
        let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };

        if unsafe {
            #[allow(clippy::cast_lossless)]
            libc::ioctl(master_fd.as_raw_fd(), libc::TIOCSWINSZ as _, &ws)
        } != 0
        {
            return Err(PtyError::Spawn(format!(
                "TIOCSWINSZ failed for {program:?}: {}",
                io::Error::last_os_error()
            )));
        }

        (master_fd, slave_fd)
    };

    #[cfg(not(target_os = "linux"))]
    let (master_fd, slave_fd) = {
        let mut master_raw: libc::c_int = -1;
        let mut slave_raw: libc::c_int = -1;
        let mut ws = ws;
        let open_rc = unsafe {
            libc::openpty(
                &mut master_raw,
                &mut slave_raw,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut ws,
            )
        };
        if open_rc != 0 {
            return Err(PtyError::Spawn(format!(
                "openpty failed for {program:?}: {}",
                io::Error::last_os_error()
            )));
        }
        // Wrap immediately in OwnedFd so error paths never leak descriptors.
        let master_fd = unsafe { OwnedFd::from_raw_fd(master_raw) };
        let slave_fd = unsafe { OwnedFd::from_raw_fd(slave_raw) };
        set_cloexec(master_fd.as_raw_fd());
        set_cloexec(slave_fd.as_raw_fd());
        (master_fd, slave_fd)
    };

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        enable_iutf8(master_fd.as_raw_fd());
        enable_iutf8(slave_fd.as_raw_fd());
    }

    Ok((master_fd, slave_fd))
}

enum MasterRead {
    Data(usize),
    WouldBlock,
    Interrupted,
    Eof,
}

fn read_master_once(fd: RawFd, buf: &mut [u8]) -> MasterRead {
    let rc = unsafe { libc::read(fd, buf.as_mut_ptr().cast::<libc::c_void>(), buf.len()) };
    if rc > 0 {
        return MasterRead::Data(rc as usize);
    }
    if rc == 0 {
        return MasterRead::Eof;
    }
    let err = io::Error::last_os_error();
    if err.kind() == ErrorKind::Interrupted {
        MasterRead::Interrupted
    } else if err.kind() == ErrorKind::WouldBlock {
        MasterRead::WouldBlock
    } else {
        // On Linux, reading from a PTY master returns EIO once the slave closes;
        // any other non-retryable error also ends the I/O loop.
        MasterRead::Eof
    }
}

/// Drain queued outbound bytes to the non-blocking PTY master fd.
/// Returns `true` if the master write side is closed (`EIO`/`EPIPE`/fatal error).
fn drain_outbound_to_master(
    master_fd: RawFd,
    outbound: &Arc<(Mutex<OutboundState>, Condvar)>,
) -> bool {
    let mut chunk = [0u8; IO_BUF_SIZE];
    let mut written_total = 0usize;
    while written_total < MAX_WRITE_BYTES_PER_ITER {
        let to_write = {
            let ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            if ob.queue.is_empty() {
                return false;
            }
            let remaining_budget = MAX_WRITE_BYTES_PER_ITER - written_total;
            let limit = chunk.len().min(remaining_budget);
            let (first, second) = ob.queue.as_slices();
            let n1 = first.len().min(limit);
            chunk[..n1].copy_from_slice(&first[..n1]);
            let mut total = n1;
            if total < limit {
                let n2 = second.len().min(limit - total);
                chunk[total..total + n2].copy_from_slice(&second[..n2]);
                total += n2;
            }
            total
        };

        let mut offset = 0;
        while offset < to_write {
            let rc = unsafe {
                libc::write(
                    master_fd,
                    chunk[offset..to_write].as_ptr().cast::<libc::c_void>(),
                    to_write - offset,
                )
            };
            if rc > 0 {
                offset += rc as usize;
                continue;
            }
            if rc == 0 {
                if offset > 0 {
                    let mut ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
                    let drain_n = offset.min(ob.queue.len());
                    ob.queue.drain(..drain_n);
                }
                return false;
            }
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            if err.kind() == ErrorKind::WouldBlock {
                if offset > 0 {
                    let mut ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
                    let drain_n = offset.min(ob.queue.len());
                    ob.queue.drain(..drain_n);
                }
                return false;
            }
            // EIO/EPIPE or other fatal write error: clear pending writes and stop polling POLLOUT.
            let mut ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            ob.queue.clear();
            return true;
        }

        written_total += offset;
        let mut ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
        let drain_n = offset.min(ob.queue.len());
        ob.queue.drain(..drain_n);
    }
    false
}

fn run_io_loop(
    master_fd: OwnedFd,
    wake_read_fd: OwnedFd,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    outbound: Arc<(Mutex<OutboundState>, Condvar)>,
) {
    let _done_guard = IoDoneGuard {
        shared: Arc::clone(&shared),
        outbound: Arc::clone(&outbound),
    };

    let master_raw = master_fd.as_raw_fd();
    let wake_raw = wake_read_fd.as_raw_fd();
    let mut read_buf = [0u8; IO_BUF_SIZE];
    let mut write_closed = false;
    let mut master_eof = false;

    loop {
        // Always drain the self-pipe BEFORE inspecting OutboundState so no wakeup can be lost.
        drain_wake_pipe(wake_raw);

        let (stop, resize_req, has_outbound) = {
            let mut ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            let stop = ob.stop;
            let resize_req = if stop { None } else { ob.resize_req.take() };
            let has_outbound = !ob.queue.is_empty();
            (stop, resize_req, has_outbound)
        };

        if stop {
            break;
        }

        if let Some(req) = resize_req {
            let ws = libc::winsize {
                ws_row: req.rows,
                ws_col: req.cols,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let rc = unsafe {
                #[allow(clippy::cast_lossless)]
                libc::ioctl(master_raw, libc::TIOCSWINSZ as _, &ws)
            };
            let ack = if rc == 0 {
                let mut state = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                state.term.resize(req.cols, req.rows);
                state.screen_gen = state.screen_gen.wrapping_add(1);
                drop(state);
                shared.1.notify_all();
                Ok(())
            } else {
                Err(io::Error::last_os_error()
                    .raw_os_error()
                    .unwrap_or(libc::EIO))
            };
            let mut ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            ob.resize_ack = Some((req.seq, ack));
            drop(ob);
            outbound.1.notify_all();
        }

        if !write_closed && has_outbound {
            write_closed = drain_outbound_to_master(master_raw, &outbound);
        }

        if master_eof {
            break;
        }

        let want_write = if write_closed {
            false
        } else {
            let ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            !ob.queue.is_empty()
        };

        let mut master_events = libc::POLLIN;
        if want_write {
            master_events |= libc::POLLOUT;
        }

        let mut fds = [
            libc::pollfd {
                fd: master_raw,
                events: master_events,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_raw,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let poll_rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if poll_rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if poll_rc == 0 {
            continue;
        }

        let master_revents = fds[0].revents;
        if master_revents & libc::POLLNVAL != 0 {
            break;
        }

        if master_revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let mut chunks = 0usize;
            while chunks < MAX_READ_CHUNKS_PER_ITER {
                match read_master_once(master_raw, &mut read_buf) {
                    MasterRead::Data(n) => {
                        chunks += 1;
                        let pty_writes = {
                            let mut state = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                            state.term.feed(&read_buf[..n]);
                            let writes = state.term.drain_pty_writes();
                            state.screen_gen = state.screen_gen.wrapping_add(1);
                            writes
                        };
                        shared.1.notify_all();

                        if !pty_writes.is_empty() && !write_closed {
                            let mut ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
                            for reply in pty_writes {
                                ob.queue.extend(reply.as_bytes());
                            }
                        }
                    }
                    MasterRead::Interrupted => continue,
                    MasterRead::WouldBlock => break,
                    MasterRead::Eof => {
                        master_eof = true;
                        break;
                    }
                }
            }
        }

        if !master_eof && !write_closed {
            let should_flush = (master_revents & libc::POLLOUT != 0) || {
                let ob = outbound.0.lock().unwrap_or_else(|e| e.into_inner());
                !ob.queue.is_empty()
            };
            if should_flush {
                write_closed = drain_outbound_to_master(master_raw, &outbound);
            }
        }

        if master_eof {
            break;
        }
    }
}

fn exit_status_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| status.signal().map(|sig| 128 + sig).unwrap_or(-1))
}

impl PtySession {
    pub fn spawn(program: &str, args: &[String], config: PtyConfig) -> Result<Self, PtyError> {
        let cols = config.cols.max(MIN_PTY_COLS);
        let rows = config.rows.max(MIN_PTY_ROWS);

        let (master_fd, slave_fd) = open_pty_pair(program, cols, rows)?;
        let master_raw_fd = master_fd.as_raw_fd();

        let stdin_fd = slave_fd.try_clone()?;
        let stdout_fd = slave_fd.try_clone()?;
        let stderr_fd = slave_fd;

        let mut cmd = Command::new(program);
        cmd.args(args);
        cmd.env_clear();

        if config.replace_env {
            for (k, v) in &config.env {
                cmd.env(k, v);
            }
            if !config.env.contains_key("TERM") {
                cmd.env("TERM", &config.term);
            }
            if !config.env.contains_key("COLORTERM") {
                cmd.env("COLORTERM", "truecolor");
            }
        } else {
            let base_env = if config.scrub_env {
                crate::sandbox::scrub_child_environment(None)
            } else {
                std::env::vars().collect::<HashMap<String, String>>()
            };
            for (k, v) in base_env {
                cmd.env(k, v);
            }
            cmd.env("TERM", &config.term);
            cmd.env("COLORTERM", "truecolor");
            for (k, v) in &config.env {
                cmd.env(k, v);
            }
        }

        if let Some(ref dir) = config.working_dir {
            cmd.current_dir(dir);
        }

        cmd.stdin(Stdio::from(stdin_fd));
        cmd.stdout(Stdio::from(stdout_fd));
        cmd.stderr(Stdio::from(stderr_fd));

        #[cfg(target_os = "linux")]
        let expected_ppid = unsafe { libc::getpid() };

        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }

                #[allow(clippy::cast_lossless)]
                if libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }

                if master_raw_fd > 2 {
                    libc::close(master_raw_fd);
                }

                #[cfg(target_os = "linux")]
                {
                    if libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGTERM as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                        0 as libc::c_ulong,
                    ) == -1
                    {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() != expected_ppid {
                        libc::_exit(127);
                    }
                }

                libc::signal(libc::SIGCHLD, libc::SIG_DFL);
                libc::signal(libc::SIGHUP, libc::SIG_DFL);
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::signal(libc::SIGALRM, libc::SIG_DFL);

                Ok(())
            });
        }

        // `spawn_command` takes ownership of `cmd` and drops it before returning, so all
        // parent-side slave fd clones are closed immediately, guaranteeing EOF/EIO on child exit.
        let child = crate::sandbox::get_default_spawner()
            .spawn_command(cmd)
            .map_err(|err| PtyError::Spawn(format!("failed to spawn {program:?}: {err}")))?;

        set_nonblocking(master_fd.as_raw_fd())?;
        let (wake_read_fd, wake_write_fd) = create_wake_pipe()?;

        let outbound = Arc::new((Mutex::new(OutboundState::default()), Condvar::new()));
        let shared = Arc::new((
            Mutex::new(SharedState {
                term: VirtualTerminal::new(cols, rows, config.scrollback),
                screen_gen: 0,
                reader_done: false,
                exited: None,
            }),
            Condvar::new(),
        ));

        let shared_bg = Arc::clone(&shared);
        let outbound_bg = Arc::clone(&outbound);
        let io_thread = thread::Builder::new()
            .name("chobits-pty-io".to_owned())
            .spawn(move || run_io_loop(master_fd, wake_read_fd, shared_bg, outbound_bg))
            .map_err(|err| PtyError::Spawn(format!("failed to spawn PTY I/O thread: {err}")))?;

        Ok(Self {
            child: Mutex::new(child),
            outbound,
            wake_write_fd,
            shared,
            io_thread: Mutex::new(Some(io_thread)),
        })
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<(), PtyError> {
        {
            let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.exited.is_some() || state.reader_done {
                return Err(PtyError::Exited(state.exited));
            }
        }
        let closed = {
            let mut ob = self.outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            if ob.stop || ob.closed {
                true
            } else {
                if !data.is_empty() {
                    ob.queue.extend(data);
                }
                false
            }
        };
        if closed {
            let exited = self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).exited;
            return Err(PtyError::Exited(exited));
        }
        if !data.is_empty() {
            wake_io_thread(self.wake_write_fd.as_raw_fd());
        }
        Ok(())
    }

    pub fn write_str(&self, s: &str) -> Result<(), PtyError> {
        self.write_bytes(s.as_bytes())
    }

    pub fn send_line(&self, line: &str) -> Result<(), PtyError> {
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\r');
        self.write_bytes(&buf)
    }

    pub fn send_key(&self, key: TerminalKey) -> Result<(), PtyError> {
        self.write_bytes(&key.as_bytes())
    }

    pub fn is_alive(&self) -> bool {
        self.poll_exit_code().is_none()
    }

    /// Wrap `text` in terminal bracketed-paste escapes (`\x1b[200~` .. `\x1b[201~`),
    /// stripping any embedded paste markers so untrusted input cannot escape the paste.
    pub fn send_bracketed_paste(&self, text: &str) -> Result<(), PtyError> {
        let cleaned = text
            .replace("\x1b[200~", "")
            .replace("\x1b[201~", "");
        let mut buf = Vec::with_capacity(cleaned.len() + 12);
        buf.extend_from_slice(b"\x1b[200~");
        buf.extend_from_slice(cleaned.as_bytes());
        buf.extend_from_slice(b"\x1b[201~");
        self.write_bytes(&buf)
    }

    /// Send `text` as a bracketed paste, wait `settle`, and submit with `Enter` (`\r`).
    pub fn send_prompt_enter(&self, text: &str, settle: Duration) -> Result<(), PtyError> {
        self.send_bracketed_paste(text)?;
        if !settle.is_zero() {
            thread::sleep(settle);
        }
        self.send_key(TerminalKey::Enter)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), PtyError> {
        let cols = cols.max(MIN_PTY_COLS);
        let rows = rows.max(MIN_PTY_ROWS);

        let seq = {
            let mut ob = self.outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            if ob.stop || ob.closed {
                drop(ob);
                let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
                state.term.resize(cols, rows);
                state.screen_gen = state.screen_gen.wrapping_add(1);
                drop(state);
                self.shared.1.notify_all();
                return Ok(());
            }
            ob.resize_seq = ob.resize_seq.wrapping_add(1);
            let seq = ob.resize_seq;
            ob.resize_req = Some(ResizeRequest { seq, cols, rows });
            seq
        };
        wake_io_thread(self.wake_write_fd.as_raw_fd());

        let mut ob = self.outbound.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some((ack_seq, res)) = ob.resize_ack.as_ref()
                && *ack_seq >= seq
            {
                return match res {
                    Ok(()) => Ok(()),
                    Err(raw_os_err) => Err(PtyError::Io(io::Error::from_raw_os_error(*raw_os_err))),
                };
            }
            if ob.stop || ob.closed {
                drop(ob);
                let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
                state.term.resize(cols, rows);
                state.screen_gen = state.screen_gen.wrapping_add(1);
                drop(state);
                self.shared.1.notify_all();
                return Ok(());
            }
            ob = self.outbound.1.wait(ob).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub fn snapshot(&self) -> ScreenSnapshot {
        let exited = self.poll_exit_code();
        let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.term.snapshot(exited)
    }

    /// Return the monotonically increasing screen generation counter.
    pub fn screen_generation(&self) -> u64 {
        self.shared
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .screen_gen
    }

    /// Wait up to `timeout` for `screen_gen` to differ from `last_gen`, or for the reader/child to finish.
    /// Returns `(current_gen, exited_code, reader_done)`.
    pub fn wait_screen_change(&self, last_gen: u64, timeout: Duration) -> (u64, Option<i32>, bool) {
        let exited = self.poll_exit_code();
        let (lock, cvar) = &*self.shared;
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.screen_gen != last_gen || guard.reader_done || exited.is_some() {
            return (guard.screen_gen, exited.or(guard.exited), guard.reader_done);
        }
        let (new_guard, _) = cvar
            .wait_timeout_while(guard, timeout, |st| {
                st.screen_gen == last_gen && !st.reader_done && st.exited.is_none()
            })
            .unwrap_or_else(|e| e.into_inner());
        let final_gen = new_guard.screen_gen;
        let final_done = new_guard.reader_done;
        let final_exit = new_guard.exited;
        drop(new_guard);
        let polled = final_exit.or_else(|| self.poll_exit_code());
        (final_gen, polled, final_done)
    }

    pub fn visible_text(&self) -> String {
        let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.term.visible_text()
    }

    pub fn full_text(&self) -> String {
        let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.term.full_text()
    }

    pub fn visible_lines(&self) -> Vec<String> {
        let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.term.visible_lines()
    }

    pub fn cursor(&self) -> (usize, usize) {
        let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.term.cursor()
    }

    pub fn title(&self) -> Option<String> {
        let state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
        state.term.title()
    }

    pub fn wait_for<F>(
        &self,
        timeout: Duration,
        mut pred: F,
    ) -> Result<ScreenSnapshot, PtyError>
    where
        F: FnMut(&ScreenSnapshot) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.shared;

        loop {
            let exited = self.poll_exit_code();
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let snap = guard.term.snapshot(exited);
            if pred(&snap) {
                return Ok(snap);
            }

            if exited.is_some() && guard.reader_done {
                return Err(PtyError::Exited(exited));
            }

            let now = Instant::now();
            if now >= deadline {
                return Err(PtyError::Timeout(format!(
                    "condition not satisfied within {timeout:?}"
                )));
            }

            let remaining = deadline.saturating_duration_since(now);
            let wait_dur = if exited.is_some() || guard.reader_done {
                remaining.min(Duration::from_millis(25))
            } else {
                remaining.min(Duration::from_millis(50))
            };

            let screen_gen = guard.screen_gen;
            let reader_done = guard.reader_done;
            let (new_guard, _) = cvar
                .wait_timeout_while(guard, wait_dur, |st| {
                    st.screen_gen == screen_gen && st.reader_done == reader_done
                })
                .unwrap_or_else(|e| e.into_inner());

            let latest_exited = exited.or(new_guard.exited);
            let latest_snap = new_guard.term.snapshot(latest_exited);
            if pred(&latest_snap) {
                return Ok(latest_snap);
            }
            if latest_exited.is_some() && new_guard.reader_done {
                return Err(PtyError::Exited(latest_exited));
            }
        }
    }

    pub fn wait_for_text(
        &self,
        needle: &str,
        timeout: Duration,
    ) -> Result<ScreenSnapshot, PtyError> {
        self.wait_for(timeout, |snap| snap.visible_text.contains(needle))
    }

    pub fn wait_for_regex(
        &self,
        pattern: &str,
        timeout: Duration,
    ) -> Result<(ScreenSnapshot, String), PtyError> {
        let re = Regex::new(pattern)
            .map_err(|err| PtyError::InvalidState(format!("invalid regex {pattern:?}: {err}")))?;
        let mut matched = None;
        let snap = self.wait_for(timeout, |snap| {
            if let Some(m) = re.find(&snap.visible_text) {
                matched = Some(m.as_str().to_owned());
                true
            } else {
                false
            }
        })?;
        Ok((snap, matched.unwrap_or_default()))
    }

    pub fn try_wait(&self) -> Result<Option<i32>, PtyError> {
        if let Some(code) = self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).exited {
            return Ok(Some(code));
        }
        let status = {
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            child.try_wait()?
        };
        if let Some(exit_status) = status {
            let code = exit_status_code(exit_status);
            let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            state.exited = Some(code);
            drop(state);
            self.shared.1.notify_all();
            Ok(Some(code))
        } else {
            Ok(None)
        }
    }

    pub fn wait_exit(&self, timeout: Duration) -> Result<i32, PtyError> {
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.shared;
        loop {
            if let Some(code) = self.try_wait()? {
                return Ok(code);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(PtyError::Timeout(format!(
                    "process did not exit within {timeout:?}"
                )));
            }
            let wait_dur = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(20));
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.exited.is_some() {
                continue;
            }
            let _ = cvar.wait_timeout(guard, wait_dur);
        }
    }

    pub fn terminate(&self, grace: Duration) {
        let exited_code = {
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            if let Ok(Some(status)) = child.try_wait() {
                Some(exit_status_code(status))
            } else {
                crate::sandbox::terminate_child_process_group(&mut child, grace);
                match child.try_wait() {
                    Ok(Some(status)) => Some(exit_status_code(status)),
                    _ => None,
                }
            }
        };
        if let Some(code) = exited_code {
            let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            state.exited = Some(code);
            drop(state);
            self.shared.1.notify_all();
        }

        {
            let mut ob = self.outbound.0.lock().unwrap_or_else(|e| e.into_inner());
            ob.stop = true;
        }
        self.outbound.1.notify_all();
        wake_io_thread(self.wake_write_fd.as_raw_fd());

        let join_handle = self
            .io_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(handle) = join_handle {
            let deadline = Instant::now() + IO_JOIN_TIMEOUT;
            loop {
                if handle.is_finished() {
                    let _ = handle.join();
                    break;
                }
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn poll_exit_code(&self) -> Option<i32> {
        if let Some(code) = self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).exited {
            return Some(code);
        }
        let newly_exited = {
            let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
            match child.try_wait() {
                Ok(Some(status)) => Some(exit_status_code(status)),
                _ => None,
            }
        };
        if let Some(code) = newly_exited {
            let mut state = self.shared.0.lock().unwrap_or_else(|e| e.into_inner());
            state.exited = Some(code);
            drop(state);
            self.shared.1.notify_all();
        }
        newly_exited
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        self.terminate(DEFAULT_DROP_GRACE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_key_encodings() {
        assert_eq!(TerminalKey::Enter.as_bytes(), b"\r");
        assert_eq!(TerminalKey::Tab.as_bytes(), b"\t");
        assert_eq!(TerminalKey::BackTab.as_bytes(), b"\x1b[Z");
        assert_eq!(TerminalKey::Backspace.as_bytes(), b"\x7f");
        assert_eq!(TerminalKey::Escape.as_bytes(), b"\x1b");
        assert_eq!(TerminalKey::Up.as_bytes(), b"\x1b[A");
        assert_eq!(TerminalKey::Down.as_bytes(), b"\x1b[B");
        assert_eq!(TerminalKey::Right.as_bytes(), b"\x1b[C");
        assert_eq!(TerminalKey::Left.as_bytes(), b"\x1b[D");
        assert_eq!(TerminalKey::Home.as_bytes(), b"\x1b[H");
        assert_eq!(TerminalKey::End.as_bytes(), b"\x1b[F");
        assert_eq!(TerminalKey::PageUp.as_bytes(), b"\x1b[5~");
        assert_eq!(TerminalKey::PageDown.as_bytes(), b"\x1b[6~");
        assert_eq!(TerminalKey::Delete.as_bytes(), b"\x1b[3~");
        assert_eq!(TerminalKey::CtrlC.as_bytes(), b"\x03");
        assert_eq!(TerminalKey::CtrlD.as_bytes(), b"\x04");
        assert_eq!(TerminalKey::CtrlZ.as_bytes(), b"\x1a");
        assert_eq!(TerminalKey::Char('a').as_bytes(), b"a");
        assert_eq!(TerminalKey::Char('中').as_bytes(), "中".as_bytes());
    }

    #[test]
    fn virtual_terminal_strips_sgr_colors() {
        let mut vt = VirtualTerminal::new(80, 24, 100);
        vt.feed(b"\x1b[1;38;2;255;128;0mHello\x1b[0m \x1b[32mWorld\x1b[0m   \r\n");
        assert_eq!(vt.visible_text(), "Hello World");
        assert_eq!(vt.visible_lines()[0], "Hello World");
    }

    #[test]
    fn virtual_terminal_cursor_position_and_erase_line() {
        let mut vt = VirtualTerminal::new(40, 10, 100);
        vt.feed(b"\x1b[2;5HABCDE");
        assert_eq!(vt.cursor(), (1, 9));
        let lines = vt.visible_lines();
        assert_eq!(lines[0], "");
        assert_eq!(lines[1], "    ABCDE");
        assert_eq!(vt.visible_text(), "\n    ABCDE");

        vt.feed(b"\r\x1b[2KReplaced");
        let lines = vt.visible_lines();
        assert_eq!(lines[1], "Replaced");
        assert_eq!(vt.cursor(), (1, 8));
    }

    #[test]
    fn virtual_terminal_alt_screen_round_trip() {
        let mut vt = VirtualTerminal::new(40, 6, 50);
        vt.feed(b"primary line");
        assert!(!vt.is_alt_screen());
        assert_eq!(vt.visible_text(), "primary line");

        vt.feed(b"\x1b[?1049h\x1b[1;1Halt screen content");
        assert!(vt.is_alt_screen());
        assert_eq!(vt.visible_text(), "alt screen content");
        assert_eq!(vt.full_text(), "alt screen content");

        vt.feed(b"\x1b[?1049l");
        assert!(!vt.is_alt_screen());
        assert_eq!(vt.visible_text(), "primary line");
    }

    #[test]
    fn virtual_terminal_scrollback_history() {
        let mut vt = VirtualTerminal::new(40, 3, 20);
        for i in 1..=6 {
            vt.feed(format!("line {i}\r\n").as_bytes());
        }
        let visible = vt.visible_text();
        assert!(!visible.contains("line 1"));
        assert!(visible.contains("line 5"));
        assert!(visible.contains("line 6"));

        let full = vt.full_text();
        assert!(full.contains("line 1"));
        assert!(full.contains("line 6"));
    }

    #[test]
    fn virtual_terminal_osc_title() {
        let mut vt = VirtualTerminal::new(40, 10, 50);
        assert_eq!(vt.title(), None);

        vt.feed(b"\x1b]0;Login\x07");
        assert_eq!(vt.title().as_deref(), Some("Login"));

        vt.feed(b"\x1b]2;Dashboard\x1b\\");
        assert_eq!(vt.title().as_deref(), Some("Dashboard"));
    }

    #[test]
    fn virtual_terminal_wide_cjk_chars() {
        let mut vt = VirtualTerminal::new(40, 6, 50);
        vt.feed("你好world\r\n日本語OK".as_bytes());
        let lines = vt.visible_lines();
        assert_eq!(lines[0], "你好world");
        assert_eq!(lines[1], "日本語OK");
        assert_eq!(vt.visible_text(), "你好world\n日本語OK");
    }

    #[test]
    fn virtual_terminal_dsr_and_da_pty_writes() {
        let mut vt = VirtualTerminal::new(80, 24, 50);
        vt.feed(b"\x1b[3;7H\x1b[6n");
        assert_eq!(vt.drain_pty_writes(), vec!["\x1b[3;7R".to_owned()]);
        assert!(vt.drain_pty_writes().is_empty());

        vt.feed(b"\x1b[c");
        let da = vt.drain_pty_writes();
        assert_eq!(da.len(), 1);
        assert!(da[0].starts_with("\x1b[?") && da[0].ends_with('c'));
    }

    #[test]
    fn virtual_terminal_resize_updates_dimensions() {
        let mut vt = VirtualTerminal::new(40, 10, 50);
        vt.feed(b"persist me");
        vt.resize(80, 20);
        let snap = vt.snapshot(None);
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 20);
        assert_eq!(snap.visible_lines.len(), 20);
        assert!(snap.visible_text.contains("persist me"));
    }

    #[test]
    fn virtual_terminal_preserves_wrapline_urls() {
        let url = "https://auth.example.com/oauth2/authorize?client_id=chobits&redirect_uri=http://127.0.0.1:8765/callback&response_type=code&scope=openid+profile+email&state=xyz123";
        assert!(url.len() > 140);

        let mut vt = VirtualTerminal::new(40, 8, 50);
        vt.feed(format!("{url}\r\nnext line").as_bytes());
        assert!(vt.visible_text().contains(url));
        assert!(vt.full_text().contains(url));
        assert!(vt.visible_text().contains("\nnext line"));

        // Trailing space on a wrapped row must be preserved when joining.
        let spaced = format!("{}tail", "x".repeat(39) + " ");
        let mut vt_spaced = VirtualTerminal::new(40, 4, 20);
        vt_spaced.feed(spaced.as_bytes());
        assert_eq!(vt_spaced.visible_text(), spaced);
        assert_eq!(vt_spaced.full_text(), spaced);
    }

    fn is_pty_unavailable_errno(code: i32) -> bool {
        matches!(
            code,
            libc::EACCES | libc::EPERM | libc::ENOENT | libc::ENXIO
        )
    }

    fn is_pty_unavailable_message(msg: &str) -> bool {
        [libc::EACCES, libc::EPERM, libc::ENOENT, libc::ENXIO]
            .into_iter()
            .any(|code| msg.contains(&format!("(os error {code})")))
    }

    fn try_spawn_pty_for_test(
        program: &str,
        args: &[String],
        config: PtyConfig,
    ) -> Option<PtySession> {
        match PtySession::spawn(program, args, config) {
            Ok(session) => Some(session),
            Err(PtyError::Io(err)) if err.raw_os_error().is_some_and(is_pty_unavailable_errno) => {
                eprintln!("skipping PTY test (PTY unavailable in sandbox): {err}");
                None
            }
            Err(PtyError::Spawn(msg)) if is_pty_unavailable_message(&msg) => {
                eprintln!("skipping PTY test (PTY unavailable in sandbox): {msg}");
                None
            }
            Err(err) => panic!("unexpected PtySession::spawn failure: {err}"),
        }
    }

    #[test]
    fn pty_session_interactive_prompt_and_color_output() {
        let script = "printf '\\033[32mEnter name:\\033[0m '\nIFS= read -r name\nprintf 'Hello, %s!\\n' \"$name\"\n";
        let args = vec!["-c".to_owned(), script.to_owned()];
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, PtyConfig::default()) else {
            return;
        };

        let snap = session
            .wait_for_text("Enter name:", Duration::from_secs(5))
            .unwrap();
        assert!(snap.visible_text.contains("Enter name:"));

        session.send_line("Chobits").unwrap();
        let (done, matched) = session
            .wait_for_regex(r"Hello, (\w+)!", Duration::from_secs(5))
            .unwrap();
        assert_eq!(matched, "Hello, Chobits!");
        assert!(done.visible_text.contains("Hello, Chobits!"));

        let code = session.wait_exit(Duration::from_secs(5)).unwrap();
        assert_eq!(code, 0);
    }

    #[test]
    fn pty_session_ctrl_c_interrupt() {
        // Wait in a shell builtin (`read`) rather than an external `sleep` child to avoid
        // bash's fork/exec SIGINT race where a child absorbs Ctrl+C before execve("sleep").
        let script = "trap 'echo CAUGHT_INT; exit 0' INT\necho ARMED\nwhile IFS= read -r _; do :; done\n";
        let args = vec!["-c".to_owned(), script.to_owned()];
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, PtyConfig::default()) else {
            return;
        };

        session
            .wait_for_text("ARMED", Duration::from_secs(5))
            .unwrap();
        session.send_key(TerminalKey::CtrlC).unwrap();
        session
            .wait_for_text("CAUGHT_INT", Duration::from_secs(5))
            .unwrap();
        assert_eq!(session.wait_exit(Duration::from_secs(5)).unwrap(), 0);
    }

    #[test]
    fn pty_session_resize_updates_child_tty_size() {
        let script = "echo READY\nIFS= read -r _\nstty size\n";
        let args = vec!["-c".to_owned(), script.to_owned()];
        let cfg = PtyConfig {
            cols: 80,
            rows: 24,
            ..PtyConfig::default()
        };
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, cfg) else {
            return;
        };

        session
            .wait_for_text("READY", Duration::from_secs(5))
            .unwrap();
        session.resize(96, 32).unwrap();
        session.send_line("go").unwrap();

        let snap = session
            .wait_for_text("32 96", Duration::from_secs(5))
            .unwrap();
        assert_eq!(snap.cols, 96);
        assert_eq!(snap.rows, 32);
        assert_eq!(session.wait_exit(Duration::from_secs(5)).unwrap(), 0);
    }

    #[test]
    fn pty_session_auto_responds_to_dsr_query() {
        let script = "\
stty -echo -icanon min 1 time 0
printf '\\033[3;7H\\033[6n'
resp=$(dd bs=1 count=6 2>/dev/null)
stty echo icanon
printf '\\nDSR=[%s]\\n' \"$(printf '%s' \"$resp\" | tr '\\033' 'E')\"
";
        let args = vec!["-c".to_owned(), script.to_owned()];
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, PtyConfig::default()) else {
            return;
        };

        session
            .wait_for_text("DSR=[E[3;7R]", Duration::from_secs(5))
            .unwrap();
        assert_eq!(session.wait_exit(Duration::from_secs(5)).unwrap(), 0);
    }

    #[test]
    fn pty_session_large_write_with_dsr_no_deadlock() {
        let script = "\
stty -echo -icanon min 1 time 0
printf 'READY\\n'
i=0
while [ $i -lt 50 ]; do
  printf '\\033[4;5H\\033[6n'
  i=$((i + 1))
done
dd bs=1 count=65536 of=/dev/null 2>/dev/null
printf '\\nLARGE_OK\\n'
";
        let args = vec!["-c".to_owned(), script.to_owned()];
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, PtyConfig::default()) else {
            return;
        };

        session
            .wait_for_text("READY", Duration::from_secs(5))
            .unwrap();

        let payload = vec![b'A'; 65_536];
        let start = Instant::now();
        session.write_bytes(&payload).unwrap();
        assert!(start.elapsed() < Duration::from_secs(2));

        session
            .wait_for_text("LARGE_OK", Duration::from_secs(10))
            .unwrap();
        assert_eq!(session.wait_exit(Duration::from_secs(5)).unwrap(), 0);
    }

    #[test]
    fn pty_session_fast_exit_drains_output_and_reports_exited() {
        let args = vec!["-c".to_owned(), "printf 'FAST_OK\\n'; exit 7".to_owned()];
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, PtyConfig::default()) else {
            return;
        };

        let snap = session
            .wait_for_text("FAST_OK", Duration::from_secs(5))
            .unwrap();
        assert!(snap.visible_text.contains("FAST_OK"));

        let err = session
            .wait_for_text("NEVER_PRESENT", Duration::from_secs(5))
            .unwrap_err();
        assert!(matches!(err, PtyError::Exited(Some(7))));
    }

    #[test]
    fn pty_session_timeout_and_drop_cleanup() {
        let args = vec!["-c".to_owned(), "echo STILL_HERE; sleep 60".to_owned()];
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, PtyConfig::default()) else {
            return;
        };

        session
            .wait_for_text("STILL_HERE", Duration::from_secs(5))
            .unwrap();
        let err = session
            .wait_for_text("NOPE", Duration::from_millis(120))
            .unwrap_err();
        assert!(matches!(err, PtyError::Timeout(_)));

        let pid = session
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .id() as libc::pid_t;
        drop(session);

        // Verify the dropped child process is no longer alive.
        let rc = unsafe { libc::kill(pid, 0) };
        assert_eq!(rc, -1);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pty_session_drop_exits_promptly_with_detached_grandchild() {
        if Command::new("sh")
            .args(["-c", "command -v setsid >/dev/null 2>&1"])
            .status()
            .is_ok_and(|s| !s.success())
        {
            eprintln!("skipping PTY test: setsid not found in PATH");
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("gc.pid");
        let mut cfg = PtyConfig::default();
        cfg.env.insert(
            "GC_PID_FILE".to_owned(),
            pid_file.to_string_lossy().into_owned(),
        );
        let script =
            "setsid sh -c 'echo $$ > \"$GC_PID_FILE\"; echo GC_READY; sleep 10' &\nsleep 30\n";
        let args = vec!["-c".to_owned(), script.to_owned()];
        let Some(session) = try_spawn_pty_for_test("/bin/sh", &args, cfg) else {
            return;
        };

        session
            .wait_for_text("GC_READY", Duration::from_secs(5))
            .unwrap();
        let gc_pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        let drop_start = Instant::now();
        drop(session);
        let drop_elapsed = drop_start.elapsed();

        unsafe {
            libc::kill(gc_pid, libc::SIGKILL);
        }
        assert!(
            drop_elapsed < Duration::from_secs(2),
            "drop blocked for {drop_elapsed:?} with detached grandchild holding slave PTY"
        );
    }

    #[test]
    fn pty_replace_env_excludes_parent_env_and_bracketed_paste_sanitizes() {
        // SAFETY: test-local env var set before spawning isolated child.
        let marker = "CHOBITS_PTY_PARENT_MARKER_TEST";
        let mut cfg = PtyConfig::default();
        cfg.replace_env = true;
        cfg.env.insert("KEEP_ONLY_THIS".to_owned(), "yes42".to_owned());
        cfg.env
            .insert("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
        let args = vec![
            "-c".to_owned(),
            format!("printf 'KEEP=%s|PARENT=%s|TERM=%s\\n' \"$KEEP_ONLY_THIS\" \"${{{marker}:-UNSET}}\" \"$TERM\""),
        ];
        unsafe {
            std::env::set_var(marker, "SHOULD_NOT_LEAK");
        }
        let Some(session) = try_spawn_pty_for_test("sh", &args, cfg) else {
            return;
        };
        let snap = session
            .wait_for_text("KEEP=yes42|PARENT=UNSET|TERM=xterm-256color", Duration::from_secs(5))
            .unwrap();
        assert!(snap.visible_text.contains("PARENT=UNSET"));
        assert!(session.wait_exit(Duration::from_secs(2)).is_ok());
        assert!(!session.is_alive());

        // Verify send_bracketed_paste strips embedded end markers and wraps cleanly.
        let mut cfg2 = PtyConfig::default();
        cfg2.replace_env = false;
        let args2 = vec![
            "-c".to_owned(),
            "stty raw -echo; head -c 18 | od -An -tx1 | tr -d ' \\n'; echo ''".to_owned(),
        ];
        let Some(session2) = try_spawn_pty_for_test("sh", &args2, cfg2) else {
            return;
        };
        assert!(session2.is_alive());
        session2
            .send_bracketed_paste("a\x1b[201~b\x1b[200~c")
            .unwrap();
        // Expect: \x1b[200~ (6 bytes) + "abc" (3 bytes) + \x1b[201~ (6 bytes) = 15 bytes.
        // Send 3 trailing bytes so head -c 18 finishes.
        session2.write_str("xyz").unwrap();
        let snap2 = session2
            .wait_for_text("1b5b3230307e6162631b5b3230317e", Duration::from_secs(5))
            .unwrap();
        assert!(snap2.visible_text.contains("1b5b3230307e6162631b5b3230317e"));
    }
}
