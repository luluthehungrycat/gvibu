//! VIBIX syscall wrappers.
//!
//! Process read/write/exit use syscall numbers 2/1/0.  File open/close are
//! VFS calls 12/13; 11 is mmap in the kernel.  The assembly boundary saves
//! every SysV callee-saved register because VIBIX syscall handlers do not
//! promise to preserve them.

core::arch::global_asm!(
    ".section .text.gvibu_syscalls,\"ax\"",
    ".macro SAVE_CALLEE_SAVED",
    "push rbx",
    "push rbp",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    ".endm",
    ".macro RESTORE_CALLEE_SAVED",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbp",
    "pop rbx",
    ".endm",
    ".global gvibu_sys_exit",
    ".type gvibu_sys_exit,@function",
    "gvibu_sys_exit:",
    "SAVE_CALLEE_SAVED",
    "mov rax, 0",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_sys_exit, .-gvibu_sys_exit",
    ".global gvibu_sys_write",
    ".type gvibu_sys_write,@function",
    "gvibu_sys_write:",
    "SAVE_CALLEE_SAVED",
    "mov rax, 1",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_sys_write, .-gvibu_sys_write",
    ".global gvibu_sys_read",
    ".type gvibu_sys_read,@function",
    "gvibu_sys_read:",
    "SAVE_CALLEE_SAVED",
    "mov rax, 2",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_sys_read, .-gvibu_sys_read",
    ".global gvibu_sys_open",
    ".type gvibu_sys_open,@function",
    "gvibu_sys_open:",
    "SAVE_CALLEE_SAVED",
    "mov rax, 12",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_sys_open, .-gvibu_sys_open",
    ".global gvibu_sys_close",
    ".type gvibu_sys_close,@function",
    "gvibu_sys_close:",
    "SAVE_CALLEE_SAVED",
    "mov rax, 13",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_sys_close, .-gvibu_sys_close",
    ".global gvibu_sys_unlink",
    ".type gvibu_sys_unlink,@function",
    "gvibu_sys_unlink:",
    "SAVE_CALLEE_SAVED",
    "mov rax, 31",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_sys_unlink, .-gvibu_sys_unlink",
    ".global gvibu_syscall3",
    ".type gvibu_syscall3,@function",
    "gvibu_syscall3:",
    "SAVE_CALLEE_SAVED",
    "mov rax, rdi",
    "mov rdi, rsi",
    "mov rsi, rdx",
    "mov rdx, rcx",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_syscall3, .-gvibu_syscall3",
    ".global gvibu_sys_brk",
    ".type gvibu_sys_brk,@function",
    "gvibu_sys_brk:",
    "SAVE_CALLEE_SAVED",
    "mov rax, 4",
    "syscall",
    "RESTORE_CALLEE_SAVED",
    "ret",
    ".size gvibu_sys_brk, .-gvibu_sys_brk",
);

unsafe extern "C" {
    fn gvibu_sys_exit(code: i32) -> i32;
    fn gvibu_sys_write(fd: i32, buffer: *const u8, length: usize) -> u64;
    fn gvibu_sys_read(fd: i32, buffer: *mut u8, length: usize) -> u64;
    fn gvibu_sys_open(path: *const u8, flags: i32, mode: i32) -> u64;
    fn gvibu_sys_close(fd: i32) -> u64;
    fn gvibu_sys_unlink(path: *const u8) -> u64;
    fn gvibu_syscall3(number: u64, a: u64, b: u64, c: u64) -> u64;
    fn gvibu_sys_brk(addr: usize) -> u64;
}

/// Exit the current process with `code`. The kernel should not return.
#[inline]
pub fn sys_exit(code: i32) -> ! {
    unsafe { gvibu_sys_exit(code) };
    loop {
        core::hint::spin_loop();
    }
}

/// Write bytes to a process file descriptor.
#[inline]
/// # Safety
/// `buf` must be readable for `len` bytes in the current VIBIX address space.
pub unsafe fn sys_write(fd: i32, buf: *const u8, len: usize) -> u64 {
    unsafe { gvibu_sys_write(fd, buf, len) }
}

/// Read bytes from a process file descriptor.
#[inline]
/// # Safety
/// `buf` must be writable for `len` bytes in the current VIBIX address space.
pub unsafe fn sys_read(fd: i32, buf: *mut u8, len: usize) -> u64 {
    unsafe { gvibu_sys_read(fd, buf, len) }
}

