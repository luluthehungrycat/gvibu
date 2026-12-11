//! Allocation-free, typed contracts layered over raw VIBIX syscalls.

use crate::sys;

/// A decoded VIBIX syscall failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SysError {
    /// A negative errno value returned by the kernel.
    Errno(u64),
    /// The syscall-specific `u64::MAX` failure sentinel.
    FailureSentinel,
    /// A non-empty write made no progress.
    WriteZero,
    /// The kernel reported more bytes than were requested.
    InvalidWriteCount,
}

pub type SysResult<T> = Result<T, SysError>;

/// The call blocked the process; retry it (VIBIX `SYSCALL.md`, "Blocking
/// calls"). The kernel returns `-EAGAIN` once the process is woken.
pub const EAGAIN: u64 = 11;
pub const ENOENT: u64 = 2;
pub const EBADF: u64 = 9;
pub const ENOTDIR: u64 = 20;
pub const EISDIR: u64 = 21;
pub const EEXIST: u64 = 17;
pub const EFBIG: u64 = 27;
pub const ENOSPC: u64 = 28;
pub const EROFS: u64 = 30;
pub const EPIPE: u64 = 32;
pub const ENAMETOOLONG: u64 = 36;
pub const EBUSY: u64 = 16;
pub const ENOTEMPTY: u64 = 39;
pub const EXDEV: u64 = 18;
pub const EINVAL: u64 = 22;

/// `open` flags understood by the VIBIX VFS.
pub const O_RDONLY: i32 = 0;
pub const O_WRONLY: i32 = 1;
pub const O_CREAT: i32 = 0x0200;
pub const O_TRUNC: i32 = 0x0400;

/// Human-readable text for the errno values VIBIX reports.
pub fn error_text(error: SysError) -> &'static str {
    match error {
        SysError::Errno(ENOENT) => "No such file or directory",
        SysError::Errno(EBADF) => "Bad file descriptor",
        SysError::Errno(ENOTDIR) => "Not a directory",
        SysError::Errno(EISDIR) => "Is a directory",
        SysError::Errno(EEXIST) => "File exists",
        SysError::Errno(EFBIG) => "File too large",
        SysError::Errno(ENOSPC) => "No space left on device",
        SysError::Errno(EBUSY) => "Device or resource busy",
        SysError::Errno(ENOTEMPTY) => "Directory not empty",
        SysError::Errno(EROFS) => "Read-only file system",
        SysError::Errno(EPIPE) => "Broken pipe",
        SysError::Errno(ENAMETOOLONG) => "File name too long",
        SysError::Errno(EXDEV) => "Invalid cross-device link",
        SysError::Errno(EINVAL) => "Invalid argument",
        SysError::Errno(_) | SysError::FailureSentinel => "I/O error",
        SysError::WriteZero | SysError::InvalidWriteCount => "write failed",
    }
}

/// Convert a raw VIBIX return value before using it as a successful value.
#[inline]
pub const fn decode_raw(raw: u64) -> SysResult<u64> {
    if raw == u64::MAX {
        Err(SysError::FailureSentinel)
    } else if (raw as i64) < 0 {
        Err(SysError::Errno((raw as i64).unsigned_abs()))
    } else {
        Ok(raw)
    }
}

/// A non-negative VIBIX file descriptor.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Fd(i32);

impl Fd {
    pub const STDIN: Self = Self(0);
    pub const STDOUT: Self = Self(1);
    pub const STDERR: Self = Self(2);

    pub const fn from_raw(raw: i32) -> Option<Self> {
        if raw < 0 {
            None
        } else {
            Some(Self(raw))
        }
    }

    pub const fn raw(self) -> i32 {
        self.0
    }
}

/// Issue one checked compatibility write through syscall 1.
#[inline]
pub fn write(fd: Fd, bytes: &[u8]) -> SysResult<usize> {
    if bytes.is_empty() {
        return Ok(0);
    }

    let raw = unsafe { sys::sys_write(fd.raw(), bytes.as_ptr(), bytes.len()) };
    let count = decode_raw(raw)? as usize;
    if count > bytes.len() {
        Err(SysError::InvalidWriteCount)
    } else {
        Ok(count)
    }
}

