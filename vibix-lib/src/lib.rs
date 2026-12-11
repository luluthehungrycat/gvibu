//! gvibu-vibix: bare-metal VIBIX target for 58 Unix coreutils.
//!
//! Provides syscall wrappers, a no-alloc `VibixWriter` implementing
//! `core::fmt::Write`, and no_std implementations of the simplest commands
//! (true, false, echo, yes, printenv) plus the stream filters used in shell
//! pipelines (cat, wc, head).
//!
//! # Memory layout
//! - Code starts at `0x2000000` (flat user address space)
//! - Stack is mapped after the image by the VIBIX kernel; `_start` aligns the
//!   supplied stack pointer before entering Rust.
//!
//! # Syscall ABI
//! - `rax` = call number, `rdi/rsi/rdx` = args
//! - Return in `rax`. rcx, r11, and arg regs clobbered.
//! - `0` = exit, `1` = write, `2` = read, `12` = VFS open, `13` = VFS close

#![no_std]

#[cfg(test)]
extern crate std;

pub mod sys;
pub mod runtime;
pub mod edit;
pub mod tools;

pub use edit::cmd_edit;
pub use tools::{cmd_cp, cmd_env, cmd_grep, cmd_ps, cmd_pwd, cmd_tail};

// ── Panic handler ────────────────────────────────────────────────────────────
//
// Only one `#[panic_handler]` may exist in a final binary. Rlib consumers that
// bring their own handler build with `default-features = false`.

#[cfg(all(not(test), feature = "panic-handler"))]
#[panic_handler]
fn lib_panic(info: &core::panic::PanicInfo<'_>) -> ! {
    // PanicInfo::message() returns PanicMessage which implements Display
    let _ = core::write!(VibixStderr, "VIBIX PANIC: {}\n", info.message());
    sys::sys_exit(255);
}

use core::fmt::Write;

// ── Writer ───────────────────────────────────────────────────────────────────

/// Writes to VIBIX stdout (fd 1) via `sys_write`.
/// Implements `core::fmt::Write` so it can be used with `write!`/`writeln!`.
pub struct VibixWriter;

impl Write for VibixWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let _ = runtime::write_stdout(s.as_bytes());
        Ok(())
    }
}

/// Writes to VIBIX stderr (fd 2) via `sys_write`.
pub struct VibixStderr;

impl Write for VibixStderr {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let _ = runtime::write_stderr(s.as_bytes());
        Ok(())
    }
}

// ── Raw I/O helpers ──────────────────────────────────────────────────────────

/// First stdout write error since the last `take_stdout_error` (0 = none,
/// `u64::MAX` = a non-errno failure, else the errno).
static STDOUT_ERROR: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub(crate) fn note_stdout(result: runtime::SysResult<()>) {
    if let Err(error) = result {
        let code = match error {
            runtime::SysError::Errno(n) if n != 0 => n,
            _ => u64::MAX,
        };
        let _ = STDOUT_ERROR.compare_exchange(0, code, core::sync::atomic::Ordering::Relaxed,
                                              core::sync::atomic::Ordering::Relaxed);
    }
}

/// The first error `vibix_print`/`vibix_putchar` hit since the last call, if any.
pub fn take_stdout_error() -> Option<runtime::SysError> {
    match STDOUT_ERROR.swap(0, core::sync::atomic::Ordering::Relaxed) {
        0 => None,
        u64::MAX => Some(runtime::SysError::FailureSentinel),
        n => Some(runtime::SysError::Errno(n)),
    }
}

/// Write a string slice to stdout directly (no fmt overhead). A failure is
/// recorded for `take_stdout_error`.
pub fn vibix_print(s: &str) {
    note_stdout(runtime::write_stdout(s.as_bytes()));
}

/// Write a string slice to stderr directly.
pub fn vibix_eprint(s: &str) {
    let _ = runtime::write_stderr(s.as_bytes());
}

/// Write a single byte to stdout.
pub fn vibix_putchar(c: u8) {
    note_stdout(runtime::write_stdout(&[c]));
}

// ── Command implementations ──────────────────────────────────────────────────

/// `true` — exit with code 0.
pub fn cmd_true(_args: &[&str]) -> i32 {
    0
}

/// `false` — exit with code 1.
pub fn cmd_false(_args: &[&str]) -> i32 {
    1
}