/// Open a VFS path using the kernel's syscall 12 ABI.
#[inline]
/// # Safety
/// `path` must point to a readable, NUL-terminated path string.
pub unsafe fn sys_open(path: *const u8, flags: i32, mode: i32) -> u64 {
    unsafe { gvibu_sys_open(path, flags, mode) }
}

/// Close a VFS file descriptor using syscall 13.
#[inline]
pub fn sys_close(fd: i32) -> u64 {
    unsafe { gvibu_sys_close(fd) }
}

/// Remove a file name using syscall 31.
///
/// # Safety
///
/// `path` must point to a NUL-terminated string.
#[inline]
pub unsafe fn sys_unlink(path: *const u8) -> u64 {
    unsafe { gvibu_sys_unlink(path) }
}

/// Read up to `count` directory entries (fixed-size records) using
/// syscall 17. Repeated calls continue the listing; 0 means the end.
///
/// # Safety
///
/// `buf` must have room for `count` records of `DIRENT_SIZE` bytes.
#[inline]
pub unsafe fn sys_getdents(fd: i32, buf: *mut u8, count: usize) -> u64 {
    unsafe { gvibu_syscall3(17, fd as u64, buf as u64, count as u64) }
}

/// Fill a 144-byte `struct stat` for `path` using syscall 21.
///
/// # Safety
///
/// `path` must be NUL-terminated and `statbuf` must have 144 writable bytes.
#[inline]
pub unsafe fn sys_stat(path: *const u8, statbuf: *mut u8) -> u64 {
    unsafe { gvibu_syscall3(21, path as u64, statbuf as u64, 0) }
}

/// Create a directory using syscall 32.
///
/// # Safety
///
/// `path` must point to a NUL-terminated string.
#[inline]
pub unsafe fn sys_mkdir(path: *const u8) -> u64 {
    unsafe { gvibu_syscall3(32, path as u64, 0o755, 0) }
}

/// Remove an empty directory using syscall 33.
///
/// # Safety
///
/// `path` must point to a NUL-terminated string.
#[inline]
pub unsafe fn sys_rmdir(path: *const u8) -> u64 {
    unsafe { gvibu_syscall3(33, path as u64, 0, 0) }
}

/// Query or update the kernel-managed process break using syscall 4.
#[inline]
pub fn sys_brk(addr: usize) -> u64 {
    unsafe { gvibu_sys_brk(addr) }
}

/// Read the termios of a terminal descriptor using syscall 25.
///
/// # Safety
///
/// `termios` must have 60 writable bytes.
#[inline]
pub unsafe fn sys_tcgetattr(fd: i32, termios: *mut u8) -> u64 {
    unsafe { gvibu_syscall3(25, fd as u64, termios as u64, 0) }
}

/// Apply a termios to a terminal descriptor using syscall 26.
///
/// # Safety
///
/// `termios` must have 60 readable bytes.
#[inline]
pub unsafe fn sys_tcsetattr(fd: i32, termios: *const u8) -> u64 {
    unsafe { gvibu_syscall3(26, fd as u64, termios as u64, 0) }
}

/// Device control on `fd` using syscall 34.
///
/// # Safety
///
/// `arg` must be valid for whatever `request` reads or writes.
#[inline]
pub unsafe fn sys_ioctl(fd: i32, request: u64, arg: *mut u8) -> u64 {
    unsafe { gvibu_syscall3(34, fd as u64, request, arg as u64) }
}

/// Rename `old` to `new` on one file system using syscall 35.
///
/// # Safety
///
/// Both paths must point to NUL-terminated strings.
#[inline]
pub unsafe fn sys_rename(old: *const u8, new: *const u8) -> u64 {
    unsafe { gvibu_syscall3(35, old as u64, new as u64, 0) }
}

/// Copy the working directory, NUL-terminated, into `buf` using syscall 27.
///
/// # Safety
///
/// `buf` must have `size` writable bytes.
#[inline]
pub unsafe fn sys_getcwd(buf: *mut u8, size: usize) -> u64 {
    unsafe { gvibu_syscall3(27, buf as u64, size as u64, 0) }
}

/// Describe every process in 48-byte records using syscall 38.
///
/// # Safety
///
/// `buf` must have `len` writable bytes.
#[inline]
pub unsafe fn sys_getprocs(buf: *mut u8, len: usize) -> u64 {
    unsafe { gvibu_syscall3(38, buf as u64, len as u64, 0) }
}