/// Read up to `buf.len()` bytes from `fd`. `Ok(0)` is end of file.
///
/// A read that had to wait returns `-EAGAIN` after the wakeup; it is retried
/// here, so callers only see data, end of file, or a real error.
#[inline]
pub fn read(fd: Fd, buf: &mut [u8]) -> SysResult<usize> {
    read_with(fd, buf, |fd, buf| {
        decode_raw(unsafe { sys::sys_read(fd.raw(), buf.as_mut_ptr(), buf.len()) })
    })
}

/// Testable read implementation over an injected single-read function.
#[inline]
pub fn read_with<F>(fd: Fd, buf: &mut [u8], mut read_once: F) -> SysResult<usize>
where
    F: FnMut(Fd, &mut [u8]) -> SysResult<u64>,
{
    if buf.is_empty() {
        return Ok(0);
    }
    loop {
        match read_once(fd, buf) {
            Err(SysError::Errno(EAGAIN)) => continue,
            Err(error) => return Err(error),
            Ok(count) if count as usize > buf.len() => return Err(SysError::InvalidWriteCount),
            Ok(count) => return Ok(count as usize),
        }
    }
}

/// Copy `path` into a NUL-terminated buffer. Paths longer than 255 bytes
/// (or containing NUL) are rejected.
fn c_path(path: &str) -> SysResult<[u8; 256]> {
    let mut c_path = [0u8; 256];
    if path.len() >= c_path.len() || path.as_bytes().contains(&0) {
        return Err(SysError::Errno(ENAMETOOLONG));
    }
    c_path[..path.len()].copy_from_slice(path.as_bytes());
    Ok(c_path)
}

/// Open `path` read-only.
pub fn open_read(path: &str) -> SysResult<Fd> {
    let c_path = c_path(path)?;
    let raw = unsafe { sys::sys_open(c_path.as_ptr(), O_RDONLY, 0) };
    let fd = decode_raw(raw)?;
    Fd::from_raw(fd as i32).ok_or(SysError::FailureSentinel)
}

/// Open `path` for writing, creating it or truncating it to zero bytes.
pub fn open_truncate(path: &str) -> SysResult<Fd> {
    let c_path = c_path(path)?;
    let raw = unsafe { sys::sys_open(c_path.as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o644) };
    let fd = decode_raw(raw)?;
    Fd::from_raw(fd as i32).ok_or(SysError::FailureSentinel)
}

/// Terminal local-mode bits in `c_lflag` (offset 12 of the 60-byte termios).
pub const ISIG: u32 = 0x1;
pub const ICANON: u32 = 0x2;
pub const ECHO: u32 = 0x8;
const LFLAG_OFFSET: usize = 12;

/// `c_lflag` of the terminal on `fd`; fails with `ENOTTY` for non-terminals.
pub fn terminal_lflag(fd: Fd) -> SysResult<u32> {
    let mut termios = [0u8; 60];
    decode_raw(unsafe { sys::sys_tcgetattr(fd.raw(), termios.as_mut_ptr()) })?;
    let mut lflag = [0u8; 4];
    lflag.copy_from_slice(&termios[LFLAG_OFFSET..LFLAG_OFFSET + 4]);
    Ok(u32::from_ne_bytes(lflag))
}

/// Set `c_lflag` of the terminal on `fd`, keeping its other settings.
pub fn set_terminal_lflag(fd: Fd, lflag: u32) -> SysResult<()> {
    let mut termios = [0u8; 60];
    decode_raw(unsafe { sys::sys_tcgetattr(fd.raw(), termios.as_mut_ptr()) })?;
    termios[LFLAG_OFFSET..LFLAG_OFFSET + 4].copy_from_slice(&lflag.to_ne_bytes());
    decode_raw(unsafe { sys::sys_tcsetattr(fd.raw(), termios.as_ptr()) }).map(|_| ())
}