/// `echo` — print arguments joined by spaces, then a newline.
///
/// Supported flags (consumed before first positional arg):
///   `-n`  omit trailing newline
///   `-e`  interpret `\n`, `\t`, `\r`, `\\`, `\0NNN` escapes
///   `-E`  disable escape interpretation (default)
///   `--`  end of option processing
pub fn cmd_echo(args: &[&str]) -> i32 {
    let _ = take_stdout_error();
    let mut newline = true;
    let mut enable_escapes = false;
    let mut start = 0;

    // Parse option flags
    while start < args.len() {
        let arg = args[start];
        if arg == "--" {
            start += 1;
            break;
        }
        if arg == "-n" {
            newline = false;
            start += 1;
        } else if arg == "-e" {
            enable_escapes = true;
            start += 1;
        } else if arg == "-E" {
            enable_escapes = false;
            start += 1;
        } else {
            break;
        }
    }

    // Print positional arguments
    for (i, arg) in args[start..].iter().enumerate() {
        if i > 0 {
            vibix_print(" ");
        }
        if enable_escapes {
            write_escaped_str(arg);
        } else {
            vibix_print(arg);
        }
    }

    if newline {
        vibix_print("\n");
    }

    match take_stdout_error() {
        None => 0,
        Some(error) => {
            vibix_eprint("echo: write error: ");
            vibix_eprint(runtime::error_text(error));
            vibix_eprint("\n");
            1
        }
    }
}

/// Write `s` to stdout, decoding `\n`, `\t`, `\r`, `\\`, `\0NNN` escapes.
fn write_escaped_str(s: &str) {
    let bytes = s.as_bytes();
    let mut i = 0;
    let len = bytes.len();

    while i < len {
        // Find next escape or end
        let seg_start = i;
        while i < len && bytes[i] != b'\\' {
            i += 1;
        }

        // Write literal segment
        if i > seg_start {
            if let Ok(seg) = core::str::from_utf8(&bytes[seg_start..i]) {
                vibix_print(seg);
            }
        }

        if i >= len {
            break;
        }

        // We're at a backslash — decode the escape
        i += 1; // skip '\'
        if i >= len {
            vibix_putchar(b'\\');
            break;
        }

        match bytes[i] {
            b'n' => vibix_putchar(b'\n'),
            b't' => vibix_putchar(b'\t'),
            b'r' => vibix_putchar(b'\r'),
            b'\\' => vibix_putchar(b'\\'),
            b'0' => {
                i += 1;
                let mut octal: u8 = 0;
                for _ in 0..3 {
                    if i < len && bytes[i] >= b'0' && bytes[i] <= b'7' {
                        octal = octal.wrapping_mul(8).wrapping_add(bytes[i] - b'0');
                        i += 1;
                    } else {
                        break;
                    }
                }
                // i is already past the octal digits; the loop increment will skip
                // one extra, so we decrement by 1 to compensate for the +=1 below
                // Actually, let me restructure:
                // We've already consumed the '0' at i-1 and the octal digits.
                // The outer loop will do i += 1 below. So we need i to point to
                // the last consumed digit + 1 already after the loop, then the
                // i += 1 at the bottom will be one too many.
                // Let's handle this with continue to skip the bottom i += 1.
                vibix_putchar(octal);
                continue; // skip the i += 1 below since we advanced i manually
            }
            c => {
                vibix_putchar(b'\\');
                vibix_putchar(c);
            }
        }
        i += 1;
    }
}

/// `yes` — repeatedly output a string (default "y") until output fails.
///
/// Normally a closed pipe ends `yes` through SIGPIPE (status 141). If the
/// signal is ignored, the write error ends it with status 1 instead of
/// spinning forever.
pub fn cmd_yes(args: &[&str]) -> i32 {
    loop {
        let ok = if args.is_empty() {
            runtime::write_stdout(b"y\n").is_ok()
        } else {
            let mut ok = true;
            for (i, arg) in args.iter().enumerate() {
                if i > 0 {
                    ok &= runtime::write_stdout(b" ").is_ok();
                }
                ok &= runtime::write_stdout(arg.as_bytes()).is_ok();
            }
            ok && runtime::write_stdout(b"\n").is_ok()
        };
        if !ok {
            return 1;
        }
    }
}

/// `printenv` — print environment variables (if available) or nothing.
///
/// In VIBIX, environment variables come from the kernel via envp.
/// If `envp` is `None`, no variables are shown. A named variable that is not
/// set prints nothing and makes the exit status 1 (POSIX/GNU behaviour).
pub fn cmd_printenv(args: &[&str], envp: Option<&[&str]>) -> i32 {
    if args.is_empty() {
        // Print all environment variables
        if let Some(vars) = envp {
            for var in vars {
                vibix_print(var);
                vibix_print("\n");
            }
        }
        0
    } else {
        // Print specific variables
        let vars = envp.unwrap_or(&[]);
        let mut status = 0;
        for name in args {
            match lookup_env(vars, name) {
                Some(value) => {
                    vibix_print(value);
                    vibix_print("\n");
                }
                None => status = 1,
            }
        }
        status
    }
}

