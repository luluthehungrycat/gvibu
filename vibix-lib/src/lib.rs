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

/// Write a string slice to stdout directly (no fmt overhead).
pub fn vibix_print(s: &str) {
    let _ = runtime::write_stdout(s.as_bytes());
}

/// Write a string slice to stderr directly.
pub fn vibix_eprint(s: &str) {
    let _ = runtime::write_stderr(s.as_bytes());
}

/// Write a single byte to stdout.
pub fn vibix_putchar(c: u8) {
    let _ = runtime::write_stdout(&[c]);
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

    0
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
const CHUNK: usize = 512;

/// Report `cmd: name: reason` on stderr.
fn report_error(cmd: &str, name: &str, error: runtime::SysError) {
    vibix_eprint(cmd);
    vibix_eprint(": ");
    vibix_eprint(name);
    vibix_eprint(": ");
    vibix_eprint(runtime::error_text(error));
    vibix_eprint("\n");
}

/// Open each operand (`-` or none means stdin) and hand its descriptor to
/// `each`. Returns 1 if any operand failed, else 0.
fn for_each_input<F>(cmd: &str, operands: &[&str], mut each: F) -> i32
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
fn print_padded(value: usize, width: usize) {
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
fn parse_count(text: &str) -> Option<usize> {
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

#[cfg(test)]
mod filter_tests {
    use super::{lookup_env, parse_count, parse_rm_args, HeadLimit, RmArgs, WcCounts};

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