/// `TIOCGWINSZ`: rows and columns of the terminal on `fd`.
pub fn window_size(fd: Fd) -> SysResult<(u16, u16)> {
    let mut winsize = [0u8; 8];
    decode_raw(unsafe { sys::sys_ioctl(fd.raw(), 0x5413, winsize.as_mut_ptr()) })?;
    Ok((
        u16::from_ne_bytes([winsize[0], winsize[1]]),
        u16::from_ne_bytes([winsize[2], winsize[3]]),
    ))
}

/// Remove the file name `path`.
pub fn unlink(path: &str) -> SysResult<()> {
    let c_path = c_path(path)?;
    decode_raw(unsafe { sys::sys_unlink(c_path.as_ptr()) }).map(|_| ())
}

/// Create the directory `path`.
pub fn mkdir(path: &str) -> SysResult<()> {
    let c_path = c_path(path)?;
    decode_raw(unsafe { sys::sys_mkdir(c_path.as_ptr()) }).map(|_| ())
}

/// Rename `old` to `new` (same file system; replaces a file or an empty
/// directory of the same kind).
pub fn rename(old: &str, new: &str) -> SysResult<()> {
    let c_old = c_path(old)?;
    let c_new = c_path(new)?;
    decode_raw(unsafe { sys::sys_rename(c_old.as_ptr(), c_new.as_ptr()) }).map(|_| ())
}

/// Remove the empty directory `path`.
pub fn rmdir(path: &str) -> SysResult<()> {
    let c_path = c_path(path)?;
    decode_raw(unsafe { sys::sys_rmdir(c_path.as_ptr()) }).map(|_| ())
}

/// Size of one VIBIX directory record (`struct Dirent`, padded to 8 bytes).
pub const DIRENT_SIZE: usize = 280;
/// Offset of `d_type` and `d_name` inside a directory record.
pub const DIRENT_TYPE_OFFSET: usize = 18;
pub const DIRENT_NAME_OFFSET: usize = 19;
/// `d_type` of a directory.
pub const DT_DIR: u8 = 4;

/// File type bits of `st_mode` (offset 24 of the 144-byte `struct stat`).
pub const S_IFMT: u32 = 0o170000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;

/// `st_mode` of `path`.
pub fn stat_mode(path: &str) -> SysResult<u32> {
    let c_path = c_path(path)?;
    let mut statbuf = [0u8; 144];
    decode_raw(unsafe { sys::sys_stat(c_path.as_ptr(), statbuf.as_mut_ptr()) })?;
    Ok(u32::from_ne_bytes([statbuf[24], statbuf[25], statbuf[26], statbuf[27]]))
}

/// Device, inode and `st_mode` of `path`; `(dev, ino)` names one file.
pub fn stat_ident(path: &str) -> SysResult<(u64, u64, u32)> {
    let c_path = c_path(path)?;
    let mut statbuf = [0u8; 144];
    decode_raw(unsafe { sys::sys_stat(c_path.as_ptr(), statbuf.as_mut_ptr()) })?;
    let word = |at: usize| {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&statbuf[at..at + 8]);
        u64::from_ne_bytes(bytes)
    };
    let mode = u32::from_ne_bytes([statbuf[24], statbuf[25], statbuf[26], statbuf[27]]);
    Ok((word(0), word(8), mode))
}

/// The working directory, read into `buf`.
pub fn getcwd(buf: &mut [u8]) -> SysResult<&[u8]> {
    decode_raw(unsafe { sys::sys_getcwd(buf.as_mut_ptr(), buf.len()) })?;
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    Ok(&buf[..len])
}

/// Size of one `getprocs` record: `u32 pid, ppid, pgid, state`, then a
/// NUL-padded 32-byte program name.
pub const PROC_RECORD_SIZE: usize = 48;

/// Fill `buf` with process records. Returns how many processes exist, which
/// is more than were written when `buf` is too small.
pub fn getprocs(buf: &mut [u8]) -> SysResult<usize> {
    decode_raw(unsafe { sys::sys_getprocs(buf.as_mut_ptr(), buf.len()) }).map(|n| n as usize)
}