/// Value of `name` in `NAME=value` entries, if set.
pub fn lookup_env<'a>(vars: &[&'a str], name: &str) -> Option<&'a str> {
    vars.iter().find_map(|var| {
        let (key, value) = var.split_once('=')?;
        (key == name).then_some(value)
    })
}

// ── Stream filters: cat, wc, head ────────────────────────────────────────────

/// Size of the stack buffer the stream filters read into.
pub(crate) const CHUNK: usize = 512;

/// Report `cmd: name: reason` on stderr.
pub(crate) fn report_error(cmd: &str, name: &str, error: runtime::SysError) {
    vibix_eprint(cmd);
    vibix_eprint(": ");
    vibix_eprint(name);
    vibix_eprint(": ");
    vibix_eprint(runtime::error_text(error));
    vibix_eprint("\n");
}

/// Open each operand (`-` or none means stdin) and hand its descriptor to
/// `each`. Returns 1 if any operand failed, else 0.
pub(crate) fn for_each_input<F>(cmd: &str, operands: &[&str], mut each: F) -> i32
where
    F: FnMut(runtime::Fd, &str) -> Result<(), runtime::SysError>,
{
    let mut status = 0;
    let stdin_only: [&str; 1] = ["-"];
    let operands = if operands.is_empty() { &stdin_only[..] } else { operands };
    for &name in operands {
        let (fd, owned) = if name == "-" {
            (runtime::Fd::STDIN, false)
        } else {
            match runtime::open_read(name) {
                Ok(fd) => (fd, true),
                Err(error) => {
                    report_error(cmd, name, error);
                    status = 1;
                    continue;
                }
            }
        };
        let shown = if name == "-" { "stdin" } else { name };
        if let Err(error) = each(fd, shown) {
            report_error(cmd, shown, error);
            status = 1;
        }
        if owned {
            runtime::close(fd);
        }
    }
    status
}

/// `cat [FILE...]` — copy files (or stdin) to stdout.
pub fn cmd_cat(args: &[&str]) -> i32 {
    for_each_input("cat", args, |fd, _name| {
        let mut buf = [0u8; CHUNK];
        loop {
            let count = runtime::read(fd, &mut buf)?;
            if count == 0 {
                return Ok(());
            }
            runtime::write_stdout(&buf[..count])?;
        }
    })
}

/// Running line/word/byte counts for `wc`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WcCounts {
    pub lines: usize,
    pub words: usize,
    pub bytes: usize,
    in_word: bool,
}

impl WcCounts {
    /// Account for one chunk. Words are maximal runs of non-whitespace, so a
    /// word split across two chunks is counted once.
    pub fn feed(&mut self, chunk: &[u8]) {
        self.bytes += chunk.len();
        for &byte in chunk {
            if byte == b'\n' {
                self.lines += 1;
            }
            let space = matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
            if !space && !self.in_word {
                self.words += 1;
            }
            self.in_word = !space;
        }
    }
}

/// Write `value` right-aligned in at least `width` columns.
pub(crate) fn print_padded(value: usize, width: usize) {
    let mut digits = [0u8; 20];
    let mut len = 0;
    let mut rest = value;
    loop {
        digits[digits.len() - 1 - len] = b'0' + (rest % 10) as u8;
        len += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    for _ in len..width {
        vibix_putchar(b' ');
    }
    let _ = runtime::write_stdout(&digits[digits.len() - len..]);
}

/// `wc [-l] [-w] [-c] [FILE...]` — count lines, words and bytes. Columns are
/// seven wide and separated by one space, like the std GVIBU `wc`.
pub fn cmd_wc(args: &[&str]) -> i32 {
    let (mut lines, mut words, mut bytes) = (false, false, false);
    let mut first_operand = args.len();
    for (index, arg) in args.iter().enumerate() {
        if arg.len() > 1 && arg.starts_with('-') {
            for flag in arg[1..].bytes() {
                match flag {
                    b'l' => lines = true,
                    b'w' => words = true,
                    b'c' => bytes = true,
                    _ => {
                        vibix_eprint("wc: invalid option\n");
                        return 1;
                    }
                }
            }
        } else {
            first_operand = index;
            break;
        }
    }
    if !(lines || words || bytes) {
        (lines, words, bytes) = (true, true, true);
    }
    let operands = &args[first_operand..];
    let show_name = !operands.is_empty();
    for_each_input("wc", operands, |fd, name| {
        let mut counts = WcCounts::default();
        let mut buf = [0u8; CHUNK];
        loop {
            let count = runtime::read(fd, &mut buf)?;
            if count == 0 {
                break;
            }
            counts.feed(&buf[..count]);
        }
        let mut first = true;
        for (enabled, value) in [(lines, counts.lines), (words, counts.words), (bytes, counts.bytes)] {
            if enabled {
                if !first {
                    vibix_print(" ");
                }
                print_padded(value, 7);
                first = false;
            }
        }
        if show_name {
            vibix_print(" ");
            vibix_print(name);
        }
        vibix_print("\n");
        Ok(())
    })
}

/// Line budget for `head`.
#[derive(Debug, Eq, PartialEq)]
pub struct HeadLimit {
    pub remaining: usize,
}

impl HeadLimit {
    /// The prefix of `chunk` that still fits in the budget.
    pub fn take<'a>(&mut self, chunk: &'a [u8]) -> &'a [u8] {
        if self.remaining == 0 {
            return &chunk[..0];
        }
        for (index, &byte) in chunk.iter().enumerate() {
            if byte == b'\n' {
                self.remaining -= 1;
                if self.remaining == 0 {
                    return &chunk[..=index];
                }
            }
        }
        chunk
    }

    pub fn done(&self) -> bool {
        self.remaining == 0
    }
}

/// Parse a decimal line count.
pub(crate) fn parse_count(text: &str) -> Option<usize> {
    if text.is_empty() {
        return None;
    }
    let mut value: usize = 0;
    for byte in text.bytes() {
        let digit = byte.checked_sub(b'0').filter(|d| *d < 10)?;
        value = value.checked_mul(10)?.checked_add(digit as usize)?;
    }
    Some(value)
}

/// `head [-n N] [FILE...]` — print the first N lines (default 10). Stops
/// reading as soon as the budget is used, so an upstream writer in a pipeline
/// sees the pipe close.
pub fn cmd_head(args: &[&str]) -> i32 {
    let mut count = 10;
    let mut rest = args;
    if let Some(first) = rest.first() {
        // Some(None) is "-n" without a number, which is an error.
        let value: Option<Option<&str>> = if *first == "-n" {
            let value = rest.get(1).copied();
            rest = rest.get(2..).unwrap_or(&[]);
            Some(value)
        } else if let Some(value) = first.strip_prefix("-n") {
            rest = &rest[1..];
            Some(Some(value))
        } else {
            None
        };
        if let Some(value) = value {
            match value.and_then(parse_count) {
                Some(parsed) => count = parsed,
                None => {
                    vibix_eprint("head: invalid number of lines\n");
                    return 1;
                }
            }
        } else if first.starts_with('-') && first.len() > 1 {
            vibix_eprint("head: invalid option\n");
            return 1;
        }
    }
    for_each_input("head", rest, |fd, _name| {
        let mut limit = HeadLimit { remaining: count };
        let mut buf = [0u8; CHUNK];
        while !limit.done() {
            let read = runtime::read(fd, &mut buf)?;
            if read == 0 {
                break;
            }
            runtime::write_stdout(limit.take(&buf[..read]))?;
        }
        Ok(())
    })
}

/// Parsed `rm` command line: `-f` ignores missing files, `--` ends options.
#[derive(Debug, Eq, PartialEq)]
pub struct RmArgs<'a> {
    pub force: bool,
    pub files: &'a [&'a str],
}

/// Parse `rm [-f] [--] FILE...`. Returns the offending option on error.
pub fn parse_rm_args<'a>(args: &'a [&'a str]) -> Result<RmArgs<'a>, &'a str> {
    let mut force = false;
    let mut index = 0;
    while let Some(&arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        if arg.len() < 2 || !arg.starts_with('-') {
            break;
        }
        if arg[1..].bytes().all(|b| b == b'f') {
            force = true;
            index += 1;
        } else {
            return Err(arg);
        }
    }
    Ok(RmArgs { force, files: &args[index..] })
}