/// Bytes of free memory from `brk`, never released (the process exits).
///
/// # Safety
///
/// The caller must not move the break below the end of the returned region
/// (with `brk`) while the slice is in use, and must not reach the region
/// through any other pointer; otherwise two live `&mut` could alias.
pub unsafe fn brk_buffer(size: usize) -> Option<&'static mut [u8]> {
    let start = brk(0).ok()?;
    let end = brk(start.checked_add(size)?).ok()?;
    if end < start + size {
        return None;
    }
    // SAFETY: the kernel mapped [start, end) for this process only and
    // nothing else refers to it.
    Some(unsafe { core::slice::from_raw_parts_mut(start as *mut u8, size) })
}

/// Read directory records into `buf` (a multiple of `DIRENT_SIZE` bytes).
/// Returns the number of records; 0 at the end of the directory.
pub fn getdents(fd: Fd, buf: &mut [u8]) -> SysResult<usize> {
    let count = buf.len() / DIRENT_SIZE;
    decode_raw(unsafe { sys::sys_getdents(fd.raw(), buf.as_mut_ptr(), count) }).map(|n| n as usize)
}

/// Name and `d_type` of a directory record.
pub fn dirent_fields(record: &[u8]) -> (&[u8], u8) {
    let name = &record[DIRENT_NAME_OFFSET..];
    let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    (&name[..len], record[DIRENT_TYPE_OFFSET])
}

/// Close a descriptor, ignoring errors (nothing useful can be done).
pub fn close(fd: Fd) {
    let _ = sys::sys_close(fd.raw());
}

/// Write all bytes, retrying short writes and rejecting zero progress.
#[inline]
pub fn write_all(fd: Fd, bytes: &[u8]) -> SysResult<()> {
    write_all_with(fd, bytes, write)
}

/// Testable write-all implementation over an injected single-write function.
#[inline]
pub fn write_all_with<F>(fd: Fd, bytes: &[u8], mut write_once: F) -> SysResult<()>
where
    F: FnMut(Fd, &[u8]) -> SysResult<usize>,
{
    let mut offset = 0;
    while offset < bytes.len() {
        let count = match write_once(fd, &bytes[offset..]) {
            // A full pipe blocked the writer; retry after the wakeup.
            Err(SysError::Errno(EAGAIN)) => continue,
            other => other?,
        };
        if count == 0 {
            return Err(SysError::WriteZero);
        }
        let remaining = bytes.len() - offset;
        if count > remaining {
            return Err(SysError::InvalidWriteCount);
        }
        offset += count;
    }
    Ok(())
}

#[inline]
pub fn write_stdout(bytes: &[u8]) -> SysResult<()> {
    write_all(Fd::STDOUT, bytes)
}

#[inline]
pub fn write_stderr(bytes: &[u8]) -> SysResult<()> {
    write_all(Fd::STDERR, bytes)
}

/// Decode a raw program-break result without issuing a syscall.
#[inline]
pub const fn decode_brk(raw: u64) -> SysResult<usize> {
    match decode_raw(raw) {
        Ok(value) => Ok(value as usize),
        Err(error) => Err(error),
    }
}

/// Query or update the process break without exposing an unchecked pointer.
#[inline]
pub fn brk(addr: usize) -> SysResult<usize> {
    decode_brk(sys::sys_brk(addr))
}

#[cfg(test)]
mod tests {
    use super::{
        brk, decode_brk, decode_raw, error_text, read_with, write_all_with, Fd, SysError, EAGAIN,
        EBADF, ENOENT, EPIPE, EROFS,
    };

    #[test]
    fn decodes_negative_errno() {
        assert_eq!(decode_raw((-9i64) as u64), Err(SysError::Errno(9)));
    }

    #[test]
    fn safely_decodes_minimum_signed_raw_value() {
        assert_eq!(
            decode_raw(i64::MIN as u64),
            Err(SysError::Errno(1u64 << 63))
        );
    }

    #[test]
    fn decodes_failure_sentinel() {
        assert_eq!(decode_raw(u64::MAX), Err(SysError::FailureSentinel));
    }

    #[test]
    fn preserves_non_negative_values() {
        assert_eq!(decode_raw(13), Ok(13));
    }

    #[test]
    fn rejects_negative_descriptors() {
        assert_eq!(Fd::from_raw(-1), None);
        assert_eq!(Fd::from_raw(3).map(Fd::raw), Some(3));
    }

    #[test]
    fn standard_descriptors_are_stable() {
        assert_eq!(Fd::STDIN.raw(), 0);
        assert_eq!(Fd::STDOUT.raw(), 1);
        assert_eq!(Fd::STDERR.raw(), 2);
    }

    #[test]
    fn routes_stdout_and_stderr_without_syscalls() {
        let mut seen = [0; 2];
        write_all_with(Fd::STDOUT, b"out", |fd, bytes| {
            seen[0] = fd.raw();
            assert_eq!(bytes, b"out");
            Ok(bytes.len())
        })
        .unwrap();
        write_all_with(Fd::STDERR, b"err", |fd, bytes| {
            seen[1] = fd.raw();
            assert_eq!(bytes, b"err");
            Ok(bytes.len())
        })
        .unwrap();
        assert_eq!(seen, [1, 2]);
    }

    #[test]
    fn retries_short_writes() {
        let mut calls = 0;
        write_all_with(Fd::STDOUT, b"abcd", |_fd, bytes| {
            calls += 1;
            Ok(bytes.len().min(2))
        })
        .unwrap();
        assert_eq!(calls, 2);
    }

    #[test]
    fn rejects_zero_progress() {
        assert_eq!(
            write_all_with(Fd::STDOUT, b"x", |_fd, _bytes| Ok(0)),
            Err(SysError::WriteZero)
        );
    }

    #[test]
    fn propagates_invalid_descriptor_errno() {
        assert_eq!(
            write_all_with(Fd::STDOUT, b"x", |_fd, _bytes| {
                decode_raw((-9i64) as u64).map(|_| 1)
            }),
            Err(SysError::Errno(9))
        );
    }
    #[test]
    fn write_all_retries_after_blocking() {
        let mut calls = 0;
        write_all_with(Fd::STDOUT, b"ab", |_fd, bytes| {
            calls += 1;
            if calls == 1 {
                decode_raw((-(EAGAIN as i64)) as u64).map(|_| 0)
            } else {
                Ok(bytes.len())
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
    }

    #[test]
    fn write_all_reports_broken_pipe() {
        assert_eq!(
            write_all_with(Fd::STDOUT, b"x", |_fd, _bytes| {
                decode_raw((-(EPIPE as i64)) as u64).map(|_| 1)
            }),
            Err(SysError::Errno(EPIPE))
        );
    }

    #[test]
    fn read_retries_eagain_and_reports_eof() {
        let mut buf = [0u8; 4];
        let mut script = [
            Err(SysError::Errno(EAGAIN)),
            Err(SysError::Errno(EAGAIN)),
            Ok(3u64),
        ]
        .into_iter();
        assert_eq!(read_with(Fd::STDIN, &mut buf, |_fd, _b| script.next().unwrap()), Ok(3));
        assert_eq!(read_with(Fd::STDIN, &mut buf, |_fd, _b| Ok(0)), Ok(0));
        assert_eq!(
            read_with(Fd::STDIN, &mut buf, |_fd, _b| Err(SysError::Errno(EBADF))),
            Err(SysError::Errno(EBADF))
        );
    }

    #[test]
    fn errno_text_covers_redirection_failures() {
        assert_eq!(error_text(SysError::Errno(ENOENT)), "No such file or directory");
        assert_eq!(error_text(SysError::Errno(EROFS)), "Read-only file system");
    }

    #[test]
    fn brk_failure_is_not_a_pointer() {
        assert_eq!(decode_brk(u64::MAX), Err(SysError::FailureSentinel));
        let _ = brk as fn(usize) -> Result<usize, SysError>;
    }
}