/// `rm [-f] FILE...` — remove file names. Directories are refused by the
/// kernel (`Is a directory`); files outside /tmp are on read-only file systems.
pub fn cmd_rm(args: &[&str]) -> i32 {
    let parsed = match parse_rm_args(args) {
        Ok(parsed) => parsed,
        Err(option) => {
            vibix_eprint("rm: invalid option ");
            vibix_eprint(option);
            vibix_eprint("\n");
            return 1;
        }
    };
    if parsed.files.is_empty() {
        if parsed.force {
            return 0;
        }
        vibix_eprint("rm: missing operand\n");
        return 1;
    }
    let mut status = 0;
    for &name in parsed.files {
        match runtime::unlink(name) {
            Ok(()) => {}
            Err(runtime::SysError::Errno(runtime::ENOENT)) if parsed.force => {}
            Err(error) => {
                report_error("rm", name, error);
                status = 1;
            }
        }
    }
    status
}

/// Directory entry names collected for sorting, without an allocator:
/// names live in one byte pool, entries index into it.
pub struct NameList<const N: usize, const P: usize> {
    pool: [u8; P],
    used: usize,
    entries: [(u16, u8, bool); N],
    count: usize,
    /// Some names did not fit and were dropped.
    pub truncated: bool,
}

impl<const N: usize, const P: usize> NameList<N, P> {
    pub const fn new() -> Self {
        NameList { pool: [0; P], used: 0, entries: [(0, 0, false); N], count: 0, truncated: false }
    }

    pub fn clear(&mut self) {
        self.used = 0;
        self.count = 0;
        self.truncated = false;
    }

    /// Add a name (at most 255 bytes); records truncation when full.
    pub fn push(&mut self, name: &[u8], is_dir: bool) {
        if name.len() > 255 || self.count == N || self.used + name.len() > P || P > u16::MAX as usize {
            self.truncated = true;
            return;
        }
        self.pool[self.used..self.used + name.len()].copy_from_slice(name);
        self.entries[self.count] = (self.used as u16, name.len() as u8, is_dir);
        self.used += name.len();
        self.count += 1;
    }

    fn name(&self, index: usize) -> &[u8] {
        let (start, len, _) = self.entries[index];
        &self.pool[start as usize..start as usize + len as usize]
    }

    /// Sort by name, bytewise (the C locale order).
    pub fn sort(&mut self) {
        for i in 1..self.count {
            let mut j = i;
            while j > 0 && self.name(j - 1) > self.name(j) {
                self.entries.swap(j - 1, j);
                j -= 1;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Entry `index`: (name, is a directory).
    pub fn get(&self, index: usize) -> (&[u8], bool) {
        (self.name(index), self.entries[index].2)
    }
}

impl<const N: usize, const P: usize> Default for NameList<N, P> {
    fn default() -> Self {
        Self::new()
    }
}

/// `ls` options: `-a` shows "." and "..", `-F` marks directories with "/".
#[derive(Debug, Default, Eq, PartialEq)]
pub struct LsArgs<'a> {
    pub all: bool,
    pub classify: bool,
    pub operands: &'a [&'a str],
}

/// Parse `ls [-aF] [--] [PATH...]`. Returns the offending option on error.
pub fn parse_ls_args<'a>(args: &'a [&'a str]) -> Result<LsArgs<'a>, &'a str> {
    let mut parsed = LsArgs::default();
    let mut index = 0;
    while let Some(&arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        if arg.len() < 2 || !arg.starts_with('-') {
            break;
        }
        for flag in arg[1..].bytes() {
            match flag {
                b'a' => parsed.all = true,
                b'F' => parsed.classify = true,
                _ => return Err(arg),
            }
        }
        index += 1;
    }
    parsed.operands = &args[index..];
    Ok(parsed)
}

/// Up to 128 names / 8 KiB per directory; `ls` reports anything beyond.
static mut LS_NAMES: NameList<128, 8192> = NameList::new();

fn print_bytes(bytes: &[u8]) {
    let _ = runtime::write_stdout(bytes);
}

/// `ls [-aF] [PATH...]` — list directory contents, sorted, one per line.
/// A file operand prints its own name. With several operands each directory
/// gets a "PATH:" header. Status 2 if an operand cannot be read.
#[allow(static_mut_refs)]
pub fn cmd_ls(args: &[&str]) -> i32 {
    let parsed = match parse_ls_args(args) {
        Ok(parsed) => parsed,
        Err(option) => {
            vibix_eprint("ls: invalid option ");
            vibix_eprint(option);
            vibix_eprint("\n");
            return 2;
        }
    };
    let here: [&str; 1] = ["."];
    let operands = if parsed.operands.is_empty() { &here[..] } else { parsed.operands };
    let headers = operands.len() > 1;
    let mut status = 0;
    for (position, &path) in operands.iter().enumerate() {
        let mode = match runtime::stat_mode(path) {
            Ok(mode) => mode,
            Err(error) => {
                report_error("ls", path, error);
                status = 2;
                continue;
            }
        };
        if mode & runtime::S_IFMT != runtime::S_IFDIR {
            print_bytes(path.as_bytes());
            print_bytes(b"\n");
            continue;
        }
        if headers {
            if position > 0 {
                print_bytes(b"\n");
            }
            print_bytes(path.as_bytes());
            print_bytes(b":\n");
        }
        // SAFETY: single-threaded process; the list is used by one call at a time.
        let names = unsafe { &mut LS_NAMES };
        names.clear();
        let fd = match runtime::open_read(path) {
            Ok(fd) => fd,
            Err(error) => {
                report_error("ls", path, error);
                status = 2;
                continue;
            }
        };
        let mut records = [0u8; runtime::DIRENT_SIZE * 4];
        loop {
            match runtime::getdents(fd, &mut records) {
                Ok(0) => break,
                Ok(count) => {
                    for record in records.chunks(runtime::DIRENT_SIZE).take(count) {
                        let (name, kind) = runtime::dirent_fields(record);
                        if !parsed.all && (name == b"." || name == b"..") {
                            continue;
                        }
                        names.push(name, kind == runtime::DT_DIR);
                    }
                }
                Err(error) => {
                    report_error("ls", path, error);
                    status = 2;
                    break;
                }
            }
        }
        runtime::close(fd);
        names.sort();
        for index in 0..names.len() {
            let (name, is_dir) = names.get(index);
            print_bytes(name);
            if parsed.classify && is_dir {
                print_bytes(b"/");
            }
            print_bytes(b"\n");
        }
        if names.truncated {
            vibix_eprint("ls: ");
            vibix_eprint(path);
            vibix_eprint(": listing truncated (more than 128 entries)\n");
            status = 1.max(status);
        }
    }
    status
}

/// Apply `op` to each operand, reporting failures as `cmd: NAME: reason`.
fn for_each_path(cmd: &str, args: &[&str], op: fn(&str) -> runtime::SysResult<()>) -> i32 {
    if args.is_empty() {
        vibix_eprint(cmd);
        vibix_eprint(": missing operand\n");
        return 1;
    }
    let mut status = 0;
    for &name in args {
        if let Err(error) = op(name) {
            report_error(cmd, name, error);
            status = 1;
        }
    }
    status
}

/// `mkdir DIR...` — create directories (only under /tmp on VIBIX).
pub fn cmd_mkdir(args: &[&str]) -> i32 {
    for_each_path("mkdir", args, runtime::mkdir)
}

/// `rmdir DIR...` — remove empty directories.
pub fn cmd_rmdir(args: &[&str]) -> i32 {
    for_each_path("rmdir", args, runtime::rmdir)
}

/// Parsed `mv` command line (GVIBU host semantics, `specs/commands/mv.md`).
#[derive(Debug, Eq, PartialEq)]
pub struct MvArgs<'a> {
    pub interactive: bool,
    pub force: bool,
    pub verbose: bool,
    pub no_clobber: bool,
    pub source: &'a str,
    pub dest: &'a str,
}

/// Why an `mv` command line was rejected.
#[derive(Debug, Eq, PartialEq)]
pub enum MvUsage<'a> {
    InvalidOption(&'a str),
    MissingOperand,
    ExtraOperand(&'a str),
}

/// Parse `mv [-i] [-f] [-n] [-v] [--] SOURCE DEST`. Single-letter options
/// may be combined (`-fv`); every argument after `--` is an operand.
pub fn parse_mv_args<'a>(args: &[&'a str]) -> Result<MvArgs<'a>, MvUsage<'a>> {
    let (mut interactive, mut force, mut verbose, mut no_clobber) = (false, false, false, false);
    let mut operands: [&str; 2] = ["", ""];
    let mut count = 0;
    let mut options_done = false;
    for &arg in args {
        if !options_done && arg == "--" {
            options_done = true;
            continue;
        }
        if !options_done && arg.len() > 1 && arg.starts_with('-') {
            for flag in arg[1..].bytes() {
                match flag {
                    b'i' => interactive = true,
                    b'f' => force = true,
                    b'v' => verbose = true,
                    b'n' => no_clobber = true,
                    _ => return Err(MvUsage::InvalidOption(arg)),
                }
            }
            continue;
        }
        if count == 2 {
            return Err(MvUsage::ExtraOperand(arg));
        }
        operands[count] = arg;
        count += 1;
    }
    if count < 2 {
        return Err(MvUsage::MissingOperand);
    }
    Ok(MvArgs { interactive, force, verbose, no_clobber, source: operands[0], dest: operands[1] })
}

/// Whether a reply to an overwrite prompt means yes (`y` or `yes`, any case).
pub fn is_yes(reply: &[u8]) -> bool {
    let mut end = reply.len();
    while end > 0 && matches!(reply[end - 1], b'\n' | b'\r' | b' ' | b'\t') {
        end -= 1;
    }
    let mut start = 0;
    while start < end && matches!(reply[start], b' ' | b'\t') {
        start += 1;
    }
    let word = &reply[start..end];
    word.eq_ignore_ascii_case(b"y") || word.eq_ignore_ascii_case(b"yes")
}

/// `mv [-i] [-f] [-n] [-v] SOURCE DEST` — rename within one file system.
/// DEST is the new name, as on the GVIBU host: an existing file is replaced,
/// an existing empty directory is replaced by a directory; moving across
/// file systems (`/tmp` and `/data`) fails with `Invalid cross-device link`.
pub fn cmd_mv(args: &[&str]) -> i32 {
    let parsed = match parse_mv_args(args) {
        Ok(parsed) => parsed,
        Err(MvUsage::InvalidOption(option)) => {
            vibix_eprint("mv: invalid option: ");
            vibix_eprint(option);
            vibix_eprint("\n");
            return 1;
        }
        Err(MvUsage::MissingOperand) => {
            vibix_eprint("mv: missing operand\n");
            return 1;
        }
        Err(MvUsage::ExtraOperand(extra)) => {
            vibix_eprint("mv: extra operand '");
            vibix_eprint(extra);
            vibix_eprint("'\n");
            return 1;
        }
    };
    let exists = runtime::stat_mode(parsed.dest).is_ok();
    if parsed.no_clobber && exists {
        return 0;
    }
    if parsed.interactive && !parsed.force && exists {
        vibix_eprint("mv: overwrite '");
        vibix_eprint(parsed.dest);
        vibix_eprint("'? ");
        let mut reply = [0u8; 16];
        let n = runtime::read(runtime::Fd::STDIN, &mut reply).unwrap_or(0);
        if !is_yes(&reply[..n]) {
            return 0;
        }
    }
    match runtime::rename(parsed.source, parsed.dest) {
        Ok(()) => {
            if parsed.verbose {
                vibix_print("renamed '");
                vibix_print(parsed.source);
                vibix_print("' -> '");
                vibix_print(parsed.dest);
                vibix_print("'\n");
            }
            0
        }
        Err(error) => {
            vibix_eprint("mv: cannot move '");
            vibix_eprint(parsed.source);
            vibix_eprint("' to '");
            vibix_eprint(parsed.dest);
            vibix_eprint("': ");
            vibix_eprint(runtime::error_text(error));
            vibix_eprint("\n");
            1
        }
    }
}

#[cfg(test)]
mod mv_tests {
    use super::*;

    #[test]
    fn mv_parses_combined_flags_and_two_operands() {
        let parsed = parse_mv_args(&["-fv", "a", "b"]).unwrap();
        assert!(parsed.force && parsed.verbose && !parsed.interactive && !parsed.no_clobber);
        assert_eq!((parsed.source, parsed.dest), ("a", "b"));
    }

    #[test]
    fn mv_takes_dashed_names_after_end_of_options() {
        let parsed = parse_mv_args(&["--", "-a", "-b"]).unwrap();
        assert_eq!((parsed.source, parsed.dest), ("-a", "-b"));
    }

    #[test]
    fn mv_rejects_bad_usage() {
        assert_eq!(parse_mv_args(&["a"]), Err(MvUsage::MissingOperand));
        assert_eq!(parse_mv_args(&[]), Err(MvUsage::MissingOperand));
        assert_eq!(parse_mv_args(&["a", "b", "c"]), Err(MvUsage::ExtraOperand("c")));
        assert_eq!(parse_mv_args(&["-x", "a", "b"]), Err(MvUsage::InvalidOption("-x")));
    }

    #[test]
    fn mv_prompt_accepts_y_and_yes_only() {
        assert!(is_yes(b"y\n") && is_yes(b" YES \n") && is_yes(b"Yes"));
        assert!(!is_yes(b"") && !is_yes(b"n\n") && !is_yes(b"yess\n"));
    }
}

#[cfg(test)]
mod filter_tests {
    use super::{lookup_env, parse_count, parse_ls_args, parse_rm_args, HeadLimit, LsArgs, NameList, RmArgs, WcCounts};

    #[test]
    fn name_list_sorts_bytewise_and_keeps_kinds() {
        let mut names: NameList<8, 64> = NameList::new();
        for (name, dir) in [(&b"wc"[..], false), (b"cat", false), (b"d", true), (b"B", false)] {
            names.push(name, dir);
        }
        names.sort();
        let expected: [(&[u8], bool); 4] = [(b"B", false), (b"cat", false), (b"d", true), (b"wc", false)];
        assert_eq!(names.len(), expected.len());
        for (index, want) in expected.iter().enumerate() {
            assert_eq!(names.get(index), *want);
        }
        assert!(!names.truncated);
    }

    #[test]
    fn name_list_reports_overflow_instead_of_dropping_silently() {
        let mut names: NameList<2, 8> = NameList::new();
        names.push(b"abc", false);
        names.push(b"def", false);
        names.push(b"g", false); // entry table full
        assert_eq!(names.len(), 2);
        assert!(names.truncated);
        names.clear();
        names.push(b"123456789", false); // pool too small
        assert!(names.is_empty() && names.truncated);
    }

    #[test]
    fn ls_parses_combined_flags_and_operands() {
        assert_eq!(parse_ls_args(&[]), Ok(LsArgs { all: false, classify: false, operands: &[] }));
        assert_eq!(parse_ls_args(&["-aF", "/tmp"]), Ok(LsArgs { all: true, classify: true, operands: &["/tmp"] }));
        assert_eq!(parse_ls_args(&["--", "-a"]), Ok(LsArgs { all: false, classify: false, operands: &["-a"] }));
        assert_eq!(parse_ls_args(&["-l"]), Err("-l"));
    }

    #[test]
    fn rm_parses_force_and_end_of_options() {
        assert_eq!(parse_rm_args(&["a", "b"]), Ok(RmArgs { force: false, files: &["a", "b"] }));
        assert_eq!(parse_rm_args(&["-f", "a"]), Ok(RmArgs { force: true, files: &["a"] }));
        assert_eq!(parse_rm_args(&["-ff"]), Ok(RmArgs { force: true, files: &[] }));
        assert_eq!(parse_rm_args(&["--", "-f"]), Ok(RmArgs { force: false, files: &["-f"] }));
        assert_eq!(parse_rm_args(&["-", "x"]), Ok(RmArgs { force: false, files: &["-", "x"] }));
        assert_eq!(parse_rm_args(&["-r", "x"]), Err("-r"));
    }

    #[test]
    fn wc_counts_words_across_chunk_boundaries() {
        let mut counts = WcCounts::default();
        counts.feed(b"hello wo");
        counts.feed(b"rld\nsecond line\n");
        assert_eq!((counts.lines, counts.words, counts.bytes), (2, 4, 24));
    }

    #[test]
    fn wc_counts_trailing_partial_line_bytes_only() {
        let mut counts = WcCounts::default();
        counts.feed(b"  a\tb  ");
        assert_eq!((counts.lines, counts.words, counts.bytes), (0, 2, 7));
    }

    #[test]
    fn head_stops_after_the_requested_line() {
        let mut limit = HeadLimit { remaining: 2 };
        assert_eq!(limit.take(b"y\ny\ny\n"), b"y\ny\n");
        assert!(limit.done());
        assert_eq!(limit.take(b"more\n"), b"");
    }

    #[test]
    fn head_spans_chunks_and_zero_lines() {
        let mut limit = HeadLimit { remaining: 1 };
        assert_eq!(limit.take(b"par"), b"par");
        assert_eq!(limit.take(b"tial\nnext\n"), b"tial\n");
        let mut none = HeadLimit { remaining: 0 };
        assert!(none.done());
        assert_eq!(none.take(b"x\n"), b"");
    }

    #[test]
    fn head_count_parsing_rejects_junk() {
        assert_eq!(parse_count("3"), Some(3));
        assert_eq!(parse_count(""), None);
        assert_eq!(parse_count("3x"), None);
        assert_eq!(parse_count("-1"), None);
    }

    #[test]
    fn printenv_lookup_distinguishes_unset_from_empty() {
        let vars = ["HOME=/", "EMPTY=", "PATH=/bin"];
        assert_eq!(lookup_env(&vars, "HOME"), Some("/"));
        assert_eq!(lookup_env(&vars, "EMPTY"), Some(""));
        assert_eq!(lookup_env(&vars, "MISSING"), None);
        assert_eq!(lookup_env(&vars, "PAT"), None);
    }
}
